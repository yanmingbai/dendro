//! `read_artifact` 切片读取算子（v1.0，docs/03 H.9）：
//! 大产物永远留在盘上，上下文只按 `lines` / `section` / `grep` 三种模式取切片，
//! `max_chars` 硬上限 + 行级游标（`has_more` / `next_cursor`），可选 `expected_sha256` 校验。
//!
//! 返回一律是 `ResponseEnvelope`：IO 故障 = `error`，哈希/区段契约不符 = `mismatch`，
//! 切片被截断 = `truncated`，绝不混用。

use std::path::Path;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::context::estimate_tokens;
use crate::envelope::{
    truncate_chars, ArtifactRef, EnvelopeMeta, EnvelopeStatus, ResponseEnvelope,
    DEFAULT_MAX_SUMMARY_CHARS,
};
use crate::probe::sha256_hex;

/// Markdown 目录条目：`lines` 为 1-based 闭区间 [起, 止]。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TocEntry {
    pub id: String,
    pub section: String,
    pub lines: [usize; 2],
    pub chars: usize,
}

/// 标题行判定：`#` 开头（允许前导空白）。
fn heading_text(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let rest = trimmed.strip_prefix('#')?;
    // 只要 # 序列后是空格或行尾，避免把 "#hashtag" 误判为标题
    let rest = rest.trim_start_matches('#');
    if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        Some(rest.trim())
    } else {
        None
    }
}

/// id 口径：小写、空格转 `-`、只保留字母数字/`-._`/非 ASCII；空则 `sec-{n}`；重复加序号。
fn slug_id(section: &str, index: usize, used: &mut Vec<String>) -> String {
    let mut slug: String = section
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_whitespace() {
                '-'
            } else if c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_') || !c.is_ascii() {
                c
            } else {
                '-'
            }
        })
        .collect();
    slug = slug.trim_matches('-').to_string();
    if slug.is_empty() {
        slug = format!("sec-{index}");
    }
    let mut id = slug.clone();
    let mut n = 2;
    while used.contains(&id) {
        id = format!("{slug}-{n}");
        n += 1;
    }
    used.push(id.clone());
    id
}

/// 从全文提取 Markdown 目录（确定性：按行扫描，节 = 标题行到下一标题行前一行）。
pub fn build_toc(content: &str) -> Vec<TocEntry> {
    let lines: Vec<&str> = content.lines().collect();
    let headings: Vec<(usize, &str)> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| heading_text(l).map(|t| (i + 1, t)))
        .collect();
    let mut used: Vec<String> = Vec::new();
    let mut toc = Vec::new();
    for (idx, (start, title)) in headings.iter().enumerate() {
        let end = headings
            .get(idx + 1)
            .map(|(next, _)| next - 1)
            .unwrap_or(lines.len());
        let chars: usize = lines[*start - 1..end.max(*start)]
            .iter()
            .map(|l| l.chars().count() + 1)
            .sum();
        toc.push(TocEntry {
            id: slug_id(title, idx + 1, &mut used),
            section: (*title).to_string(),
            lines: [*start, end.max(*start)],
            chars,
        });
    }
    toc
}

/// 切片模式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadMode {
    /// 1-based 闭区间 [start, end]。
    Lines(usize, usize),
    /// 按 `TocEntry.id` 读整节。
    Section(String),
    /// 关键词命中行（大小写敏感，确定性）。
    Grep(String),
}

impl ReadMode {
    pub fn label(&self) -> &'static str {
        match self {
            ReadMode::Lines(..) => "lines",
            ReadMode::Section(_) => "section",
            ReadMode::Grep(_) => "grep",
        }
    }
}

/// 命中行（带原始 1-based 行号）。
struct NumberedLine {
    no: usize,
    text: String,
}

