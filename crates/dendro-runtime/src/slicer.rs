//! H.10 输入切片器（docs/03 v2.16）：超长用户输入绝不整段进上下文——
//! 原文落盘为 artifact，上下文只留「首行预览 + 末行用户意图 + 指针 + 目录/锚点」，
//! 后续按需经 `read_artifact` 切片取回。**绝不调用 LLM 做自由散文摘要**，
//! 四种策略全部确定性：MarkdownToc > LogErrorAnchors > StructuredSample > LineChunks。

use std::path::Path;

use dendro_store::StoreError;

use crate::artifact::{build_toc, TocEntry};
use crate::envelope::ArtifactRef;
use crate::probe::sha256_hex;

/// 报错锚点关键词（大小写敏感，确定性口径）。
const ERROR_TOKENS: [&str; 4] = ["error", "panic", "Exception", "failed"];

/// 切片策略触发阈值：报错锚点行 ≥ 该值才走 LogErrorAnchors（密度达标）。
const MIN_ERROR_ANCHORS: usize = 2;

fn default_threshold_chars() -> usize {
    800
}
fn default_head_lines() -> usize {
    3
}
fn default_tail_lines() -> usize {
    4
}
fn default_chunk_lines() -> usize {
    100
}
fn default_max_error_anchors() -> usize {
    5
}

/// 切片器配置（全部有确定性默认值）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SlicerConfig {
    /// 超过该字符数才切片（含等号不切）。
    #[serde(default = "default_threshold_chars")]
    pub threshold_chars: usize,
    /// compact_input 保留的首部预览行数。
    #[serde(default = "default_head_lines")]
    pub head_lines: usize,
    /// compact_input 保留的末尾用户意图行数。
    #[serde(default = "default_tail_lines")]
    pub tail_lines: usize,
    /// LineChunks 兜底策略的每段行数。
    #[serde(default = "default_chunk_lines")]
    pub chunk_lines: usize,
    /// LogErrorAnchors 最多携带的锚点条数。
    #[serde(default = "default_max_error_anchors")]
    pub max_error_anchors: usize,
}

impl Default for SlicerConfig {
    fn default() -> Self {
        Self {
            threshold_chars: default_threshold_chars(),
            head_lines: default_head_lines(),
            tail_lines: default_tail_lines(),
            chunk_lines: default_chunk_lines(),
            max_error_anchors: default_max_error_anchors(),
        }
    }
}

/// 命中的切片策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SliceKind {
    /// ATX `#` 标题 → 复用 `build_toc` 的确定性目录。
    MarkdownToc,
    /// 报错锚点（error/panic/Exception/failed 行，密度达标）。
    LogErrorAnchors,
    /// JSON 对象（顶层键名）或 CSV（表头）结构样例。
    StructuredSample,
    /// 兜底：每 `chunk_lines` 行一段的伪目录。
    LineChunks,
}

impl SliceKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            SliceKind::MarkdownToc => "markdown_toc",
            SliceKind::LogErrorAnchors => "log_error_anchors",
            SliceKind::StructuredSample => "structured_sample",
            SliceKind::LineChunks => "line_chunks",
        }
    }
}

/// 切片结果：`Inline` 原样直通；`Sliced` 携带压缩输入 + 产物指针。
#[derive(Debug, Clone, PartialEq)]
pub enum SliceResult {
    Inline(String),
    Sliced {
        compact_input: String,
        artifact: ArtifactRef,
        kind: SliceKind,
        toc: Vec<TocEntry>,
        /// 命中 `known_artifacts` 同 sha256 → 复用旧引用，零重复落盘。
        deduplicated: bool,
    },
}

/// 输入切片：≤ 阈值原样返回；超长 → sha256 去重 → 落盘 → 四策略择一 → 组装 compact_input。
pub fn slice_input(
    input: &str,
    artifact_dir: &Path,
    known_artifacts: &[ArtifactRef],
    cfg: &SlicerConfig,
) -> Result<SliceResult, StoreError> {
    let chars = input.chars().count();
    if chars <= cfg.threshold_chars {
        return Ok(SliceResult::Inline(input.to_string()));
    }
    let sha = sha256_hex(input);

    // 去重：同内容已落盘 → 复用旧 ArtifactRef，绝不再写
    let deduplicated = known_artifacts.iter().any(|a| a.sha256 == sha);
    let lines: Vec<&str> = input.lines().collect();
    let toc_full = build_toc(input);

    // 策略判定（优先级固定，全部确定性）
    let (kind, toc, extra) = classify(input, &lines, &toc_full, cfg);

    // 落盘（去重命中则跳过写盘，直接复用旧引用）
    let artifact = match known_artifacts.iter().find(|a| a.sha256 == sha) {
        Some(existing) => existing.clone(),
        None => {
            std::fs::create_dir_all(artifact_dir).map_err(StoreError::Io)?;
            let ext = if matches!(kind, SliceKind::MarkdownToc) {
                "md"
            } else {
                "txt"
            };
            let path = artifact_dir.join(format!("input-{}.{}", &sha[..8], ext));
            std::fs::write(&path, input).map_err(StoreError::Io)?;
            ArtifactRef {
                id: format!("art-{}", &sha[..8]),
                artifact_type: "text".into(),
                mime: if ext == "md" {
                    "text/markdown".into()
                } else {
                    "text/plain".into()
                },
                path: path.to_string_lossy().into_owned(),
                char_count: chars,
                line_count: lines.len(),
                sha256: sha.clone(),
            }
        }
    };

    let compact_input = compact(&lines, &artifact, kind, &toc, &extra, cfg);
    Ok(SliceResult::Sliced {
        compact_input,
        artifact,
        kind,
        toc,
        deduplicated,
    })
}

