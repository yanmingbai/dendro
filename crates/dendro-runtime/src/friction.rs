//! 摩擦日志摄入与工作空间编译（docs/03 H.4）：
//! 本机工具的真实报错 / 操作日志 → `FrictionRecord` → `friction.detected` 事件 +
//! `WorkspaceSnapshot`（GWT 工作空间），全程确定性、脱敏先行。
//!
//! 脱敏纪律：命中凭据标记的行正文整体替换为 `[redacted:m<标记哈希前 4 位>/…]`
//! （用标记指纹而非标记名，防止占位符自身二次命中扫描）；其余去控制字符并截断至 160 字符。

use std::path::Path;

use chrono::{DateTime, NaiveDateTime, Utc};
use dendro_proto::{
    find_forbidden_markers, EventKind, FactStatus, FrictionDetectedData, FrictionType, Trust,
    WorkspaceSnapshot,
};
use dendro_store::{FactStore, Result, StoreError};

use crate::probe::sha256_hex;
use crate::step::StepVerdict;
use crate::trace_sink::TraceSink;

/// 脱敏后摘要的截断长度（docs/03 H.4）。
pub const SUMMARY_MAX_CHARS: usize = 160;

/// 快照默认生效约束（宪法 A3 / 权限档 T2 / R3 纪律）。
pub const DEFAULT_CONSTRAINTS: &[&str] = &["A3 不外发", "T2 权限档", "R3 不得自动执行"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
    Info,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Info => "info",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrictionRecord {
    /// 来源工具名（`[source]` 前缀 / JSONL 字段；缺省 `log` 或 `jsonl`）。
    pub source: String,
    /// 脱敏 + 截断后的一行摘要。
    pub summary: String,
    pub severity: Severity,
    pub friction_type: FrictionType,
    pub timestamp: Option<DateTime<Utc>>,
    /// 是否触发过凭据脱敏（原文已丢弃）。
    pub redacted: bool,
}

impl FrictionRecord {
    /// 确定性 trace 关联 id：`friction-<sha256(source|summary|ts) 前 16 位>`。
    pub fn trace_id(&self) -> String {
        let ts_part = self
            .timestamp
            .map(|t| t.timestamp_micros().to_string())
            .unwrap_or_else(|| "none".into());
        format!(
            "friction-{}",
            &sha256_hex(&format!("{}|{}|{}", self.source, self.summary, ts_part))[..16]
        )
    }
}

/// 脱敏：命中凭据标记 → 整体替换为占位符；否则去控制字符 + 截断。
///
/// 占位符用**标记指纹**（`m<sha256 前 4 位>`）而不是标记名本身——标记名多为纯字母词
/// （如 password），直接写进占位符会二次命中扫描、把合法摘要挡死（自指 bug，实测修掉）。
pub fn sanitize(text: &str) -> (String, bool) {
    let markers = find_forbidden_markers(text);
    if !markers.is_empty() {
        let names: Vec<String> = markers
            .iter()
            .map(|m| format!("m{}", &sha256_hex(m)[..4]))
            .collect();
        return (format!("[redacted:{}]", names.join("/")), true);
    }
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = flat.trim();
    if trimmed.chars().count() <= SUMMARY_MAX_CHARS {
        (trimmed.to_string(), false)
    } else {
        let cut: String = trimmed.chars().take(SUMMARY_MAX_CHARS).collect();
        (format!("{cut}…"), false)
    }
}

fn classify_severity(lower: &str) -> Severity {
    const ERROR_WORDS: &[&str] = &[
        "error", "failed", "failure", "panic", "fatal", "denied", "refused", "错误", "失败", "拒绝",
    ];
    const WARN_WORDS: &[&str] = &["warn", "警告"];
    if ERROR_WORDS.iter().any(|w| lower.contains(w)) {
        Severity::Error
    } else if WARN_WORDS.iter().any(|w| lower.contains(w)) {
        Severity::Warning
    } else {
        Severity::Info
    }
}

/// friction_type 关键词映射（docs/03 H.4，按序匹配；枚举封闭，兜底 manual_workaround）。
fn classify_type(lower: &str) -> FrictionType {
    const CHANNEL: &[&str] = &[
        "timeout",
        "timed out",
        "connection",
        "unavailable",
        "refused",
        "network",
        "超时",
        "连接",
    ];
    const MISSING: &[&str] = &[
        "not found",
        "no such",
        "missing",
        "command not found",
        "缺失",
        "找不到",
    ];
    const LOCATE: &[&str] = &["locate", "selector", "element", "定位"];
    if CHANNEL.iter().any(|w| lower.contains(w)) {
        FrictionType::ChannelUnavailable
    } else if MISSING.iter().any(|w| lower.contains(w)) {
        FrictionType::MissingPrimitive
    } else if LOCATE.iter().any(|w| lower.contains(w)) {
        FrictionType::LocateRepeatedFailure
    } else {
        FrictionType::ManualWorkaround
    }
}

fn parse_ts_exact(s: &str) -> Option<DateTime<Utc>> {
    let s = s.trim();
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.fZ",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%SZ",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
    ] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(s, fmt) {
            return Some(dt.and_utc());
        }
    }
    None
}

