//! 变更提案契约（docs/03 C.1 / C.2 / C.3）。

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::common::{Confidence, Risk, RiskLevel, Violation};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Authority {
    System,
    Agent,
    Human,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operator {
    Parameterize,
    Generalize,
    Specialize,
    Repair,
    Compose,
    Distill,
    Synthesize,
    Reroute,
    Prune,
    Merge,
    PolicyUpdate,
    Meta,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Capability,
    Channel,
    Fact,
    SelfModel,
    ComputeProfile,
    Policy,
    Metric,
    Route,
    Operator,
    /// 门禁阈值、适应度权重、检索与容量参数等元参数（docs/02 §3 M 层）。
    MetaParam,
}

/// 生效权档位（docs/02 §2–§3、docs/03 C.1）：A 约束条款 / M 元层 / U 用户态。
///
/// `K` 不合法——系统不得对 K 层提案，生成即违宪（docs/02 §1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum EffectTier {
    A,
    M,
    U,
}

impl EffectTier {
    pub fn as_str(self) -> &'static str {
        match self {
            EffectTier::A => "A",
            EffectTier::M => "M",
            EffectTier::U => "U",
        }
    }

    /// 生效是否必须人类参与（C.2）：A 仅人类批准；M 逐提案一次确认；U 门禁全过自动。
    pub fn requires_human(self) -> bool {
        matches!(self, EffectTier::A | EffectTier::M)
    }

    /// 目标对象类型是否落在该档位（docs/02 §3）。
    pub fn allows_target(self, kind: TargetKind) -> bool {
        match self {
            EffectTier::U => matches!(
                kind,
                TargetKind::Capability
                    | TargetKind::Channel
                    | TargetKind::Fact
                    | TargetKind::SelfModel
                    | TargetKind::ComputeProfile
                    | TargetKind::Policy
                    | TargetKind::Metric
                    | TargetKind::Route
            ),
            EffectTier::M => matches!(
                kind,
                TargetKind::Operator | TargetKind::MetaParam | TargetKind::Route
            ),
            // C.1 的 target 列表没有登记 A 层条款类型，A 层提案的对象合法性留给门禁判定。
            EffectTier::A => true,
        }
    }
}

