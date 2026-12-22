//! 统一工具/子 Agent 输入输出契约（v1.0，docs/03 H.9）：
//! `RequestEnvelope` / `ResponseEnvelope` + 适配器护栏（摘要硬截断 / 兜底落盘 / 无信封拦截）。
//!
//! 严格语义：`error` = 系统/IO 故障；`mismatch` = 执行成功但校验/契约不符。
//! 所有开关与权限默认 fail-closed（`allow_side_effects: false`）。

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::artifact::{build_toc, TocEntry};
use crate::probe::sha256_hex;

/// 摘要硬截断默认上限（字符数，非字节）。
pub const DEFAULT_MAX_SUMMARY_CHARS: usize = 200;
/// 超过该字符数且无 artifacts → 强制落盘。
pub const DEFAULT_INLINE_THRESHOLD_CHARS: usize = 500;

fn default_max_summary_chars() -> usize {
    DEFAULT_MAX_SUMMARY_CHARS
}

fn default_inline_threshold_chars() -> usize {
    DEFAULT_INLINE_THRESHOLD_CHARS
}

/// 五态返回状态。`error`（系统/IO 故障）与 `mismatch`（契约/校验不符）严格区分。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvelopeStatus {
    Ok,
    Error,
    Mismatch,
    Blocked,
    Truncated,
}

impl EnvelopeStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            EnvelopeStatus::Ok => "ok",
            EnvelopeStatus::Error => "error",
            EnvelopeStatus::Mismatch => "mismatch",
            EnvelopeStatus::Blocked => "blocked",
            EnvelopeStatus::Truncated => "truncated",
        }
    }
}

/// 任务描述：intent 供路由/审计，params 由目标自行归一（H.6 路由器对工具无感）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskSpec {
    pub intent: String,
    #[serde(default)]
    pub params: Value,
}

impl Default for TaskSpec {
    fn default() -> Self {
        Self {
            intent: String::new(),
            params: Value::Null,
        }
    }
}

/// 预算与开关（默认 fail-closed）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvelopeLimits {
    pub max_duration_ms: u64,
    pub max_tokens: u64,
    #[serde(default = "default_max_summary_chars")]
    pub max_summary_chars: usize,
    #[serde(default = "default_inline_threshold_chars")]
    pub inline_threshold_chars: usize,
    /// 副作用开关：缺省 false——未显式放行的调用方拿不到任何写权限。
    #[serde(default)]
    pub allow_side_effects: bool,
}

impl Default for EnvelopeLimits {
    fn default() -> Self {
        Self {
            max_duration_ms: 30_000,
            max_tokens: 4096,
            max_summary_chars: DEFAULT_MAX_SUMMARY_CHARS,
            inline_threshold_chars: DEFAULT_INLINE_THRESHOLD_CHARS,
            allow_side_effects: false,
        }
    }
}

/// 调用链追踪：父请求 id 与协作式中止令牌（K1 语义的信封侧投影，仅透传不解释）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EnvelopeTrace {
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub abort_token: Option<String>,
}

/// 统一请求信封。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestEnvelope {
    pub request_id: String,
    pub target: String,
    pub caller: String,
    #[serde(default)]
    pub task: TaskSpec,
    #[serde(default)]
    pub limits: EnvelopeLimits,
    #[serde(default)]
    pub trace: EnvelopeTrace,
}

/// 落盘产物引用（只存路径 + 元数据 + sha256，正文不进上下文——宪法 A3/A4 同纪律）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRef {
    pub id: String,
    pub artifact_type: String,
    pub mime: String,
    pub path: String,
    pub char_count: usize,
    pub line_count: usize,
    pub sha256: String,
}

/// 返回计量。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EnvelopeMeta {
    pub duration_ms: u64,
    pub cost_tokens: u64,
    pub side_effects: bool,
    #[serde(default)]
    pub error_code: Option<String>,
    pub retryable: bool,
}

/// 统一返回信封。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResponseEnvelope {
    pub request_id: String,
    pub status: EnvelopeStatus,
    pub summary: String,
    #[serde(default)]
    pub data: Value,
    #[serde(default)]
    pub artifacts: Vec<ArtifactRef>,
    #[serde(default)]
    pub meta: EnvelopeMeta,
}

impl ResponseEnvelope {
    /// 便捷构造：ok/error/mismatch 等的最小信封。
    pub fn new(request_id: &str, status: EnvelopeStatus, summary: &str) -> Self {
        Self {
            request_id: request_id.to_string(),
            status,
            summary: summary.to_string(),
            data: Value::Null,
            artifacts: vec![],
            meta: EnvelopeMeta::default(),
        }
    }
}

/// 摘要硬截断：按**字符**边界截到 `max_chars` 以内（截断时末位补 `…`），
/// 绝不在 UTF-8 多字节序列中间按字节切分。
pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    if max_chars == 0 {
        return String::new();
    }
    let cut: String = text.chars().take(max_chars - 1).collect();
    format!("{cut}…")
}

