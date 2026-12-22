//! H.11 Qoder 只读审计适配器（docs/03 v2.17）：把 Qoder 会话 JSONL 单向翻译成
//! 年轮 `ResponseEnvelope`（五态）+ `TraceStore` 事件（step.act / error / friction.detected）。
//!
//! 纪律：**只读**（绝不改写源文件）、脱敏（trace 只存哈希/字符数/截断摘要，原文不入）、
//! 畸形行绝不静默丢弃（`wrap_invalid_envelope` → mismatch）、
//! **usage token 恒 0 盲区显式标注 `token_source="unknown"`**（绝不伪造成真实 0 消耗），
//! 本地字符数估算 `estimated_tokens_local` 单独存放、两字段严格分开。

use std::collections::BTreeMap;
use std::path::Path;

use dendro_proto::{
    Blame, EventKind, FailureClass, FrictionDetectedData, FrictionType, StepActData, StepStatus,
};
use dendro_store::{Result, StoreError};
use serde_json::Value;

use crate::context::estimate_tokens;
use crate::envelope::{
    guardrail_response, wrap_invalid_envelope, EnvelopeLimits, EnvelopeMeta, EnvelopeStatus,
    ResponseEnvelope,
};
use crate::friction::sanitize;
use crate::probe::sha256_hex;
use crate::trace_sink::TraceSink;

/// 一条已见 tool_use、等待 tool_result 配对的挂起调用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingToolUse {
    pub tool_use_id: String,
    pub name: String,
    pub input_chars: usize,
    /// Bash 的 `input.command` 原文（v2.22 假摩擦白名单需要；其余工具为 None）。
    pub command: Option<String>,
}

/// usage 盲区的单遍扫描状态（assistant 行更新，tool 行读取）。
#[derive(Debug, Clone, PartialEq)]
pub struct UsageState {
    /// 见过的 usage 记录数。
    pub records: usize,
    /// token 维度全 0（或缺失）的记录数——Qoder 实测恒等于 records。
    pub token_source_unknown: usize,
    /// credits 累计（Qoder 侧唯一非零的计量维度，仅审计参考）。
    pub credits_total: f64,
    /// 最近一次 usage 的 token 是否全 0；**缺省 true（fail-closed：没见过 usage 一律按 unknown）**。
    pub last_all_zero: bool,
}

impl Default for UsageState {
    fn default() -> Self {
        Self {
            records: 0,
            token_source_unknown: 0,
            credits_total: 0.0,
            last_all_zero: true,
        }
    }
}

/// 单行翻译产物。
#[derive(Debug, Clone, PartialEq)]
pub enum LineTranslation {
    /// 工具闭环（tool_use ↔ tool_result 配对完成）。
    Tool {
        envelope: ResponseEnvelope,
        /// 成功 → step.act（装箱避免枚举变体尺寸悬殊）；失败/中断 → None。
        step_act: Option<Box<StepActData>>,
        /// 失败/中断 → (class, message)；成功 → None。
        error_trace: Option<(String, String)>,
        /// 按既有规则回流的摩擦类型；成功 → None。
        friction: Option<FrictionType>,
    },
    /// 畸形/无法解析行：绝不静默丢弃。
    Malformed {
        envelope: ResponseEnvelope,
        error_trace: (String, String),
    },
    /// 与工具闭环无关的行（配置/快照/文本轮次等），只计数。
    Ignored,
}

/// 审计简报统计。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct QoderIngestStats {
    pub lines_total: usize,
    pub tool_ok: usize,
    pub tool_error: usize,
    pub tool_blocked: usize,
    pub malformed: usize,
    pub ignored: usize,
    /// 摩擦事件按 FrictionType 汇总（键 = snake_case 标签）。
    pub friction_by_type: BTreeMap<String, usize>,
    pub usage: UsageState,
    pub artifacts_spilled: usize,
    /// 未配对即文件结束的 tool_use 数（悬空调用，显式计数不静默）。
    pub pending_unmatched: usize,
    /// 本次运行跳过的已入库行数（游标快路径 + 确定性 event_id 命中去重，v2.19 真增量）。
    pub skipped_duplicates: usize,
    /// 检测到源文件被截断/重写 → 显式回退全量重扫（靠 event_id 去重，不静默丢数据）。
    pub rewound: bool,
    /// v2.22 假摩擦白名单命中数：Bash 单段探测命令正常 exit 1，闭环与 error 照记、**不产 friction**。
    pub benign_nonzero: usize,
}