/// 行首固定长度时间戳（尽力而为，文档口径见 docs/03 H.4）。
fn parse_ts_prefix(line: &str) -> Option<(DateTime<Utc>, usize)> {
    for (fmt, len) in [
        ("%Y-%m-%dT%H:%M:%S", 19usize),
        ("%Y-%m-%d %H:%M:%S", 19),
        ("%Y-%m-%dT%H:%M:%SZ", 20),
        ("%Y-%m-%d %H:%M", 16),
    ] {
        if line.len() >= len {
            if let Ok(dt) = NaiveDateTime::parse_from_str(&line[..len], fmt) {
                return Some((dt.and_utc(), len));
            }
        }
    }
    None
}

fn json_str<'a>(v: &'a serde_json::Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .filter_map(|k| v.get(*k))
        .find_map(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn json_ts(v: &serde_json::Value) -> Option<DateTime<Utc>> {
    if let Some(s) = json_str(v, &["ts", "time", "timestamp", "datetime"]) {
        return parse_ts_exact(s);
    }
    let epoch = ["ts", "time", "timestamp"]
        .iter()
        .filter_map(|k| v.get(*k))
        .find_map(|x| x.as_u64());
    epoch.and_then(|n| {
        if n > 1_000_000_000_000 {
            DateTime::from_timestamp_millis(n as i64)
        } else {
            DateTime::from_timestamp(n as i64, 0)
        }
    })
}

fn parse_jsonl_line(line: &str) -> Option<FrictionRecord> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    v.as_object()?;
    let message = json_str(&v, &["msg", "message", "error", "text", "log"])
        .unwrap_or(line)
        .to_string();
    let source = json_str(&v, &["source", "tool", "component", "app"])
        .unwrap_or("jsonl")
        .to_lowercase();
    let level = json_str(&v, &["level", "severity", "prio"]).unwrap_or("");
    let lower_msg = message.to_lowercase();
    let severity = if ["error", "err", "fatal", "panic", "crit"]
        .iter()
        .any(|w| level.to_lowercase().contains(w))
    {
        Severity::Error
    } else if ["warn", "warning"]
        .iter()
        .any(|w| level.to_lowercase().contains(w))
    {
        Severity::Warning
    } else {
        classify_severity(&lower_msg)
    };
    let (summary, redacted) = sanitize(&message);
    Some(FrictionRecord {
        source,
        summary,
        severity,
        friction_type: classify_type(&lower_msg),
        timestamp: json_ts(&v),
        redacted,
    })
}

fn parse_plain_line(line: &str) -> Option<FrictionRecord> {
    let (timestamp, rest) = match parse_ts_prefix(line) {
        Some((ts, len)) => (Some(ts), line.get(len..)?.trim_start()),
        None => (None, line.trim_start()),
    };
    // [source] 前缀（切片用 get 防多字节字符边界 panic）
    let (source, message) = match rest.strip_prefix('[').and_then(|r| r.find(']')) {
        Some(end) => {
            let raw = rest.get(1..1 + end)?;
            let rest_after = rest.get(end + 2..)?.trim_start();
            let (s, _) = sanitize(raw);
            (s.to_lowercase(), rest_after.to_string())
        }
        None => ("log".to_string(), rest.to_string()),
    };
    if message.trim().is_empty() {
        return None;
    }
    let lower_line = line.to_lowercase();
    let (summary, redacted) = sanitize(&message);
    Some(FrictionRecord {
        source,
        summary,
        severity: classify_severity(&lower_line),
        friction_type: classify_type(&lower_line),
        timestamp,
        redacted,
    })
}

/// 从纯文本报错日志或 JSONL 提取摩擦条目；空行跳过，解析不出的行按纯文本兜底。
pub fn parse_friction_lines(input: &str) -> Vec<FrictionRecord> {
    let mut out = Vec::new();
    for line in input.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let trimmed = line.trim();
        let parsed = if trimmed.starts_with('{') {
            parse_jsonl_line(trimmed).or_else(|| parse_plain_line(trimmed))
        } else {
            parse_plain_line(trimmed)
        };
        if let Some(rec) = parsed {
            out.push(rec);
        }
    }
    out
}

/// GWT 工作空间编译器（docs/03 H.1 / H.4）。
pub struct WorkspaceBuilder;