/// `read_artifact` 切片读取：三种模式 + `max_chars` 硬上限（行级游标续读）+ 可选 sha256 校验。
pub fn read_artifact(
    request_id: &str,
    path: &Path,
    mode: &ReadMode,
    max_chars: usize,
    expected_sha256: Option<&str>,
) -> ResponseEnvelope {
    let t0 = Instant::now();
    let mut env = ResponseEnvelope::new(request_id, EnvelopeStatus::Ok, "");

    // 1) IO：故障 = error（可重试），绝不与 mismatch 混用
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(e) => {
            env.status = EnvelopeStatus::Error;
            env.summary = truncate_chars(
                &format!("读取 {} 失败: {e}", path.display()),
                DEFAULT_MAX_SUMMARY_CHARS,
            );
            env.meta = EnvelopeMeta {
                duration_ms: t0.elapsed().as_millis() as u64,
                cost_tokens: 0,
                side_effects: false,
                error_code: Some("IO_ERROR".into()),
                retryable: true,
            };
            return env;
        }
    };
    let sha = sha256_hex(&content);

    // 2) sha256 校验：不符 = mismatch（执行成功但契约不符），不可重试
    if let Some(expected) = expected_sha256 {
        if !expected.eq_ignore_ascii_case(&sha) {
            env.status = EnvelopeStatus::Mismatch;
            env.summary = "sha256 校验不符，拒绝返回内容".into();
            env.data = json!({ "expected": expected, "actual_sha256": sha });
            env.meta = EnvelopeMeta {
                duration_ms: t0.elapsed().as_millis() as u64,
                cost_tokens: 0,
                side_effects: false,
                error_code: Some("SHA256_MISMATCH".into()),
                retryable: false,
            };
            return env;
        }
    }

    let lines: Vec<&str> = content.lines().collect();
    let total_lines = lines.len();

    // 3) 模式解析 → 命中行集合（契约不符一律 mismatch）
    let numbered: Vec<NumberedLine> = match mode {
        ReadMode::Lines(start, end) => {
            if *start == 0 || start > end {
                return mismatch(
                    env,
                    t0,
                    "INVALID_RANGE",
                    &format!("非法行区间 [{start}, {end}]（1-based 闭区间，start ≤ end）"),
                    json!({ "mode": "lines" }),
                );
            }
            let end = (*end).min(total_lines);
            (*start..=end)
                .map(|n| NumberedLine {
                    no: n,
                    text: lines[n - 1].to_string(),
                })
                .collect()
        }
        ReadMode::Section(id) => {
            let toc = build_toc(&content);
            let Some(entry) = toc.iter().find(|e| &e.id == id) else {
                let ids: Vec<&str> = toc.iter().map(|e| e.id.as_str()).collect();
                return mismatch(
                    env,
                    t0,
                    "SECTION_NOT_FOUND",
                    &format!("toc 中无节 id `{id}`"),
                    json!({ "mode": "section", "available_ids": ids }),
                );
            };
            let [start, end] = entry.lines;
            (start..=end.min(total_lines))
                .map(|n| NumberedLine {
                    no: n,
                    text: lines[n - 1].to_string(),
                })
                .collect()
        }
        ReadMode::Grep(keyword) => {
            if keyword.is_empty() {
                return mismatch(
                    env,
                    t0,
                    "EMPTY_KEYWORD",
                    "grep 关键词不能为空",
                    json!({ "mode": "grep" }),
                );
            }
            lines
                .iter()
                .enumerate()
                .filter(|(_, l)| l.contains(keyword.as_str()))
                .map(|(i, l)| NumberedLine {
                    no: i + 1,
                    text: format!("{}: {}", i + 1, l),
                })
                .collect()
        }
    };

    // 4) max_chars 硬上限：按行装入，装不下即停（行级游标）；
    //    首行即超限的极端情况按字符边界截断该行（绝不按字节切）。
    let mut body = String::new();
    let mut used = 0usize;
    let mut next_cursor: Option<String> = None;
    let mut last_no: Option<usize> = None;
    let mut first_no: Option<usize> = None;
    for nl in &numbered {
        let piece_chars = nl.text.chars().count() + if body.is_empty() { 0 } else { 1 };
        if used + piece_chars > max_chars {
            if body.is_empty() {
                // 单行超限：字符边界截断，游标指向下一行
                body.push_str(&truncate_chars(&nl.text, max_chars));
                first_no = Some(nl.no);
                last_no = Some(nl.no);
            }
            next_cursor = Some(nl.no.to_string());
            break;
        }
        if !body.is_empty() {
            body.push('\n');
        }
        body.push_str(&nl.text);
        used += piece_chars;
        first_no.get_or_insert(nl.no);
        last_no = Some(nl.no);
    }
    let has_more = next_cursor.is_some();

    // 5) 组装信封
    env.status = if has_more {
        EnvelopeStatus::Truncated
    } else {
        EnvelopeStatus::Ok
    };
    env.summary = truncate_chars(&body, DEFAULT_MAX_SUMMARY_CHARS);
    env.data = json!({
        "mode": mode.label(),
        "content": body,
        "range": match (first_no, last_no) {
            (Some(a), Some(b)) => json!([a, b]),
            _ => Value::Null,
        },
        "has_more": has_more,
        "next_cursor": next_cursor,
        "sha256": sha,
        "total_lines": total_lines,
        "path": path.to_string_lossy(),
    });
    env.artifacts.push(ArtifactRef {
        id: format!("art-{}", &sha256_hex(&content)[..8]),
        artifact_type: "text".into(),
        mime: "text/plain".into(),
        path: path.to_string_lossy().into_owned(),
        char_count: content.chars().count(),
        line_count: total_lines,
        sha256: sha256_hex(&content),
    });
    env.meta = EnvelopeMeta {
        duration_ms: t0.elapsed().as_millis() as u64,
        cost_tokens: estimate_tokens(&body) as u64,
        side_effects: false,
        error_code: None,
        retryable: false,
    };
    env
}

fn mismatch(
    mut env: ResponseEnvelope,
    t0: Instant,
    code: &str,
    summary: &str,
    data: serde_json::Value,
) -> ResponseEnvelope {
    env.status = EnvelopeStatus::Mismatch;
    env.summary = truncate_chars(summary, DEFAULT_MAX_SUMMARY_CHARS);
    env.data = data;
    env.meta = EnvelopeMeta {
        duration_ms: t0.elapsed().as_millis() as u64,
        cost_tokens: 0,
        side_effects: false,
        error_code: Some(code.into()),
        retryable: false,
    };
    env
}