impl QoderIngestStats {
    /// `token_source=unknown` 占比（无 usage 记录 → None，不脑补）。
    pub fn token_unknown_ratio(&self) -> Option<f64> {
        if self.usage.records == 0 {
            None
        } else {
            Some(self.usage.token_source_unknown as f64 / self.usage.records as f64)
        }
    }
}

/// 提取 tool_result 的文本内容（str 或 [{type:"text",text}] 两种真实形态）。
fn result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|it| it.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn friction_label(t: FrictionType) -> &'static str {
    match t {
        FrictionType::MissingPrimitive => "missing_primitive",
        FrictionType::ChannelUnavailable => "channel_unavailable",
        FrictionType::LocateRepeatedFailure => "locate_repeated_failure",
        FrictionType::ManualWorkaround => "manual_workaround",
    }
}

/// 报错文本 → (error_code, FrictionType, retryable)：确定性关键词规则，零模型。
fn classify_failure(
    text_lower: &str,
    exit_code: Option<i64>,
    interrupted: bool,
) -> (&'static str, FrictionType, bool) {
    if interrupted {
        return ("QODER_INTERRUPTED", FrictionType::ChannelUnavailable, false);
    }
    if text_lower.contains("timed out") || text_lower.contains("timeout") {
        return ("QODER_TIMEOUT", FrictionType::ChannelUnavailable, true);
    }
    if text_lower.contains("no such file")
        || text_lower.contains("not found")
        || text_lower.contains("找不到")
    {
        return (
            "QODER_FILE_NOT_FOUND",
            FrictionType::LocateRepeatedFailure,
            true,
        );
    }
    if exit_code.is_some_and(|c| c != 0) {
        return ("QODER_NONZERO_EXIT", FrictionType::ManualWorkaround, true);
    }
    ("QODER_TOOL_ERROR", FrictionType::ManualWorkaround, true)
}

/// v2.22 假摩擦白名单（docs/03 H.11 幂等段后）：**保守**判定「探测语义命令的正常非零退出」。
///
/// 仅当 `tool=Bash`、`exit_code=1`、命令为**单段**（无 `&&`/`||`/`;`/`|`/换行，无 `$()`/反引号
/// 替换）且首 token ∈ {grep, rg, pgrep, pkill, test, [} 才成立——这些命令的 exit 1 是
/// 「无匹配/条件假」的正常语义，不是摩擦。其余一律 **false（fail-closed）**：exit 2（用法错）、
/// exit 143（SIGTERM 反噬）、复合链（首段失败污染整链退出码）、命令缺失、其他工具或命令，
/// 全部照常记摩擦。
pub fn benign_probe_exit(tool_name: &str, command: Option<&str>, exit_code: Option<i64>) -> bool {
    if tool_name != "Bash" || exit_code != Some(1) {
        return false;
    }
    let Some(raw) = command.map(str::trim) else {
        return false;
    };
    if raw.is_empty()
        || raw.contains("&&")
        || raw.contains("||")
        || raw.contains(';')
        || raw.contains('|')
        || raw.contains("$(")
        || raw.contains('`')
        || raw.contains('\n')
    {
        return false;
    }
    matches!(
        raw.split_whitespace().next().unwrap_or(""),
        "grep" | "rg" | "pgrep" | "pkill" | "test" | "["
    )
}

