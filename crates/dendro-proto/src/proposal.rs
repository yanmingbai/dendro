//! 变更提案契约（docs/03 C.1 / C.2 / C.3）。

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::common::{Confidence, Risk, Violation};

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
#[serde(rename_all = "lowercase")]
pub enum TargetKind {
    Capability,
    Channel,
    Policy,
    Metric,
    Operator,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub kind: TargetKind,
    /// 目标 id；能力可为 "id@version" 里的 id 部分
    pub id: String,
    #[serde(default)]
    pub version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Layer {
    Object,
    Meta,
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
    #[serde(default)]
    pub pass: String,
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
    pub layer: Layer,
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
        if self.layer == Layer::Meta && self.approval.required != Some(ApprovalReq::Human) {
            out.push(Violation::new(
                "approval.required",
                "layer=meta 必须人工批准（C.2）",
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
