//! 年轮最小运行时（七步 ①② 的极简垂直切片）：
//! 确定性探针执行器 + Fact 闭环编排器 + demo。
//!
//! 纪律：不接任何 LLM / 云端 API；纯标准库 + 现有 workspace 依赖；
//! 探针只读或限于白名单安全动作族（docs/03 G）；命令不经 shell。
//!
//! 定位说明：docs/06 §1 规划中探针执行归 `dendro-world`；本 crate 是其最小切片先行落地，
//! 后续扩展（世界模型 / 预演）并入时以本 crate 为基础。

pub mod cycle;
pub mod demo;
pub mod probe;

pub use cycle::{placeholder_output_hash, proposed_fact, CycleReport, FactCycle};
pub use demo::{run_demo, DemoSummary, DEMO_ENV_VAR};
pub use probe::{ProbeOutcome, ProbeRunner, ProbeVerdict};