/// 单行翻译（纯函数：不写盘、不留痕；`pending`/`usage` 为单遍扫描的跨行状态）。
///
/// `file_id` = 源文件规范化路径 sha256 前 12 位（避免绝对路径泄漏）；
/// `line_sha8` = 该行内容 sha256 前 8 位。二者与 `line_no` 组成幂等指纹
/// `(source_file_id, line_no, line_sha256)`，request_id / event_id 全部确定性派生自此，
/// 同一行重跑标识稳定（v2.19 真增量去重的根基）。
pub fn translate_line(
    line_no: usize,
    file_id: &str,
    line_sha8: &str,
    raw: &str,
    pending: &mut BTreeMap<String, PendingToolUse>,
    usage: &mut UsageState,
) -> Vec<LineTranslation> {
    let request_id = format!("qdr-{file_id}-l{line_no}-{line_sha8}");
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return vec![LineTranslation::Ignored];
    }
    let rec: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(_) => {
            // 畸形行：统一无信封拦截（超长原文由调用方决定落盘目录）
            let (clean, _) = sanitize(&truncate_chars_local(trimmed, 500));
            let mut env = wrap_invalid_envelope(&request_id, &clean, None);
            env.data["source"] = Value::String("qoder".into());
            env.data["line"] = Value::from(line_no);
            return vec![LineTranslation::Malformed {
                envelope: env,
                error_trace: (
                    "qoder.malformed_line".to_string(),
                    format!(
                        "第 {line_no} 行无法解析为 JSON（前 80 字符）: {}",
                        truncate_chars_local(&clean, 80)
                    ),
                ),
            }];
        }
    };

    match rec.get("type").and_then(Value::as_str) {
        Some("assistant") => {
            let mut out = Vec::new();
            // usage 盲区扫描：token 维度全 0 → unknown；credits 单独累计
            if let Some(u) = rec.pointer("/message/usage") {
                usage.records += 1;
                let tokens_zero = [
                    "input_tokens",
                    "output_tokens",
                    "cache_read_input_tokens",
                    "cache_creation_input_tokens",
                ]
                .iter()
                .all(|k| u.get(*k).and_then(Value::as_u64).unwrap_or(0) == 0);
                if tokens_zero {
                    usage.token_source_unknown += 1;
                }
                usage.last_all_zero = tokens_zero;
                usage.credits_total += u.get("credits").and_then(Value::as_f64).unwrap_or(0.0);
            }
            // tool_use → 挂起等待配对
            if let Some(items) = rec.pointer("/message/content").and_then(Value::as_array) {
                for item in items {
                    if item.get("type").and_then(Value::as_str) == Some("tool_use") {
                        let id = item.get("id").and_then(Value::as_str).unwrap_or_default();
                        if id.is_empty() {
                            continue;
                        }
                        pending.insert(
                            id.to_string(),
                            PendingToolUse {
                                tool_use_id: id.to_string(),
                                name: item
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("unknown")
                                    .to_string(),
                                input_chars: item
                                    .get("input")
                                    .map(|v| v.to_string().chars().count())
                                    .unwrap_or(0),
                                command: item
                                    .pointer("/input/command")
                                    .and_then(Value::as_str)
                                    .map(str::to_string),
                            },
                        );
                    }
                }
            }
            if out.is_empty() {
                out.push(LineTranslation::Ignored);
            }
            out
        }
        Some("user") => {
            let mut out = Vec::new();
            let tur = rec.get("toolUseResult");
            if let Some(items) = rec.pointer("/message/content").and_then(Value::as_array) {
                for item in items {
                    if item.get("type").and_then(Value::as_str) != Some("tool_result") {
                        continue;
                    }
                    let tuid = item
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let tool = pending.remove(&tuid).unwrap_or(PendingToolUse {
                        tool_use_id: tuid.clone(),
                        name: "unknown".into(),
                        input_chars: 0,
                        command: None,
                    });
                    out.push(translate_tool_result(
                        line_no,
                        &request_id,
                        &tool,
                        item,
                        tur,
                        usage.last_all_zero,
                    ));
                }
            }
            if out.is_empty() {
                out.push(LineTranslation::Ignored);
            }
            out
        }
        _ => vec![LineTranslation::Ignored],
    }
}

