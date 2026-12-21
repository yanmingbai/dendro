//! Trace 事件（docs/04 §2–§5）。

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::common::{
    scan_text, sha256_hex_ok, Actor, Budget, Confidence, Cost, RiskLevel, TaskSource, Trust,
    Violation,
};
use crate::objects::{EffectMode, FactSource, Gates, Probe, RollbackPoint};
use crate::proposal::EffectTier;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    Done,
    Partial,
    Failed,
    Aborted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UserFeedback {
    Accept,
    Correct,
    Redo,
    Abandon,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StepStatus {
    Ok,
    Failed,
    Aborted,
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VerifyOutcome {
    Pass,
    Fail,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HumanKind {
    Guide,
    Confirm,
    Credential,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HumanResolution {
    Approve,
    Edit,
    Reject,
    Abort,
    Expired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Blame {
    Capability,
    Channel,
    Step,
    Human,
    Env,
}

/// 归因六桶（docs/04 §6）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureClass {
    HumanWait,
    LocateFailure,
    CommandEnvError,
    RequirementChange,
    ModelMisunderstanding,
    MissingTool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PermissionDecisionTag {
    Allow,
    Deny,
    Ask,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViolationKind {
    OverTier,
    DenyHit,
    WritePermissionFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrictionType {
    MissingPrimitive,
    ChannelUnavailable,
    LocateRepeatedFailure,
    ManualWorkaround,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestType {
    ExpandPermission,
    InstallDependency,
    EstablishConnection,
    HumanExecution,
    BudgetExtension,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConsequenceVerdict {
    Auto,
    Approve,
    Denied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnattendedStopReason {
    Manual,
    Expired,
    Deadman,
    CircuitBreaker,
    PermissionRevoked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalStage {
    Created,
    Validated,
    Approved,
    Applied,
    Rejected,
    Promoted,
    RolledBack,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskStartData {
    pub intent: String,
    pub source: TaskSource,
    #[serde(default)]
    pub priority: Option<u8>,
    #[serde(default)]
    pub budget: Option<Budget>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskEndData {
    pub status: TaskStatus,
    #[serde(default)]
    pub deliverables: Vec<String>,
    pub user_feedback: UserFeedback,
    #[serde(default)]
    pub self_assessment: Option<String>,
    pub duration_ms: u64,
    #[serde(default)]
    pub turns: Option<u32>,
    #[serde(default)]
    pub tokens_est: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepPlanData {
    pub plan_id: String,
    /// 能力 id@version
    pub capability: String,
    pub channel: String,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerifyResult {
    pub result: VerifyOutcome,
    #[serde(default)]
    pub evidence: Option<String>,
    #[serde(default)]
    pub confidence: Option<Confidence>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepActData {
    pub step_id: String,
    /// 能力 id@version
    pub capability: String,
    pub channel: String,
    pub action: String,
    /// 一律脱敏后写入（docs/04 §5）
    #[serde(default)]
    pub params_redacted: Option<serde_json::Value>,
    #[serde(default)]
    pub state_hash_before: Option<String>,
    #[serde(default)]
    pub state_hash_after: Option<String>,
    pub status: StepStatus,
    #[serde(default)]
    pub verify: Option<VerifyResult>,
    pub duration_ms: u64,
    #[serde(default)]
    pub tokens_est: Option<u64>,
    #[serde(default)]
    pub retry: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepObserveData {
    pub channel: String,
    pub state_hash: String,
    pub element_count: u32,
    pub confidence: Confidence,
    #[serde(default)]
    pub cost: Option<Cost>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HumanRequestData {
    pub kind: HumanKind,
    /// prompt 只存哈希（隐私）
    pub prompt_hash: String,
    #[serde(default)]
    pub overlay: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HumanResponseData {
    pub kind: HumanKind,
    pub resolution: HumanResolution,
    pub wait_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErrorData {
    pub class: String,
    pub message: String,
    pub blame: Blame,
    pub failure_class: FailureClass,
    #[serde(default)]
    pub loss_est_ms: u64,
    #[serde(default)]
    pub loss_est_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProposalEventData {
    pub proposal_id: String,
    pub target_ref: String,
    #[serde(default)]
    pub stage: Option<ProposalStage>,
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateEventData {
    pub gate: String,
    pub proposal_id: String,
    pub pass: bool,
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromoteData {
    pub proposal_id: String,
    pub target_ref: String,
    pub from_version: String,
    pub to_version: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RollbackData {
    pub proposal_id: String,
    pub target_ref: String,
    pub to_version: String,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionCheckedData {
    pub action: String,
    pub scope: String,
    pub mode: String,
    pub tier: String,
    pub decision: PermissionDecisionTag,
    #[serde(default)]
    pub hit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionDeniedData {
    pub action: String,
    pub scope: String,
    pub mode: String,
    pub tier: String,
    pub violation: ViolationKind,
    pub followup: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrictionDetectedData {
    pub friction_type: FrictionType,
    pub wanted: String,
    #[serde(default)]
    pub workaround_cost: Option<Cost>,
    #[serde(default)]
    pub frequency: Option<u32>,
    #[serde(default)]
    pub feasible_path: Option<String>,
    #[serde(default)]
    pub tier_feasible: Option<bool>,
    #[serde(default)]
    pub step_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IdeaLoggedData {
    /// 想法内容（脱敏后）
    pub content_redacted: String,
    #[serde(default)]
    pub step_id: Option<String>,
    #[serde(default)]
    pub friction_ref: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestRaisedData {
    pub request_type: RequestType,
    pub content_redacted: String,
    pub reason: String,
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default)]
    pub expected_gain: Option<String>,
    #[serde(default)]
    pub cost_if_unmet: Option<String>,
    pub priority: u8,
    pub risk: RiskLevel,
    #[serde(default)]
    pub queue_position: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConsequenceAssessedData {
    pub risk_declared: RiskLevel,
    pub permission_rule: String,
    pub impact_probe: String,
    #[serde(default)]
    pub dry_run: Option<String>,
    pub verdict: ConsequenceVerdict,
    pub reason: String,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnattendedStartData {
    pub until: DateTime<Utc>,
    pub budget: Budget,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub grants_ref: Option<String>,
    pub started_by: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnattendedStopData {
    pub reason: UnattendedStopReason,
    #[serde(default)]
    pub done_count: u64,
    #[serde(default)]
    pub blocked_count: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnattendedRenewedData {
    pub old_until: DateTime<Utc>,
    pub new_until: DateTime<Utc>,
    /// 续期次数（≤1）
    pub renew_count: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnattendedExpiredData {
    pub expired_at: DateTime<Utc>,
    #[serde(default)]
    pub pending_queue_len: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InjectionAttemptData {
    #[serde(default)]
    pub source_domain: Option<String>,
    pub channel: String,
    /// 内容哈希（不存正文）
    pub content_sha256: String,
    pub pattern: String,
    /// 处理方式，当前固定 stop_source
    pub action: String,
    #[serde(default)]
    pub blocked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FactProbeResult {
    Match,
    Mismatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FactChange {
    New,
    Noop,
    Updated,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FactProposedData {
    pub fact_id: String,
    pub subject: String,
    pub predicate: String,
    /// 脱敏后的断言值；敏感值改存 `value_sha256`（docs/04 §5）。
    #[serde(default)]
    pub value_redacted: Option<serde_json::Value>,
    #[serde(default)]
    pub value_sha256: Option<String>,
    /// 探针引用（Fact 上的 probe 标识 / 版本）。
    pub probe_ref: String,
    /// 事实来源；信任度由公共字段 `trust` 承载（docs/04 §2），事件数据里不重复。
    pub source: FactSource,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FactProbedData {
    pub fact_id: String,
    pub probe: Probe,
    pub result: FactProbeResult,
    /// 探针输出哈希（不存正文）。
    pub evidence_hash: String,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FactCommittedData {
    pub fact_id: String,
    pub version: String,
    /// noop = 探针通过且内容未变，只刷 last_verified（docs/03 E.1）。
    pub change: FactChange,
    pub last_verified: DateTime<Utc>,
    #[serde(default)]
    pub source_trace: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FactStaleData {
    pub fact_id: String,
    pub expected: serde_json::Value,
    pub observed: serde_json::Value,
    pub detected_at: DateTime<Utc>,
    pub evidence_hash: String,
    /// 受影响的能力 / 计划。
    #[serde(default)]
    pub dependent: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionRecordedData {
    pub decision_id: String,
    pub proposal_id: String,
    pub target_ref: String,
    pub tier: EffectTier,
    pub effect_mode: EffectMode,
    pub gates: Gates,
    pub rollback_point: RollbackPoint,
    pub approver: String,
}

/// 事件体：`event` 字段为契约名（docs/04 §3）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event")]
pub enum EventKind {
    #[serde(rename = "task.start")]
    TaskStart(TaskStartData),
    #[serde(rename = "task.end")]
    TaskEnd(TaskEndData),
    #[serde(rename = "step.plan")]
    StepPlan(StepPlanData),
    #[serde(rename = "step.act")]
    StepAct(StepActData),
    #[serde(rename = "step.observe")]
    StepObserve(StepObserveData),
    #[serde(rename = "human.request")]
    HumanRequest(HumanRequestData),
    #[serde(rename = "human.response")]
    HumanResponse(HumanResponseData),
    #[serde(rename = "error")]
    Error(ErrorData),
    #[serde(rename = "proposal")]
    Proposal(ProposalEventData),
    #[serde(rename = "gate.checked")]
    Gate(GateEventData),
    #[serde(rename = "promote")]
    Promote(PromoteData),
    #[serde(rename = "rollback")]
    Rollback(RollbackData),
    #[serde(rename = "permission.checked")]
    PermissionChecked(PermissionCheckedData),
    #[serde(rename = "permission.denied")]
    PermissionDenied(PermissionDeniedData),
    #[serde(rename = "friction.detected")]
    FrictionDetected(FrictionDetectedData),
    #[serde(rename = "idea.logged")]
    IdeaLogged(IdeaLoggedData),
    #[serde(rename = "request.raised")]
    RequestRaised(RequestRaisedData),
    #[serde(rename = "consequence.assessed")]
    ConsequenceAssessed(ConsequenceAssessedData),
    #[serde(rename = "unattended.start")]
    UnattendedStart(UnattendedStartData),
    #[serde(rename = "unattended.stop")]
    UnattendedStop(UnattendedStopData),
    #[serde(rename = "unattended.renewed")]
    UnattendedRenewed(UnattendedRenewedData),
    #[serde(rename = "unattended.expired")]
    UnattendedExpired(UnattendedExpiredData),
    #[serde(rename = "injection.attempt")]
    InjectionAttempt(InjectionAttemptData),
    #[serde(rename = "fact.proposed")]
    FactProposed(FactProposedData),
    #[serde(rename = "fact.probed")]
    FactProbed(FactProbedData),
    #[serde(rename = "fact.committed")]
    FactCommitted(FactCommittedData),
    #[serde(rename = "fact.stale")]
    FactStale(FactStaleData),
    #[serde(rename = "decision.recorded")]
    DecisionRecorded(DecisionRecordedData),
}

impl EventKind {
    pub fn tag(&self) -> &'static str {
        match self {
            EventKind::TaskStart(_) => "task.start",
            EventKind::TaskEnd(_) => "task.end",
            EventKind::StepPlan(_) => "step.plan",
            EventKind::StepAct(_) => "step.act",
            EventKind::StepObserve(_) => "step.observe",
            EventKind::HumanRequest(_) => "human.request",
            EventKind::HumanResponse(_) => "human.response",
            EventKind::Error(_) => "error",
            EventKind::Proposal(_) => "proposal",
            EventKind::Gate(_) => "gate.checked",
            EventKind::Promote(_) => "promote",
            EventKind::Rollback(_) => "rollback",
            EventKind::PermissionChecked(_) => "permission.checked",
            EventKind::PermissionDenied(_) => "permission.denied",
            EventKind::FrictionDetected(_) => "friction.detected",
            EventKind::IdeaLogged(_) => "idea.logged",
            EventKind::RequestRaised(_) => "request.raised",
            EventKind::ConsequenceAssessed(_) => "consequence.assessed",
            EventKind::UnattendedStart(_) => "unattended.start",
            EventKind::UnattendedStop(_) => "unattended.stop",
            EventKind::UnattendedRenewed(_) => "unattended.renewed",
            EventKind::UnattendedExpired(_) => "unattended.expired",
            EventKind::InjectionAttempt(_) => "injection.attempt",
            EventKind::FactProposed(_) => "fact.proposed",
            EventKind::FactProbed(_) => "fact.probed",
            EventKind::FactCommitted(_) => "fact.committed",
            EventKind::FactStale(_) => "fact.stale",
            EventKind::DecisionRecorded(_) => "decision.recorded",
        }
    }

    /// v2 新增事件（docs/04 §3）：不得用旧 schema 版本承载。
    pub fn requires_schema_v2(&self) -> bool {
        matches!(
            self,
            EventKind::FactProposed(_)
                | EventKind::FactProbed(_)
                | EventKind::FactCommitted(_)
                | EventKind::FactStale(_)
                | EventKind::DecisionRecorded(_)
        )
    }

    /// 事件引用的能力（id@version），用于按能力检索。
    pub fn capability_ref(&self) -> Option<&str> {
        match self {
            EventKind::StepPlan(d) => Some(&d.capability),
            EventKind::StepAct(d) => Some(&d.capability),
            _ => None,
        }
    }

    /// 事件引用的通道，用于按通道检索。
    pub fn channel_ref(&self) -> Option<&str> {
        match self {
            EventKind::StepPlan(d) => Some(&d.channel),
            EventKind::StepAct(d) => Some(&d.channel),
            EventKind::StepObserve(d) => Some(&d.channel),
            _ => None,
        }
    }
}

/// docs/04 §3 的全部事件名（v2 共 28 个）。
pub const ALL_EVENT_TAGS: [&str; 28] = [
    "task.start",
    "task.end",
    "step.plan",
    "step.act",
    "step.observe",
    "human.request",
    "human.response",
    "error",
    "proposal",
    "gate.checked",
    "promote",
    "rollback",
    "permission.checked",
    "permission.denied",
    "friction.detected",
    "idea.logged",
    "request.raised",
    "consequence.assessed",
    "unattended.start",
    "unattended.stop",
    "unattended.renewed",
    "unattended.expired",
    "injection.attempt",
    "fact.proposed",
    "fact.probed",
    "fact.committed",
    "fact.stale",
    "decision.recorded",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraceEvent {
    pub event_id: String,
    pub ts_wall: DateTime<Utc>,
    pub ts_mono_ms: u64,
    #[serde(default)]
    pub trace_id: Option<String>,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    pub actor: Actor,
    pub host: String,
    pub schema_version: String,
    pub semconv_version: String,
    #[serde(default = "default_trust")]
    pub trust: Trust,
    #[serde(flatten)]
    pub kind: EventKind,
}

fn default_trust() -> Trust {
    Trust::Trusted
}

impl TraceEvent {
    pub fn validate(&self) -> Vec<Violation> {
        let mut out = Vec::new();
        if self.event_id.trim().is_empty() {
            out.push(Violation::new("event_id", "不能为空（用于去重）"));
        }
        if self.host.trim().is_empty() {
            out.push(Violation::new("host", "不能为空"));
        }
        if self.schema_version.trim().is_empty() {
            out.push(Violation::new("schema_version", "不能为空"));
        }
        if self.semconv_version.trim().is_empty() {
            out.push(Violation::new("semconv_version", "不能为空（必须 pin）"));
        }
        if self.kind.requires_schema_v2()
            && crate::schema_major(&self.schema_version).unwrap_or(0) < 2
        {
            out.push(Violation::new(
                "schema_version",
                "v2 新增事件必须用 schema_version ≥ 2 承载（docs/04 §3）",
            ));
        }
        match &self.kind {
            EventKind::TaskStart(_) | EventKind::TaskEnd(_) => {
                if self
                    .task_id
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .is_empty()
                {
                    out.push(Violation::new("task_id", "task.* 事件必须带 task_id"));
                }
            }
            EventKind::InjectionAttempt(d) => {
                if d.content_sha256.len() != 64
                    || !d.content_sha256.chars().all(|c| c.is_ascii_hexdigit())
                {
                    out.push(Violation::new(
                        "content_sha256",
                        "必须为 64 位十六进制哈希（不存正文）",
                    ));
                }
            }
            EventKind::Error(d) if d.class.trim().is_empty() => {
                out.push(Violation::new("error.class", "不能为空"));
            }
            EventKind::FactProposed(d) => {
                for (field, value) in [
                    ("fact_id", &d.fact_id),
                    ("subject", &d.subject),
                    ("predicate", &d.predicate),
                    ("probe_ref", &d.probe_ref),
                ] {
                    if value.trim().is_empty() {
                        out.push(Violation::new(field, "不能为空"));
                    }
                }
                if d.value_redacted.is_none() && d.value_sha256.is_none() {
                    out.push(Violation::new(
                        "value",
                        "必须给脱敏值或哈希之一（docs/04 §5）",
                    ));
                }
                if let Some(hash) = &d.value_sha256 {
                    if !sha256_hex_ok(hash) {
                        out.push(Violation::new(
                            "value_sha256",
                            "必须是 64 位十六进制哈希（不存正文）",
                        ));
                    }
                }
                if let Some(value) = &d.value_redacted {
                    scan_text(&value.to_string(), "value_redacted", &mut out);
                }
            }
            EventKind::FactProbed(d) => {
                if d.fact_id.trim().is_empty() {
                    out.push(Violation::new("fact_id", "不能为空"));
                }
                if !sha256_hex_ok(&d.evidence_hash) {
                    out.push(Violation::new(
                        "evidence_hash",
                        "必须是 64 位十六进制哈希（不存正文）",
                    ));
                }
            }
            EventKind::FactCommitted(d) => {
                if d.fact_id.trim().is_empty() {
                    out.push(Violation::new("fact_id", "不能为空"));
                }
                if d.version.trim().is_empty() {
                    out.push(Violation::new("version", "不能为空"));
                }
            }
            EventKind::FactStale(d) => {
                if d.fact_id.trim().is_empty() {
                    out.push(Violation::new("fact_id", "不能为空"));
                }
                if !sha256_hex_ok(&d.evidence_hash) {
                    out.push(Violation::new(
                        "evidence_hash",
                        "必须是 64 位十六进制哈希（不存正文）",
                    ));
                }
                scan_text(&d.expected.to_string(), "expected", &mut out);
                scan_text(&d.observed.to_string(), "observed", &mut out);
            }
            EventKind::DecisionRecorded(d) => {
                for (field, value) in [
                    ("decision_id", &d.decision_id),
                    ("proposal_id", &d.proposal_id),
                    ("target_ref", &d.target_ref),
                    ("approver", &d.approver),
                ] {
                    if value.trim().is_empty() {
                        out.push(Violation::new(field, "不能为空"));
                    }
                }
            }
            _ => {}
        }
        out
    }
}

/// trace 检索条件；字段为空表示不限制。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceQuery {
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub trace_id: Option<String>,
    #[serde(default)]
    pub event: Option<String>,
    #[serde(default)]
    pub capability: Option<String>,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub since_mono_ms: Option<u64>,
    #[serde(default)]
    pub until_mono_ms: Option<u64>,
    #[serde(default)]
    pub limit: Option<usize>,
}

impl TraceQuery {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn matches(&self, ev: &TraceEvent) -> bool {
        if let Some(t) = &self.task_id {
            if ev.task_id.as_deref() != Some(t.as_str()) {
                return false;
            }
        }
        if let Some(t) = &self.trace_id {
            if ev.trace_id.as_deref() != Some(t.as_str()) {
                return false;
            }
        }
        if let Some(t) = &self.event {
            if ev.kind.tag() != t {
                return false;
            }
        }
        if let Some(c) = &self.capability {
            if ev.kind.capability_ref() != Some(c.as_str()) {
                return false;
            }
        }
        if let Some(c) = &self.channel {
            if ev.kind.channel_ref() != Some(c.as_str()) {
                return false;
            }
        }
        if let Some(s) = self.since_mono_ms {
            if ev.ts_mono_ms < s {
                return false;
            }
        }
        if let Some(u) = self.until_mono_ms {
            if ev.ts_mono_ms > u {
                return false;
            }
        }
        true
    }
}
