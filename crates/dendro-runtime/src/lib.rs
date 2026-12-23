//! 年轮最小运行时（七步 ①② 的极简垂直切片）：
//! 确定性探针执行器 + Fact 闭环编排器 + K1 中止 / K3 预算守卫 + 工具清单导入 + demo。
//!
//! 纪律：不接任何 LLM / 云端 API；纯标准库 + 现有 workspace 依赖；
//! 探针只读或限于白名单安全动作族（docs/03 G）；命令不经 shell。
//!
//! 定位说明：docs/06 §1 规划中探针执行归 `dendro-world`；本 crate 是其最小切片先行落地，
//! 后续扩展（世界模型 / 预演）并入时以本 crate 为基础。

pub mod abort;
pub mod apply;
pub mod artifact;
pub mod bridge;
pub mod budget;
pub mod compute;
pub mod context;
pub mod cycle;
pub mod demo;
pub mod dispatch;
pub mod envelope;
pub mod finder;
pub mod friction;
pub mod probe;
pub mod propose;
pub mod qoder_adapter;
pub mod report;
pub mod review;
pub mod run;
pub mod self_model;
pub mod session;
pub mod slicer;
pub mod step;
pub mod tiering;
pub mod tools_import;
pub mod tools_scan;
mod trace_sink;

pub use abort::{AbortHandle, Aborted};
pub use artifact::{build_toc, read_artifact, ReadMode, TocEntry};
pub use bridge::{project_registry_entry, score_view, view_from_spec, ToolMetadataView};
pub use budget::{
    BudgetDimension, BudgetExceeded, BudgetGuard, BudgetLimits, BudgetRemaining, BudgetSnapshot,
    BudgetUsage,
};
pub use compute::{
    ComputeBackend, ComputeError, ComputeResponse, MockBackend, SubprocessJsonBackend,
};
pub use context::{
    estimate_tokens, CompileError, CompiledContext, ContextAllowlist, ContextBudget,
    ContextCompileRequest, ContextCompiler, ContextFactInput, DropReason, DroppedEntry,
    DroppedReport, SessionTurnSummary, BLOCK_OVERHEAD_TOKENS,
};
pub use cycle::{placeholder_output_hash, proposed_fact, CycleReport, FactCycle};
pub use demo::{run_demo, DemoSummary, DEMO_ENV_VAR};
pub use dispatch::{
    arg_str, DirectMatcher, ToolCallRequest, ToolCallResult, ToolDispatch, ToolHandler, ToolSpec,
};
pub use envelope::{
    guardrail_response, spill_to_artifact, truncate_chars, wrap_invalid_envelope, ArtifactRef,
    EnvelopeLimits, EnvelopeMeta, EnvelopeStatus, EnvelopeTrace, RequestEnvelope, ResponseEnvelope,
    TaskSpec, DEFAULT_INLINE_THRESHOLD_CHARS, DEFAULT_MAX_SUMMARY_CHARS,
};
pub use finder::{
    dispatch_from_proposal, dispatch_from_proposal_with_vision, find_candidates,
    resolve_dispatch_permission, try_dispatch_direct, CandidateSource, CandidateTool,
    DispatchOutcome, DispatchStatus, RejectReason,
};
pub use friction::{
    parse_friction_lines, sanitize, FrictionIngestor, FrictionRecord, IngestStats, Severity,
    WorkspaceBuilder, DEFAULT_CONSTRAINTS, SUMMARY_MAX_CHARS,
};
pub use probe::{ProbeOutcome, ProbeRunner, ProbeVerdict};
pub use propose::{friction_proposal_id, propose_from_friction, FrictionDraftInfo, ProposeOutcome};
pub use qoder_adapter::{
    benign_probe_exit, source_file_id, translate_line, FileCursor, LineTranslation, PendingToolUse,
    QoderIngestState, QoderIngestStats, QoderIngestor, UsageState,
};
pub use report::{
    build_report, esc as html_escape, render_html, render_json, render_md, write_output,
    AuditReport, Disclosure, ImprovementDelta, OverviewKpi, ProposalVerification, SessionSummary,
    TopFrictionItem, PENDING_BASELINE,
};
pub use review::{proposal_from_candidate, LedgerOutcome, PendingItem, ProposalLedger, Reviewer};
pub use run::{
    run_once, run_once_cli, run_once_envelope, RunError, RunOptions, RunOutcome,
    DEFAULT_OUTPUT_SCHEMA_HINT, DEFAULT_SYSTEM_CONTRACT,
};
pub use self_model::{
    DerivationReport, FactCycleStats, L4CallStats, SelfModelBuilder, ToolUsageStats, WindowSpec,
    MIN_SAMPLES,
};
pub use session::{RolloverOutcome, RolloverPolicy, SessionCheckpoint, SessionState};
pub use slicer::{slice_input, SliceKind, SliceResult, SlicerConfig};
pub use step::{ReasoningStep, StepReport, StepVerdict};
pub use tiering::{
    compute_tier_transitions, record_transitions, CapabilityHeat, CapabilityTier, TierPolicy,
    TierTransition, WindowStat,
};
pub use tools_import::{adapt_entry, import_json, ImportStats, RejectedEntry};
pub use tools_scan::{
    load_prefs_meta, make_tool_id, render_projection_md, sanitize_tool_name, scan_host,
    set_tool_purpose, upsert_scanned, MissingEntry, PrefsMeta, ScanReport, ScanUpsert,
}; // H.6：委派留痕参数需要跨 crate 构造 TraceSink，升为公开 API。
pub use trace_sink::TraceSink;