impl WorkspaceBuilder {
    /// 摩擦记录 + 事实库 → 快照；`grounded_facts` 只收 verified 且 trusted 且相关的事实，
    /// 产出必须过 `snapshot.validate()`（GWT 硬约束）。
    pub fn build(
        record: &FrictionRecord,
        facts: &FactStore,
        token_budget: usize,
    ) -> Result<WorkspaceSnapshot> {
        let grounded = relevant_facts(record, facts)?;
        let snapshot = WorkspaceSnapshot {
            trace_id: record.trace_id(),
            current_goal: format!("处置摩擦[{}]：{}", record.severity.as_str(), record.summary),
            active_constraints: DEFAULT_CONSTRAINTS.iter().map(|s| s.to_string()).collect(),
            grounded_facts: grounded,
            recent_anomalies: vec![format!("[{}] {}", record.source, record.summary)],
            token_budget,
            created_at: record.timestamp.unwrap_or_else(Utc::now),
        };
        let violations = snapshot.validate();
        if !violations.is_empty() {
            return Err(StoreError::Invalid {
                what: format!("WorkspaceSnapshot {}", snapshot.trace_id),
                details: violations
                    .iter()
                    .map(|v| v.to_string())
                    .collect::<Vec<_>>()
                    .join("; "),
            });
        }
        Ok(snapshot)
    }
}

/// grounded 相关性（docs/03 H.4）：verified + trusted，且 ①来源名出现在 id/subject
/// （占位来源 log/jsonl 除外）或 ②subject（≥4 字符）是摘要子串。宁缺毋滥。
fn relevant_facts(record: &FrictionRecord, facts: &FactStore) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let source = record.source.to_lowercase();
    let source_usable = !source.is_empty() && source != "log" && source != "jsonl";
    for id in facts.ids()? {
        let Ok(fact) = facts.current(&id) else {
            continue;
        };
        if fact.status != FactStatus::Verified || fact.trust != Trust::Trusted {
            continue;
        }
        let subject = fact.subject.to_lowercase();
        let id_lower = fact.id.to_lowercase();
        let by_source = source_usable && (subject.contains(&source) || id_lower.contains(&source));
        let by_content = fact.subject.chars().count() >= 4
            && !fact.subject.is_empty()
            && record.summary.contains(fact.subject.as_str());
        if by_source || by_content {
            out.push(fact.id.clone());
        }
    }
    out.sort();
    Ok(out)
}

/// 摄入器：写 `friction.detected`（复用现有标签）+ 编译快照。
pub struct FrictionIngestor {
    facts: FactStore,
    sink: TraceSink,
}

impl FrictionIngestor {
    /// 目录布局与 FactCycle 一致：`<root>/facts`、`<root>/trace.jsonl`。
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        Ok(Self {
            facts: FactStore::open(root.join("facts"))?,
            sink: TraceSink::open(root.join("trace.jsonl"), "friction-ingest")?,
        })
    }

    pub fn facts(&self) -> &FactStore {
        &self.facts
    }

    pub fn trace_path(&self) -> &Path {
        self.sink.path()
    }

    /// 一条摩擦 → 1 条 `friction.detected` 事件 + 1 份快照。
    pub fn record_friction(
        &mut self,
        record: &FrictionRecord,
        token_budget: usize,
    ) -> Result<WorkspaceSnapshot> {
        let snapshot = WorkspaceBuilder::build(record, &self.facts, token_budget)?;
        let ts_wall = record.timestamp.unwrap_or_else(Utc::now);
        self.sink.append_at(
            &snapshot.trace_id,
            "friction.detected",
            ts_wall,
            EventKind::FrictionDetected(FrictionDetectedData {
                friction_type: record.friction_type,
                wanted: record.summary.clone(),
                workaround_cost: None,
                frequency: None,
                feasible_path: None,
                tier_feasible: None,
                step_id: None,
            }),
        )?;
        Ok(snapshot)
    }
}

/// 批处理统计（CLI 打印 / 测试断言口径）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IngestStats {
    /// 解析出的摩擦条数。
    pub parsed: usize,
    /// 实际写入 friction.detected 的条数。
    pub ingested: usize,
    /// L4 调用被接受的条数。
    pub accepted: usize,
    /// L4 拦截 / 拒绝分布（error class 升序）。
    pub blocked: Vec<(String, usize)>,
    /// Accepted 候选落库 `ProposalStore` 的条数（docs/03 H.5）。
    pub proposals_stored: usize,
    /// 落库时命中同内容去重的条数。
    pub proposals_duplicate: usize,
    /// 落库时被待批队列容量拒绝的条数。
    pub proposals_capacity: usize,
}

impl IngestStats {
    pub fn tally(&mut self, verdict: &StepVerdict) {
        match verdict.error_class() {
            None => self.accepted += 1,
            Some(class) => {
                match self.blocked.iter_mut().find(|(c, _)| c == class) {
                    Some((_, n)) => *n += 1,
                    None => self.blocked.push((class.to_string(), 1)),
                }
                self.blocked.sort();
            }
        }
    }

    pub fn blocked_total(&self) -> usize {
        self.blocked.iter().map(|(_, n)| n).sum()
    }
}