/// 策略分类：返回 (kind, toc, 附加块)。附加块 = 报错锚点行或结构化样例描述。
fn classify(
    input: &str,
    lines: &[&str],
    toc_full: &[TocEntry],
    cfg: &SlicerConfig,
) -> (SliceKind, Vec<TocEntry>, Vec<String>) {
    // 1) ATX 标题 → MarkdownToc
    if !toc_full.is_empty() {
        return (SliceKind::MarkdownToc, toc_full.to_vec(), vec![]);
    }
    // 2) 报错锚点密度达标 → LogErrorAnchors
    let anchors: Vec<String> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| ERROR_TOKENS.iter().any(|t| l.contains(t)))
        .take(cfg.max_error_anchors)
        .map(|(i, l)| format!("L{}: {}", i + 1, truncate_line(l, 120)))
        .collect();
    if anchors.len() >= MIN_ERROR_ANCHORS {
        return (SliceKind::LogErrorAnchors, vec![], anchors);
    }
    // 3) JSON 对象 / CSV → StructuredSample
    let first = lines
        .iter()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim());
    if let Some(head) = first {
        if head.starts_with('{') {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(input) {
                if let Some(obj) = v.as_object() {
                    let keys: Vec<String> = obj.keys().cloned().collect();
                    let sample: Vec<String> = lines.iter().take(3).map(|l| l.to_string()).collect();
                    return (
                        SliceKind::StructuredSample,
                        vec![],
                        vec![
                            format!("JSON 顶层键: {}", keys.join(", ")),
                            format!("总行数: {}", lines.len()),
                            format!("前 3 行样例:\n{}", sample.join("\n")),
                        ],
                    );
                }
            }
        }
        if head.contains(',') {
            let second = lines
                .iter()
                .skip_while(|l| l.trim().is_empty())
                .nth(1)
                .map(|l| l.trim());
            if second.is_some_and(|l| l.contains(',')) {
                let sample: Vec<String> = lines.iter().take(3).map(|l| l.to_string()).collect();
                return (
                    SliceKind::StructuredSample,
                    vec![],
                    vec![
                        format!("CSV 表头: {head}"),
                        format!("总行数: {}", lines.len()),
                        format!("前 3 行样例:\n{}", sample.join("\n")),
                    ],
                );
            }
        }
    }
    // 4) 兜底 → LineChunks（每 chunk_lines 行一段伪目录）
    let mut toc = Vec::new();
    let total = lines.len();
    let step = cfg.chunk_lines.max(1);
    let mut start = 1usize;
    let mut idx = 1usize;
    while start <= total {
        let end = (start + step - 1).min(total);
        let chars: usize = lines[start - 1..end]
            .iter()
            .map(|l| l.chars().count() + 1)
            .sum();
        toc.push(TocEntry {
            id: format!("chunk-{idx:03}"),
            section: format!("lines {start}-{end}"),
            lines: [start, end],
            chars,
        });
        start = end + 1;
        idx += 1;
    }
    (SliceKind::LineChunks, toc, vec![])
}

/// 组装 compact_input：头部预览 + 末尾用户意图 + 产物指针 + 目录/锚点（顺序固定）。
fn compact(
    lines: &[&str],
    artifact: &ArtifactRef,
    kind: SliceKind,
    toc: &[TocEntry],
    extra: &[String],
    cfg: &SlicerConfig,
) -> String {
    let total = lines.len();
    let h = cfg.head_lines.min(total);
    let t = cfg.tail_lines.min(total.saturating_sub(h));
    let mut out = String::new();
    out.push_str(&format!(
        "[slicer:{}] 原始输入 {} 字符 / {} 行 → 已落盘 {}（id={} sha256={}…）\n",
        kind.as_str(),
        artifact.char_count,
        artifact.line_count,
        artifact.path,
        artifact.id,
        &artifact.sha256[..8]
    ));
    out.push_str(&format!("--- 首 {h} 行预览 ---\n"));
    for l in &lines[..h] {
        out.push_str(l);
        out.push('\n');
    }
    out.push_str(&format!("--- 末 {t} 行（用户意图）---\n"));
    for l in &lines[total - t..] {
        out.push_str(l);
        out.push('\n');
    }
    if !extra.is_empty() {
        out.push_str(&format!("--- 锚点/结构（{} 条）---\n", extra.len()));
        for e in extra {
            out.push_str(e);
            out.push('\n');
        }
    }
    if !toc.is_empty() {
        out.push_str(&format!("--- 目录（{} 条）---\n", toc.len()));
        for e in toc {
            out.push_str(&format!(
                "- {}: {}（L{}-{}，{} 字符）\n",
                e.id, e.section, e.lines[0], e.lines[1], e.chars
            ));
        }
    }
    out
}

fn truncate_line(line: &str, max_chars: usize) -> String {
    let trimmed = line.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let cut: String = trimmed.chars().take(max_chars - 1).collect();
        format!("{cut}…")
    }
}