/// 从 `data` 提取「返回内容」原文：字符串直接取；其余 JSON 取紧凑序列化。
fn data_raw_text(data: &Value) -> String {
    match data {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// 文件名安全化：只保留字母数字与 `-. _`，其余替换为 `-`（防路径注入）。
fn safe_stem(request_id: &str) -> String {
    let cleaned: String = request_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_') {
                c
            } else {
                '-'
            }
        })
        .collect();
    if cleaned.trim_matches('.').is_empty() {
        "request".to_string()
    } else {
        cleaned
    }
}

/// 落盘一段原文并生成 `ArtifactRef` + toc（Markdown 或含 `#` 标题时）。
/// 文件名确定性：`{request_id}-{sha256 前 8 位}.{md|txt}`。
pub fn spill_to_artifact(
    artifact_dir: &Path,
    request_id: &str,
    content: &str,
) -> Result<(ArtifactRef, Vec<TocEntry>), dendro_store::StoreError> {
    std::fs::create_dir_all(artifact_dir).map_err(dendro_store::StoreError::Io)?;
    let sha = sha256_hex(content);
    let toc = build_toc(content);
    let is_md = !toc.is_empty();
    let name = format!(
        "{}-{}.{}",
        safe_stem(request_id),
        &sha[..8],
        if is_md { "md" } else { "txt" }
    );
    let path = artifact_dir.join(name);
    std::fs::write(&path, content).map_err(dendro_store::StoreError::Io)?;
    let artifact = ArtifactRef {
        id: format!("art-{}", &sha[..8]),
        artifact_type: "text".into(),
        mime: if is_md {
            "text/markdown".into()
        } else {
            "text/plain".into()
        },
        path: path.to_string_lossy().into_owned(),
        char_count: content.chars().count(),
        line_count: content.lines().count(),
        sha256: sha,
    };
    Ok((artifact, toc))
}

/// 适配器护栏（Normalize / Guardrail）：出站信封统一过此函数——
/// ① 摘要按 `max_summary_chars` 硬截断；② 内容超 `inline_threshold_chars` 且无 artifacts →
/// 强制落盘，`data` 改写为 `{ inline: false, toc, chars, sha256 }` 并挂载 `ArtifactRef`。
/// 返回是否发生了落盘。
pub fn guardrail_response(
    env: &mut ResponseEnvelope,
    limits: &EnvelopeLimits,
    artifact_dir: &Path,
) -> Result<bool, dendro_store::StoreError> {
    env.summary = truncate_chars(&env.summary, limits.max_summary_chars);

    let raw = data_raw_text(&env.data);
    let chars = raw.chars().count();
    if chars <= limits.inline_threshold_chars || !env.artifacts.is_empty() {
        return Ok(false);
    }
    let (artifact, toc) = spill_to_artifact(artifact_dir, &env.request_id, &raw)?;
    let sha = artifact.sha256.clone();
    env.data = json!({
        "inline": false,
        "toc": toc,
        "chars": chars,
        "sha256": sha,
    });
    env.artifacts.push(artifact);
    Ok(true)
}

/// 无信封拦截：外部返回的裸文本（无法解析为 `ResponseEnvelope`）统一包装为
/// `status=mismatch` + `error_code=INVALID_ENVELOPE`；超长原文落盘（提供目录时），
/// 上下文里只留截断摘要与 toc，绝不整段回填。
pub fn wrap_invalid_envelope(
    request_id: &str,
    raw_text: &str,
    artifact_dir: Option<&Path>,
) -> ResponseEnvelope {
    let mut env = ResponseEnvelope::new(
        request_id,
        EnvelopeStatus::Mismatch,
        &truncate_chars(raw_text, DEFAULT_MAX_SUMMARY_CHARS),
    );
    env.meta.error_code = Some("INVALID_ENVELOPE".into());
    env.meta.retryable = false;

    let chars = raw_text.chars().count();
    if chars > DEFAULT_INLINE_THRESHOLD_CHARS {
        match artifact_dir.and_then(|dir| spill_to_artifact(dir, request_id, raw_text).ok()) {
            Some((artifact, toc)) => {
                let sha = artifact.sha256.clone();
                env.data = json!({
                    "inline": false,
                    "toc": toc,
                    "chars": chars,
                    "sha256": sha,
                });
                env.artifacts.push(artifact);
            }
            None => {
                // 无目录或写失败：仍不整段回填，只留阈值内截断
                env.data = json!({
                    "inline": false,
                    "spilled": false,
                    "chars": chars,
                    "raw_truncated": truncate_chars(raw_text, DEFAULT_INLINE_THRESHOLD_CHARS),
                });
            }
        }
    } else {
        env.data = json!({ "inline": true, "chars": chars, "raw": raw_text });
    }
    env
}
