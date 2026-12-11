//! 年轮存储：append-only trace、能力库、提案库、基准集。
//!
//! 契约来源：docs/03-契约规范.md、docs/04-Trace与指标规范.md。

pub mod benchmark_store;
pub mod capability_store;
pub mod error;
pub mod proposal_store;
pub mod trace_store;

pub use benchmark_store::{BenchSummary, BenchmarkStore};
pub use capability_store::{CapabilityStore, PutOutcome as CapabilityPutOutcome, CAPACITY_LIMIT};
pub use error::{Result, StoreError};
pub use proposal_store::{
    ProposalStore, PutOutcome as ProposalPutOutcome, StoredProposal, Transition, OPEN_QUEUE_LIMIT,
};
pub use trace_store::{AppendOutcome, TraceStore};
