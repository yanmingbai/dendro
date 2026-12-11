//! 通道契约（docs/03 B.1 / B.2）。

use serde::{Deserialize, Serialize};

use crate::common::{kebab_ok, Cost, Risk, RiskLevel, Violation};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelKind {
    Sense,
    Act,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ActionType {
    Observe,
    Move,
    Click,
    Key,
    Type,
    Scroll,
    Invoke,
    SetText,
    Focus,
    Exec,
    Eval,
    Guide,
    Confirm,
    Credential,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Spec {
    #[serde(default)]
    pub schema: Option<String>,
    #[serde(default)]
    pub latency_ms: Option<u64>,
    #[serde(default)]
    pub confidence: Option<f32>,
    #[serde(default)]
    pub cost: Option<Cost>,
    /// 动作是否可验证；缺省视为可验证（未显式声明不可验证）。
    #[serde(default)]
    pub verifiable: Option<bool>,
}

impl Spec {
    pub fn is_unverifiable(&self) -> bool {
        self.verifiable == Some(false)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelLimits {
    #[serde(default)]
    pub resolution: Option<String>,
    #[serde(default)]
    pub focus_dependent: bool,
    #[serde(default = "default_concurrency")]
    pub concurrency: u32,
    #[serde(default)]
    pub rate: Option<String>,
    #[serde(default)]
    pub idempotent: Option<bool>,
}

fn default_concurrency() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChannelContract {
    pub id: String,
    pub version: String,
    pub kind: ChannelKind,
    pub name: String,
    pub description: String,
    pub capabilities: Vec<ActionType>,
    #[serde(default)]
    pub observe: Option<Spec>,
    #[serde(default)]
    pub act: Option<Spec>,
    pub verify: Spec,
    #[serde(default)]
    pub cost: Cost,
    pub risk: Risk,
    #[serde(default)]
    pub reliability: crate::capability::CapStats,
    #[serde(default)]
    pub limits: ChannelLimits,
    #[serde(default)]
    pub human_fallback: Option<Spec>,
}

impl ChannelContract {
    pub fn validate(&self) -> Vec<Violation> {
        let mut out = Vec::new();
        if !kebab_ok(&self.id) {
            out.push(Violation::new("id", "必须为 kebab-case 且非空"));
        }
        if self.version.trim().is_empty() {
            out.push(Violation::new("version", "不能为空"));
        }
        if self.capabilities.is_empty() {
            out.push(Violation::new("capabilities", "至少声明一种动作类型"));
        }
        if matches!(self.kind, ChannelKind::Sense | ChannelKind::Both) && self.observe.is_none() {
            out.push(Violation::new("observe", "sense/both 通道必须声明 observe"));
        }
        if matches!(self.kind, ChannelKind::Act | ChannelKind::Both) && self.act.is_none() {
            out.push(Violation::new("act", "act/both 通道必须声明 act"));
        }
        // B.2：unverifiable 不得用于 risk ≥ R2 的步骤；R2 及以上须显式声明可验证
        if self.risk.level >= RiskLevel::R2 && self.verify.verifiable != Some(true) {
            out.push(Violation::new(
                "verify.verifiable",
                "risk ≥ R2 的通道必须显式声明可验证（B.2）",
            ));
        }
        out
    }
}