fn translate_tool_result(
    line_no: usize,
    request_id: &str,
    tool: &PendingToolUse,
    result_item: &Value,
    tool_use_result: Option<&Value>,
    token_unknown: bool,
) -> LineTranslation {
    let text = result_text(result_item.get("content").unwrap_or(&Value::Null));
    let lower = text.to_lowercase();
    let is_error = result_item.get("is_error").and_then(Value::as_bool) == Some(true);
    let exit_code = tool_use_result
        .and_then(|t| t.get("exitCode"))
        .and_then(Value::as_i64);
    let interrupted = tool_use_result
        .and_then(|t| t.get("interrupted"))
        .and_then(Value::as_bool)
        == Some(true);
    let success_false = tool_use_result
        .and_then(|t| t.get("success"))
        .and_then(Value::as_bool)
        == Some(false);

    let result_sha = sha256_hex(&text);
    let estimated_local = estimate_tokens(&text) as u64;
    let token_source = if token_unknown { "unknown" } else { "usage" };
    let (clean_excerpt, _) = sanitize(&truncate_chars_local(&text, 200));

    let base_data = serde_json::json!({
        "source": "qoder",
        "line": line_no,
        "tool": tool.name,
        "tool_use_id": tool.tool_use_id,
        "input_chars": tool.input_chars,
        "result_chars": text.chars().count(),
        "result_sha256": result_sha,
        // usage 盲区两字段严格分开：token_source=unknown 时 estimated 仅为本地参考值
        "token_source": token_source,
        "estimated_tokens_local": estimated_local,
    });

    let failed = is_error || interrupted || success_false || exit_code.is_some_and(|c| c != 0);
    if !failed {
        let mut env = ResponseEnvelope::new(
            request_id,
            EnvelopeStatus::Ok,
            &format!(
                "qoder 工具 {} 执行成功（{} 字符输出）",
                tool.name,
                text.chars().count()
            ),
        );
        let mut data = base_data;
        data["exit_code"] = exit_code.map(Value::from).unwrap_or(Value::Null);
        env.data = data;
        env.meta = EnvelopeMeta {
            duration_ms: 0, // Qoder JSONL 无逐工具耗时字段——不脑补
            cost_tokens: 0, // usage token 恒 0：绝不伪造成真实 0 消耗，见 data.token_source
            side_effects: true,
            error_code: None,
            retryable: false,
        };
        let step_act = StepActData {
            step_id: format!("qoder-{}", tool.tool_use_id),
            capability: tool.name.clone(),
            channel: "qoder".into(),
            action: tool.name.clone(),
            params_redacted: Some(serde_json::json!({ "input_chars": tool.input_chars })),
            state_hash_before: None,
            state_hash_after: Some(result_sha),
            status: StepStatus::Ok,
            verify: None,
            duration_ms: 0,
            tokens_est: None,
            retry: 0,
        };
        return LineTranslation::Tool {
            envelope: env,
            step_act: Some(Box::new(step_act)),
            error_trace: None,
            friction: None,
        };
    }

    let (code, friction_type, retryable) = classify_failure(&lower, exit_code, interrupted);
    // v2.22：探测语义命令的 exit 1 → 不产 friction，但闭环与 error 事件照记（不静默丢弃）
    let benign = code == "QODER_NONZERO_EXIT"
        && benign_probe_exit(&tool.name, tool.command.as_deref(), exit_code);
    let status = if code == "QODER_INTERRUPTED" {
        EnvelopeStatus::Blocked
    } else {
        EnvelopeStatus::Error
    };
    let mut env = ResponseEnvelope::new(
        request_id,
        status,
        &format!("qoder 工具 {} 失败 [{code}]", tool.name),
    );
    let mut data = base_data;
    data["exit_code"] = exit_code.map(Value::from).unwrap_or(Value::Null);
    data["interrupted"] = Value::Bool(interrupted);
    data["error_excerpt"] = Value::String(clean_excerpt);
    if benign {
        data["benign_nonzero"] = Value::Bool(true);
    }
    env.data = data;
    env.meta = EnvelopeMeta {
        duration_ms: 0,
        cost_tokens: 0,
        side_effects: false, // 失败/中断：副作用未确认，不虚报
        error_code: Some(code.into()),
        retryable,
    };
    let benign_note = if benign {
        "，命中假摩擦白名单（单段探测命令 exit 1，按 v2.22 不产 friction）"
    } else {
        ""
    };
    let message = format!(
        "qoder 工具 {} 失败 [{code}] exit={exit_code:?} interrupted={interrupted}（line {line_no}，摘要已脱敏截断）{benign_note}",
        tool.name
    );
    LineTranslation::Tool {
        envelope: env,
        step_act: None,
        error_trace: Some(("qoder.tool_error".to_string(), message)),
        friction: if benign { None } else { Some(friction_type) },
    }
}

