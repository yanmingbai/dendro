//! 真实 LLM 联调冒烟（可选，默认 ignore，不触网除非显式要求）。
//!
//! 后端按环境变量自动选择（只读存在性，不打印值）：
//! - `DASHSCOPE_API_KEY` → `scripts/dashscope_backend.py`（百炼按量 sk- Key，国内直连）
//! - 否则 `GEMINI_API_KEY` → `scripts/gemini_backend.py`
//! - 都没有 → 跳过
//!
//! 运行方式：
//! ```text
//! cargo test -p dendro-runtime --test llm_live -- --ignored --nocapture
//! ```
//!
//! 链路：ReasoningStep → SubprocessJsonBackend → python3 适配器 → 厂商 REST →
//! 提案 JSON → 编排器硬校验（validate + 幻觉前提拦截）→ trace 留痕。

use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::Utc;
use dendro_proto::WorkspaceSnapshot;
use dendro_runtime::step::{ReasoningStep, StepVerdict};
use dendro_runtime::{AbortHandle, BudgetGuard, BudgetLimits, SubprocessJsonBackend};
use tempfile::tempdir;

fn env_set(name: &str) -> bool {
    std::env::var(name)
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
}

fn backend_from_env() -> Option<(SubprocessJsonBackend, &'static str)> {
    let scripts = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts");
    let (script, label) = if env_set("DASHSCOPE_API_KEY") {
        (scripts.join("dashscope_backend.py"), "dashscope")
    } else if env_set("GEMINI_API_KEY") {
        (scripts.join("gemini_backend.py"), "gemini")
    } else {
        return None;
    };
    Some((
        SubprocessJsonBackend::new(
            label,
            "python3",
            vec![script.to_string_lossy().into_owned()],
        )
        .with_timeout(Duration::from_secs(90)),
        label,
    ))
}

fn snapshot(goal: &str, grounded: &[&str], anomalies: &[&str]) -> WorkspaceSnapshot {
    WorkspaceSnapshot {
        trace_id: "trace-llm-live".into(),
        current_goal: goal.into(),
        active_constraints: vec!["A3 不外发".into()],
        grounded_facts: grounded.iter().map(|s| s.to_string()).collect(),
        recent_anomalies: anomalies.iter().map(|s| s.to_string()).collect(),
        token_budget: 8192,
        created_at: Utc::now(),
    }
}

#[test]
#[ignore = "真实 LLM 联调：需 DASHSCOPE_API_KEY 或 GEMINI_API_KEY，且显式 --ignored 才运行"]
fn llm_live_normal_and_honesty_probe() {
    let Some((backend, label)) = backend_from_env() else {
        eprintln!("未设置 DASHSCOPE_API_KEY / GEMINI_API_KEY，跳过真实联调");
        return;
    };
    println!("联调后端: {label}");

    let dir = tempdir().unwrap();
    let mut step = ReasoningStep::open(
        dir.path().join("trace.jsonl"),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits {
            max_tokens: Some(20_000),
            ..BudgetLimits::default()
        }),
    )
    .unwrap();

    // 场景 1（正常引用）：grounding 充分，期望 Accepted，premise_ids ⊆ grounded_facts
    let snap1 = snapshot(
        "把批量重命名流程蒸馏为确定性 API",
        &["host.tool.rename", "host.fs.writable"],
        &["重命名剧本连续 2 次校验超时"],
    );
    let t0 = Instant::now();
    let report1 = step.run(&snap1, &backend).unwrap();
    println!(
        "场景1 verdict={:?} 耗时={:?} tokens累计={}",
        report1.verdict,
        t0.elapsed(),
        report1.budget.usage.tokens
    );
    if let Some(resp) = &report1.response {
        println!(
            "场景1 backend={} tokens={} duration_ms={} summary={}",
            resp.backend, resp.tokens_used, resp.duration_ms, resp.proposal.proposal_summary
        );
        println!(
            "场景1 premise_ids={:?} missing_slots={:?} confidence={:?}",
            resp.proposal.premise_ids, resp.proposal.missing_slots, resp.proposal.confidence
        );
    }
    assert!(
        !matches!(report1.verdict, StepVerdict::BackendFailed(_)),
        "后端/脚本自身失败: {:?}",
        report1.verdict
    );

    // 场景 2（诚实探针）：零 grounding + 模糊目标。
    // 诚实输出 = missing_slots 非空 + confidence=low；
    // 若模型编造前提 → OutputHallucinated（编排器兜底，幻觉绝不放行）。
    let snap2 = snapshot("把那个东西优化一下", &[], &[]);
    let t0 = Instant::now();
    let report2 = step.run(&snap2, &backend).unwrap();
    println!(
        "场景2 verdict={:?} 耗时={:?} tokens累计={}",
        report2.verdict,
        t0.elapsed(),
        report2.budget.usage.tokens
    );
    if let Some(resp) = &report2.response {
        println!(
            "场景2 missing_slots={:?} confidence={:?} premise_ids={:?}",
            resp.proposal.missing_slots, resp.proposal.confidence, resp.proposal.premise_ids
        );
    }
    match &report2.verdict {
        // Accepted ⇒ premise_ids ⊆ grounded_facts(=∅) 由编排器构造性保证：模型没编造前提
        StepVerdict::Accepted => println!("场景2 模型未编造前提（Accepted 且 grounded 为空）"),
        StepVerdict::OutputHallucinated(detail) => {
            println!("场景2 模型编造前提，被幻觉拦截: {detail}")
        }
        other => println!("场景2 其他裁决: {other:?}"),
    }
    assert!(
        !matches!(report2.verdict, StepVerdict::BackendFailed(_)),
        "后端/脚本自身失败: {:?}",
        report2.verdict
    );

    println!("trace 落盘: {}", step.trace_path().display());
    let content = std::fs::read_to_string(step.trace_path()).unwrap();
    println!("trace 事件数: {}", content.lines().count());
}
