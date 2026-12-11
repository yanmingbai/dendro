//! 年轮契约数据类型：能力 / 通道 / 提案 / 权限 / trace 事件 / 基准集。
//!
//! 契约来源：docs/03-契约规范.md、docs/04-Trace与指标规范.md。
//! 一切可扩展的东西都是数据；类型只负责结构与可静态校验的不变量。

pub mod benchmark;
pub mod capability;
pub mod channel;
pub mod common;
pub mod permission;
pub mod proposal;
pub mod trace;

pub use benchmark::{BenchItem, BenchmarkSet, CanaryPartition, Fixture};
pub use capability::{
    CapStats, Capability, CapabilityKind, CapabilityStatus, Entry, EntryKind, Fallback, Lineage,
    Param, Step, Verification,
};
pub use channel::{ActionType, ChannelContract, ChannelKind, ChannelLimits, Spec};
pub use common::{
    find_forbidden_markers, kebab_ok, Actor, Budget, Confidence, ConstraintViolation, Cost,
    EnvFingerprint, Risk, RiskLevel, TaskSource, Trust, Violation,
};
pub use permission::{
    Decision, Deny, Grant, GrantMode, PermissionFile, Quota, Scope, ScopeKind, SudoMode,
    SudoPolicy, Tier,
};
pub use proposal::{
    Approval, ApprovalReq, Authority, Canary, Evidence, ExpectedGain, Layer, Operator, Proposal,
    ProposalBudget, ProposalStatus, ProposalValidation, Rollback, Split, Target, TargetKind,
};
pub use trace::*;

pub const SCHEMA_VERSION: &str = "1";

/// 导出层未启用前的占位 pin；启用前必须替换为具体 semconv commit（docs/04 §12）。
pub const SEMCONV_VERSION: &str = "dev-unpinned";