fn truncate_chars_local(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        let cut: String = text.chars().take(max_chars).collect();
        format!("{cut}…")
    }
}

/// 幂等指纹持久化版本。
fn state_version() -> u32 {
    1
}

/// 单文件摄入游标（`<root>/qoder_ingest_state.json`，docs/03 v2.19；v2.20 增补
/// usage 累计三字段——report 的多会话 credits 参考列由此读取，serde default 向后兼容）。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FileCursor {
    /// 仅文件名（不含目录，避免绝对路径泄漏）。
    pub file_name: String,
    pub last_line_no: usize,
    pub last_line_sha256: String,
    pub first_line_sha256: String,
    pub lines_ingested: u64,
    /// 累计 usage 记录数（0 = 该文件从未见过 usage → report 侧 credits 保持 None）。
    #[serde(default)]
    pub usage_records: u64,
    /// 累计 credits（仅审计参考，绝不并入 token 口径）。
    #[serde(default)]
    pub credits_total: f64,
    /// 累计 token 维度全 0 的 usage 条数（盲区计数）。
    #[serde(default)]
    pub token_unknown: u64,
}

/// 已处理文件的游标集合；键 = `source_file_id`。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct QoderIngestState {
    #[serde(default = "state_version")]
    pub version: u32,
    #[serde(default)]
    pub files: BTreeMap<String, FileCursor>,
}

impl Default for QoderIngestState {
    fn default() -> Self {
        Self {
            version: state_version(),
            files: BTreeMap::new(),
        }
    }
}

/// 源文件指纹：规范化路径 sha256 前 12 位（不把绝对路径写进 event_id/状态文件）。
pub fn source_file_id(path: &Path) -> String {
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    sha256_hex(&canon.to_string_lossy())[..12].to_string()
}

fn load_state(path: &Path) -> QoderIngestState {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_state(path: &Path, state: &QoderIngestState) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(StoreError::Io)?;
    }
    let raw = serde_json::to_vec_pretty(state).map_err(|e| StoreError::Invalid {
        what: "QoderIngestState".into(),
        details: e.to_string(),
    })?;
    std::fs::write(path, raw).map_err(StoreError::Io)
}