impl std::fmt::Display for EffectTier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for EffectTier {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        match raw.trim().to_ascii_uppercase().as_str() {
            "A" => Ok(EffectTier::A),
            "M" => Ok(EffectTier::M),
            "U" => Ok(EffectTier::U),
            // v1 存量映射：layer=object → U，layer=meta → M
            "OBJECT" => Ok(EffectTier::U),
            "META" => Ok(EffectTier::M),
            "K" => Err(serde::de::Error::custom(
                "tier=K 不合法：系统不得对 K 层提案（生成即违宪，docs/02 §1）",
            )),
            other => Err(serde::de::Error::custom(format!(
                "未知 tier {other}（只接受 A / M / U）"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub kind: TargetKind,
    /// 目标 id；能力可为 "id@version" 里的 id 部分
    pub id: String,
    #[serde(default)]
    pub version: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LossEst {
    #[serde(default)]
    pub time_ms: u64,
    #[serde(default)]
    pub tokens: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
    #[serde(default)]
    pub traces: Vec<String>,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub loss_est: Option<LossEst>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExpectedGain {
    #[serde(default)]
    pub time_ms: Option<i64>,
    #[serde(default)]
    pub tokens: Option<i64>,
    #[serde(default)]
    pub success_rate: Option<f64>,
    pub confidence: Confidence,
    /// 不可量化时必须给出理由
    #[serde(default)]
    pub reason: Option<String>,
}

impl ExpectedGain {
    pub fn is_quantified(&self) -> bool {
        self.time_ms.is_some() || self.tokens.is_some() || self.success_rate.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Canary {
    Fraction(f64),
    Ids(Vec<String>),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Split {
    #[serde(default)]
    pub select: Vec<String>,
    #[serde(default)]
    pub holdout: Vec<String>,
    #[serde(default)]
    pub canary: Option<Canary>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProposalValidation {
    pub split: Split,
    #[serde(default)]
    pub runs: u32,
    /// pass^k 的 k（docs/04 §13，默认 3；调整 k 属 M 层参数）。
    #[serde(default = "default_pass_k")]
    pub k: u32,
    /// 整环重跑次数；「改进了改进过程」的主张须 ≥2（docs/04 §13）。
    #[serde(default)]
    pub reruns: u32,
    #[serde(default)]
    pub pass: String,
}

fn default_pass_k() -> u32 {
    crate::PolicyConfig::default().pass_k as u32
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rollback {
    #[serde(default)]
    pub to: String,
    #[serde(default)]
    pub trigger: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalReq {
    Auto,
    Human,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    pub required: Option<ApprovalReq>,
    #[serde(default)]
    pub decision: Option<String>,
    #[serde(default)]
    pub by: Option<String>,
    #[serde(default)]
    pub at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalBudget {
    #[serde(default)]
    pub time_ms: u64,
    #[serde(default)]
    pub tokens: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalStatus {
    Draft,
    Validated,
    Approved,
    Applied,
    Promoted,
    RolledBack,
    Rejected,
}

impl ProposalStatus {
    pub fn is_open(self) -> bool {
        matches!(
            self,
            ProposalStatus::Draft | ProposalStatus::Validated | ProposalStatus::Approved
        )
    }

    /// C.3 生命周期：draft → validated → approved → applied → promoted / rolled_back；任意点可 rejected。
    pub fn can_transition(self, next: ProposalStatus) -> bool {
        use ProposalStatus::*;
        match (self, next) {
            (_, Rejected) if self != Promoted && self != RolledBack => true,
            (Draft, Validated) => true,
            (Validated, Approved) => true,
            (Approved, Applied) => true,
            (Applied, Promoted) => true,
            (Applied, RolledBack) => true,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Proposal {
    pub proposal_id: String,
    pub created_at: DateTime<Utc>,
    pub author: Authority,
    pub operator: Operator,
    pub target: Target,
    /// 生效权档位（v2 取代 v1 的 `layer`；反序列化仍接受 `layer` 字段名与 object / meta 旧值）。
    #[serde(alias = "layer")]
    pub tier: EffectTier,
    pub evidence: Evidence,
    pub hypothesis: String,
    pub diff: serde_json::Value,
    pub expected_gain: ExpectedGain,
    pub validation: ProposalValidation,
    pub rollback: Rollback,
    pub risk: Risk,
    #[serde(default)]
    pub budget: ProposalBudget,
    pub approval: Approval,
}

impl Proposal {
    pub fn content_hash(&self) -> String {
        use sha2::{Digest, Sha256};
        let bytes = serde_json::to_vec(self).expect("proposal 序列化不应失败");
        format!("{:x}", Sha256::digest(bytes))
    }

    pub fn validate(&self) -> Vec<Violation> {
        let mut out = Vec::new();
        if self.proposal_id.trim().is_empty() {
            out.push(Violation::new("proposal_id", "不能为空"));
        }
        if self.evidence.traces.is_empty() {
            out.push(Violation::new("evidence.traces", "不可为空（C.2）"));
        }
        if self.hypothesis.trim().is_empty() {
            out.push(Violation::new("hypothesis", "必须可证伪且非空"));
        }
        if !self.diff.is_object() {
            out.push(Violation::new("diff", "必须是结构化补丁对象"));
        }
        if !self.expected_gain.is_quantified()
            && self
                .expected_gain
                .reason
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
        {
            out.push(Violation::new(
                "expected_gain",
                "必须量化，或标注不可量化 + 理由（C.2）",
            ));
        }
        if self.tier.requires_human() && self.approval.required != Some(ApprovalReq::Human) {
            out.push(Violation::new(
                "approval.required",
                format!(
                    "tier={} 必须人类批准：A 仅人类批准生效，M 逐提案一次确认（docs/03 C.2）",
                    self.tier
                ),
            ));
        }
        if self.tier == EffectTier::U
            && self.risk.level == RiskLevel::R3
            && self.approval.required != Some(ApprovalReq::Human)
        {
            out.push(Violation::new(
                "approval.required",
                "U 层例外：R3 动作必须人类批准（docs/03 C.2）",
            ));
        }
        if !self.tier.allows_target(self.target.kind) {
            out.push(Violation::new(
                "target.kind",
                format!("tier={} 不覆盖该对象类型（docs/02 §3）", self.tier),
            ));
        }
        if self.validation.k == 0 {
            out.push(Violation::new("validation.k", "pass^k 的 k 必须 ≥1"));
        }
        if self.tier == EffectTier::M && self.validation.reruns < 2 {
            out.push(Violation::new(
                "validation.reruns",
                "M 层（过程类）主张须整环重跑 ≥2（docs/04 §13）",
            ));
        }
        if self.rollback.to.trim().is_empty() || self.rollback.trigger.trim().is_empty() {
            out.push(Violation::new(
                "rollback",
                "每个提案必须有回滚点与触发条件（C.2）",
            ));
        }
        if self.validation.split.holdout.is_empty() {
            out.push(Violation::new(
                "validation.split.holdout",
                "holdout 集不可为空（C.2 / C.3）",
            ));
        }
        // 三分割不得互相泄漏
        let select = &self.validation.split.select;
        let holdout = &self.validation.split.holdout;
        for id in select.iter().filter(|id| holdout.contains(id)) {
            out.push(Violation::new(
                "validation.split",
                format!("select 与 holdout 泄漏同一任务 {id}"),
            ));
        }
        if let Some(Canary::Ids(ids)) = &self.validation.split.canary {
            for id in ids {
                if select.contains(id) || holdout.contains(id) {
                    out.push(Violation::new(
                        "validation.split.canary",
                        format!("canary 与 select/holdout 泄漏同一任务 {id}"),
                    ));
                }
            }
        }
        out
    }
}
