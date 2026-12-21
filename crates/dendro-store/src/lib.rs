//! 年轮存储：append-only trace、能力库、提案库、基准集、事实库、决策记录、SelfModel、ComputeProfile、静态工具登记。
//!
//! 契约来源：docs/03-契约规范.md（v2.1）、docs/04-Trace与指标规范.md（v2）。

pub mod benchmark_store;
pub mod capability_store;
pub mod compute_profile_store;
pub mod decision_store;
pub mod error;
pub mod fact_store;
pub mod proposal_store;
pub mod self_model_store;
pub mod tool_registry;
pub mod trace_store;

pub use benchmark_store::{BenchSummary, BenchmarkStore};
pub use capability_store::{CapabilityStore, PutOutcome as CapabilityPutOutcome, CAPACITY_LIMIT};
pub use compute_profile_store::{ComputeProfileStore, PutOutcome as ComputeProfilePutOutcome};
pub use decision_store::{DecisionStore, PutOutcome as DecisionPutOutcome};
pub use error::{Result, StoreError};
pub use fact_store::{FactPutOutcome, FactStore};
pub use proposal_store::{
    ProposalStore, PutOutcome as ProposalPutOutcome, StoredProposal, Transition, OPEN_QUEUE_LIMIT,
};
pub use self_model_store::{PutOutcome as SelfModelPutOutcome, SelfModelStore};
pub use tool_registry::{ToolPutOutcome, ToolRegistry};
pub use trace_store::{AppendOutcome, TraceStore};
