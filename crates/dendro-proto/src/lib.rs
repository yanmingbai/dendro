//! 年轮契约数据类型：能力 / 通道 / 提案 / 权限 / 对象 / trace 事件 / 基准集。
//!
//! 契约来源：docs/03-契约规范.md（v2）、docs/04-Trace与指标规范.md（v2）。
//! 一切可扩展的东西都是数据；类型只负责结构与可静态校验的不变量。

pub mod benchmark;
pub mod capability;
pub mod channel;
pub mod common;
pub mod objects;
pub mod permission;
pub mod policy;
pub mod proposal;
pub mod tool;
pub mod trace;
pub mod workspace;

pub use benchmark::{BenchItem, BenchmarkSet, CanaryPartition, Fixture};
pub use capability::{
    AssetClass, CapStats, Capability, CapabilityKind, CapabilityStatus, Entry, EntryKind, Fallback,
    Lineage, Param, Step, Verification,
};
pub use channel::{ActionType, ChannelContract, ChannelKind, ChannelLimits, Spec};
pub use common::{
    find_forbidden_markers, kebab_ok, object_id_ok, sha256_hex_ok, Actor, Budget, Confidence,
    ConstraintViolation, Cost, EnvFingerprint, Risk, RiskLevel, TaskSource, Trust, Violation,
};
pub use objects::{
    Availability, CapabilityStat, CapacityTrio, ChannelStat, ComputeCost, ComputeProfile,
    ComputeTier, Corruption, CoverageGap, DecisionEvidence, DecisionOutcome, DecisionRecord,
    DecisionTarget, EffectMode, Fact, FactEvidence, FactLineage, FactSource, FactStatus,
    GateResult, Gates, Probe, RollbackPoint, SelfModel, Window, CAPACITY_SAFETY_CAP,
};
pub use permission::{
    Decision, Deny, Grant, GrantMode, PermissionFile, Quota, Scope, ScopeKind, SudoMode,
    SudoPolicy, Tier,
};
pub use policy::PolicyConfig;
pub use proposal::{
    Approval, ApprovalReq, Authority, Canary, EffectTier, Evidence, ExpectedGain, Operator,
    Proposal, ProposalBudget, ProposalStatus, ProposalValidation, Rollback, Split, Target,
    TargetKind,
};
pub use tool::ToolEntry;
pub use trace::*;
pub use workspace::{CandidateProposal, SuggestedAction, WorkspaceSnapshot};

/// 事件 schema 版本：v2 新增 5 个事件（docs/04 §3）。
pub const SCHEMA_VERSION: &str = "2";

/// v1 事件仍可反序列化（向后兼容）；v2 新增事件要求 `schema_version` ≥ 2。
pub const SCHEMA_VERSION_V1: &str = "1";

/// 取 schema 版本号的主版本；无法解析时返回 `None`。
pub fn schema_major(version: &str) -> Option<u32> {
    version.trim().split('.').next()?.parse().ok()
}

/// 导出层未启用前的占位 pin；启用前必须替换为具体 semconv commit（docs/04 §12）。
pub const SEMCONV_VERSION: &str = "dev-unpinned";
