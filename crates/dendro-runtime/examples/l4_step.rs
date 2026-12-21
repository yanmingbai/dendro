//! L4 单步闭环示例：合法调用（idea.logged）与幻觉前提拦截（error）各跑一次。
//!
//! 运行：`cargo run -p dendro-runtime --example l4_step -- <输出目录>`
//! 不接任何真实模型：用 MockBackend 验证接口形状与判据（docs/03 H.3）。

use chrono::Utc;
use dendro_proto::{CandidateProposal, Confidence, SuggestedAction, WorkspaceSnapshot};
use dendro_runtime::{
    AbortHandle, BudgetGuard, BudgetLimits, MockBackend, ReasoningStep, StepVerdict,
};

fn snapshot() -> WorkspaceSnapshot {
    WorkspaceSnapshot {
        trace_id: "trace-l4-demo".into(),
        current_goal: "把批量重命名流程蒸馏为确定性 API".into(),
        active_constraints: vec!["A3 不外发".into(), "T2 权限档".into()],
        grounded_facts: vec!["host.tool.rename".into()],
        recent_anomalies: vec!["重命名剧本连续 2 次校验超时".into()],
        token_budget: 4096,
        created_at: Utc::now(),
    }
}

fn proposal(premises: &[&str]) -> CandidateProposal {
    CandidateProposal {
        proposal_summary: "把重命名剧本蒸馏为 deterministic_api".into(),
        premise_ids: premises.iter().map(|s| s.to_string()).collect(),
        missing_slots: vec![],
        confidence: Confidence::Medium,
        suggested_action: SuggestedAction {
            kind: "distill_capability".into(),
            target: Some("rename-files".into()),
            detail: None,
        },
    }
}

fn main() {
    let dir = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/tmp/dendro-l4-demo".into());
    std::fs::create_dir_all(&dir).expect("创建输出目录");
    let trace_path = std::path::Path::new(&dir).join("trace.jsonl");

    let mut step = ReasoningStep::open(
        &trace_path,
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits {
            max_tokens: Some(1000),
            ..BudgetLimits::default()
        }),
    )
    .expect("打开编排器");

    // 1) 合法调用：前提全部在 grounded_facts 内
    let ok_backend =
        MockBackend::new("mock-strong", proposal(&["host.tool.rename"])).with_tokens(120);
    let report = step.run(&snapshot(), &ok_backend).expect("闭环执行");
    println!("—— 合法调用 ——");
    println!("verdict: {:?}", report.verdict);
    println!(
        "预算: steps={} calls={} tokens={}（余量 tokens={:?}）",
        report.budget.usage.steps,
        report.budget.usage.calls,
        report.budget.usage.tokens,
        report.budget.remaining.tokens
    );

    // 2) 幻觉前提：引用 grounded_facts 之外的 ghost.fact
    let bad_backend = MockBackend::new(
        "mock-hallucinating",
        proposal(&["host.tool.rename", "ghost.fact"]),
    );
    let report = step.run(&snapshot(), &bad_backend).expect("闭环执行");
    println!("—— 幻觉拦截 ——");
    println!("verdict: {:?}", report.verdict);
    assert!(matches!(report.verdict, StepVerdict::OutputHallucinated(_)));

    println!("—— trace.jsonl 落盘内容 ——");
    let content = std::fs::read_to_string(&trace_path).expect("读取 trace");
    for line in content.lines() {
        println!("{line}");
    }
    println!("trace 文件: {}", trace_path.display());
}