/// 确定性 event_id 幂等追加：命中已存在 id（TraceStore Duplicate → Conflict）= 已入库，
/// 返回 false 而不重复写；其余存储错误如实上抛。
fn append_idempotent(sink: &mut TraceSink, id: &str, kind: EventKind) -> Result<bool> {
    match sink.append_with_id(id, kind) {
        Ok(()) => Ok(true),
        Err(StoreError::Conflict(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

/// 摄入器：单遍扫描 + 留痕（`<root>/trace.jsonl`，source=`qoder-audit`）+ 护栏落盘
/// + **原生幂等增量**（游标快路径 + 确定性 event_id 双层去重，v2.19）。
pub struct QoderIngestor {
    sink: TraceSink,
    root: std::path::PathBuf,
}

impl QoderIngestor {
    pub fn open(root: &Path) -> Result<Self> {
        Ok(Self {
            sink: TraceSink::open(root.join("trace.jsonl"), "qoder-audit")?,
            root: root.to_path_buf(),
        })
    }

    pub fn trace_path(&self) -> &Path {
        self.sink.path()
    }

    /// 摄入整个会话文件（真增量）：
    /// - 游标校验通过（首行 sha + 边界行 sha + 未变短）→ 只处理新增行，
    ///   `skipped_duplicates` = 跳过的已入库行数；
    /// - 文件被截断/重写 → `rewound=true` 显式回退：全量重扫，靠确定性 event_id
    ///   逐事件去重（重复行计入 `skipped_duplicates`），**不静默丢数据**；
    /// - `dry_run=true` 只翻译统计，零写入（含状态文件）。
    pub fn ingest_file(&mut self, path: &Path, dry_run: bool) -> Result<QoderIngestStats> {
        let raw = std::fs::read_to_string(path).map_err(StoreError::Io)?;
        let lines: Vec<&str> = raw.lines().collect();
        let file_id = source_file_id(path);
        let first_sha = lines.first().map(|l| sha256_hex(l)).unwrap_or_default();
        let last_sha = lines.last().map(|l| sha256_hex(l)).unwrap_or_default();

        let mut stats = QoderIngestStats {
            lines_total: lines.len(),
            ..Default::default()
        };
        let mut pending: BTreeMap<String, PendingToolUse> = BTreeMap::new();
        let mut usage = UsageState::default();
        let limits = EnvelopeLimits::default();
        let artifact_dir = self.root.join("artifacts");
        let state_path = self.root.join("qoder_ingest_state.json");

        // 游标快路径
        let mut state = load_state(&state_path);
        let mut start_idx = 0usize;
        let mut prev_ingested = 0u64;
        let mut prev_usage_records = 0u64;
        let mut prev_credits = 0.0f64;
        let mut prev_token_unknown = 0u64;
        if let Some(c) = state.files.get(&file_id) {
            prev_ingested = c.lines_ingested;
            prev_usage_records = c.usage_records;
            prev_credits = c.credits_total;
            prev_token_unknown = c.token_unknown;
            let prefix_ok = c.first_line_sha256 == first_sha;
            let boundary_ok = c.last_line_no == 0
                || (lines.len() >= c.last_line_no
                    && sha256_hex(lines[c.last_line_no - 1]) == c.last_line_sha256);
            if prefix_ok && boundary_ok && lines.len() >= c.last_line_no {
                start_idx = c.last_line_no;
                stats.skipped_duplicates = c.last_line_no;
            } else {
                stats.rewound = true;
            }
        }

        for (idx, line) in lines.iter().enumerate() {
            if idx < start_idx {
                continue; // 已入库前缀，零重复处理
            }
            let line_no = idx + 1;
            let line_sha = sha256_hex(line);
            let lsha8 = &line_sha[..8];
            // event_id 确定性派生自幂等指纹 (file_id, line_no, line_sha256)
            let id_base = format!("ev-qdr-{file_id}-l{line_no}-{lsha8}");
            for tr in translate_line(line_no, &file_id, lsha8, line, &mut pending, &mut usage) {
                match tr {
                    LineTranslation::Ignored => stats.ignored += 1,
                    LineTranslation::Malformed {
                        mut envelope,
                        error_trace,
                    } => {
                        stats.malformed += 1;
                        if !dry_run {
                            let is_new = append_idempotent(
                                &mut self.sink,
                                &format!("{id_base}-0-error"),
                                EventKind::Error(dendro_proto::ErrorData {
                                    class: error_trace.0,
                                    message: sanitize(&error_trace.1).0,
                                    blame: Blame::Env,
                                    failure_class: FailureClass::CommandEnvError,
                                    loss_est_ms: 0,
                                    loss_est_tokens: 0,
                                }),
                            )?;
                            if is_new {
                                // 畸形行超长原文落盘（wrap 时未提供目录，这里补落）
                                if guardrail_response(&mut envelope, &limits, &artifact_dir)? {
                                    stats.artifacts_spilled += 1;
                                }
                            } else {
                                stats.skipped_duplicates += 1;
                            }
                        }
                    }
                    LineTranslation::Tool {
                        mut envelope,
                        step_act,
                        error_trace,
                        friction,
                    } => {
                        match envelope.status {
                            EnvelopeStatus::Ok => stats.tool_ok += 1,
                            EnvelopeStatus::Blocked => stats.tool_blocked += 1,
                            _ => stats.tool_error += 1,
                        }
                        if envelope.data.get("benign_nonzero") == Some(&Value::Bool(true)) {
                            stats.benign_nonzero += 1;
                        }
                        if !dry_run {
                            let mut any_new = false;
                            let mut seq = 0u32;
                            if let Some(act) = step_act {
                                any_new |= append_idempotent(
                                    &mut self.sink,
                                    &format!("{id_base}-{seq}-step.act"),
                                    EventKind::StepAct(*act),
                                )?;
                                seq += 1;
                            }
                            if let Some((class, message)) = error_trace {
                                any_new |= append_idempotent(
                                    &mut self.sink,
                                    &format!("{id_base}-{seq}-error"),
                                    EventKind::Error(dendro_proto::ErrorData {
                                        class,
                                        message: sanitize(&message).0,
                                        blame: Blame::Env,
                                        failure_class: FailureClass::CommandEnvError,
                                        loss_est_ms: 0,
                                        loss_est_tokens: 0,
                                    }),
                                )?;
                                seq += 1;
                            }
                            if let Some(ft) = friction {
                                let wanted = envelope.data["tool"]
                                    .as_str()
                                    .unwrap_or("unknown")
                                    .to_string();
                                let code = envelope
                                    .meta
                                    .error_code
                                    .clone()
                                    .unwrap_or_else(|| "unknown".into());
                                let is_new = append_idempotent(
                                    &mut self.sink,
                                    &format!("{id_base}-{seq}-friction.detected"),
                                    EventKind::FrictionDetected(FrictionDetectedData {
                                        friction_type: ft,
                                        wanted,
                                        workaround_cost: None,
                                        frequency: None,
                                        feasible_path: Some(format!(
                                            "Qoder 会话审计回流（{code}）：为高频失败工具沉淀确定性替代能力"
                                        )),
                                        tier_feasible: None,
                                        step_id: Some(envelope.request_id.clone()),
                                    }),
                                )?;
                                if is_new {
                                    *stats
                                        .friction_by_type
                                        .entry(friction_label(ft).to_string())
                                        .or_insert(0) += 1;
                                }
                                any_new |= is_new;
                            }
                            if any_new {
                                if guardrail_response(&mut envelope, &limits, &artifact_dir)? {
                                    stats.artifacts_spilled += 1;
                                }
                            } else {
                                // 整行事件全部命中去重（重扫场景）：不重复落盘、不重复计摩擦
                                stats.skipped_duplicates += 1;
                            }
                        } else if let Some(ft) = friction {
                            *stats
                                .friction_by_type
                                .entry(friction_label(ft).to_string())
                                .or_insert(0) += 1;
                        }
                    }
                }
            }
        }
        stats.pending_unmatched = pending.len();
        let new_usage_records = usage.records as u64;
        let new_credits = usage.credits_total;
        let new_token_unknown = usage.token_source_unknown as u64;
        stats.usage = usage;

        if !dry_run {
            state.files.insert(
                file_id,
                FileCursor {
                    file_name: path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    last_line_no: lines.len(),
                    last_line_sha256: last_sha,
                    first_line_sha256: first_sha,
                    lines_ingested: prev_ingested + (lines.len() - start_idx) as u64,
                    // usage 累计（v2.20）：游标跳过的旧行不重扫，历史累计只增不减
                    usage_records: prev_usage_records + new_usage_records,
                    credits_total: prev_credits + new_credits,
                    token_unknown: prev_token_unknown + new_token_unknown,
                },
            );
            save_state(&state_path, &state)?;
        }
        Ok(stats)
    }
}
