//! 公共类型：枚举、代价、风险、指纹、校验基础设施。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Actor {
    Agent,
    Daemon,
    Human,
    Scheduler,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum RiskLevel {
    #[serde(rename = "R0")]
    R0,
    #[serde(rename = "R1")]
    R1,
    #[serde(rename = "R2")]
    R2,
    #[serde(rename = "R3")]
    R3,
}

impl RiskLevel {
    pub fn is_high(self) -> bool {
        self >= RiskLevel::R2
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Risk {
    pub level: RiskLevel,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Trust {
    Trusted,
    Untrusted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskSource {
    User,
    Cron,
    Proposal,
    /// 自生通道（docs/03 C.6）：后果评估闸门
    #[serde(rename = "self_generated")]
    SelfGenerated,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Confidence {
    #[default]
    Low,
    Medium,
    High,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cost {
    #[serde(default)]
    pub time_ms: u64,
    #[serde(default)]
    pub tokens: u64,
    #[serde(default)]
    pub steps: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budget {
    #[serde(default)]
    pub time_ms: u64,
    #[serde(default)]
    pub tokens: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EnvFingerprint {
    #[serde(default)]
    pub os: String,
    #[serde(default)]
    pub app_version: String,
    #[serde(default)]
    pub scale: Option<f64>,
    #[serde(default)]
    pub theme: String,
    #[serde(default)]
    pub lang: String,
}

/// 单条契约校验违例；空集合表示通过。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub field: String,
    pub message: String,
}

impl Violation {
    pub fn new(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for Violation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.field, self.message)
    }
}

/// 便捷别名（契约文档中的 Violation）。
pub type ConstraintViolation = Violation;

/// kebab-case：非空，小写字母 / 数字 / 连字符，首尾不为连字符，无连续连字符。
pub fn kebab_ok(s: &str) -> bool {
    if s.is_empty() || s.starts_with('-') || s.ends_with('-') || s.contains("--") {
        return false;
    }
    s.chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// 凭据 / 隐私标记扫描（docs/03 A.2、docs/04 §5）。返回命中的标记列表。
pub fn find_forbidden_markers(text: &str) -> Vec<&'static str> {
    const MARKERS: &[&str] = &[
        "password",
        "passwd",
        "secret",
        "api_key",
        "api-key",
        "apikey",
        "authorization:",
        "bearer ",
        "private key",
        "-----begin",
        "token=",
        "cookie:",
    ];
    let lower = text.to_ascii_lowercase();
    MARKERS
        .iter()
        .filter(|m| lower.contains(**m))
        .copied()
        .collect()
}

/// 对象稳定标识：非空，小写字母 / 数字 / `-` / `.` / `_`，首尾不为分隔符。
///
/// 口径与 docs/03 E.1（05 M5）一致：点分 / 连字符标识（如 `host.portal.screenshot`）。
/// 能力 id 另用更严的 kebab-case（`kebab_ok`，docs/03 A.1）。
pub fn object_id_ok(s: &str) -> bool {
    if s.is_empty() || s.starts_with(['-', '.', '_']) || s.ends_with(['-', '.', '_']) {
        return false;
    }
    s.chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '.' | '_'))
}

/// sha256 十六进制摘要（64 位小写 / 大写十六进制）。
pub fn sha256_hex_ok(s: &str) -> bool {
    s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())
}

pub(crate) fn scan_text(text: &str, field: &str, out: &mut Vec<Violation>) {
    let hits = find_forbidden_markers(text);
    if !hits.is_empty() {
        out.push(Violation::new(
            field,
            format!("含凭据类标记 {hits:?}（宪法 A3/A4/A9）"),
        ));
    }
}
