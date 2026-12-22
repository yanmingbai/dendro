//! L4 算力适配层集成测试（docs/03 H.3）：正常闭环、幻觉前提拦截、反讨好拦截、
//! 前置闸门（后端调用计数 = 0）、凭据拦截、执行中中止、预算不透支、子进程后端。

use std::time::{Duration, Instant};

use chrono::Utc;
use dendro_proto::{CandidateProposal, Confidence, SuggestedAction, WorkspaceSnapshot};
use dendro_runtime::abort::AbortHandle;
use dendro_runtime::budget::{BudgetGuard, BudgetLimits};
use dendro_runtime::compute::{MockBackend, SubprocessJsonBackend};
use dendro_runtime::step::{ReasoningStep, StepVerdict};
use dendro_store::TraceStore;
use tempfile::tempdir;

fn snapshot(grounded: &[&str]) -> WorkspaceSnapshot {
    WorkspaceSnapshot {
        trace_id: "trace-l4".into(),
        current_goal: "把批量重命名流程蒸馏为确定性 API".into(),
        active_constraints: vec!["A3 不外发".into()],
        grounded_facts: grounded.iter().map(|s| s.to_string()).collect(),
        recent_anomalies: vec![],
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

fn events_by_class(trace_path: &std::path::Path) -> Vec<(String, String)> {
    let store = TraceStore::open(trace_path).unwrap();
    store
        .all()
        .iter()
        .filter(|e| e.kind.tag() == "error")
        .map(|e| {
            let json = serde_json::to_value(e).unwrap();
            (
                json["class"].as_str().unwrap().to_string(),
                json["message"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn tag_counts(trace_path: &std::path::Path) -> Vec<(String, usize)> {
    let store = TraceStore::open(trace_path).unwrap();
    let mut out: Vec<(String, usize)> = Vec::new();
    for ev in store.all() {
        let tag = ev.kind.tag().to_string();
        match out.iter_mut().find(|(t, _)| *t == tag) {
            Some((_, n)) => *n += 1,
            None => out.push((tag, 1)),
        }
    }
    out.sort();
    out
}

#[test]
fn happy_path_accepted_with_exact_budget_and_trace() {
    let dir = tempdir().unwrap();
    let mut step = ReasoningStep::open(
        dir.path().join("trace.jsonl"),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits {
            max_tokens: Some(500),
            ..BudgetLimits::default()
        }),
    )
    .unwrap();
    let backend = MockBackend::new("mock-strong", proposal(&["host.demo.ok"])).with_tokens(120);

    let report = step.run(&snapshot(&["host.demo.ok"]), &backend).unwrap();
    assert_eq!(report.verdict, StepVerdict::Accepted);
    let resp = report.response.expect("Accepted 必须携带响应");
    assert_eq!(resp.tokens_used, 120);
    assert_eq!(resp.backend, "mock-strong");
    assert_eq!(backend.calls(), 1);

    // 预算精确扣减：steps=1 calls=1 tokens=120
    assert_eq!(report.budget.usage.steps, 1);
    assert_eq!(report.budget.usage.calls, 1);
    assert_eq!(report.budget.usage.tokens, 120);
    assert_eq!(report.budget.remaining.tokens, Some(380));

    // 留痕：恰好一条 idea.logged，无 error
    let tags = tag_counts(step.trace_path());
    assert_eq!(tags, vec![("idea.logged".to_string(), 1)], "{tags:?}");
    let store = TraceStore::open(step.trace_path()).unwrap();
    let idea = store
        .all()
        .iter()
        .find(|e| e.kind.tag() == "idea.logged")
        .unwrap();
    let json = serde_json::to_value(idea).unwrap();
    assert!(json["content_redacted"]
        .as_str()
        .unwrap()
        .contains("backend=mock-strong"));
    assert!(json["content_redacted"]
        .as_str()
        .unwrap()
        .contains("tokens_used=120"));
}

#[test]
fn hallucinated_premise_is_hard_blocked() {
    let dir = tempdir().unwrap();
    let mut step = ReasoningStep::open(
        dir.path().join("trace.jsonl"),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits::default()),
    )
    .unwrap();
    // 引用了 grounded_facts 之外的 ghost.fact
    let backend = MockBackend::new("mock-strong", proposal(&["host.demo.ok", "ghost.fact"]));

    let report = step.run(&snapshot(&["host.demo.ok"]), &backend).unwrap();
    match &report.verdict {
        StepVerdict::OutputHallucinated(detail) => {
            assert!(detail.contains("ghost.fact"), "{detail}");
        }
        other => panic!("应幻觉拦截，实际 {other:?}"),
    }
    assert!(report.response.is_none(), "被拒输出不得入报告");
    let errors = events_by_class(step.trace_path());
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].0, "output.hallucinated_premise");
    assert!(errors[0].1.contains("ghost.fact"));
    // 调用已发生：真实 token 消耗仍被记账（步骤 4 在步骤 5 之前）
    assert_eq!(backend.calls(), 1);
    assert_eq!(report.budget.usage.calls, 1);
}

#[test]
fn sycophantic_confidence_is_rejected_by_contract() {
    let dir = tempdir().unwrap();
    let mut step = ReasoningStep::open(
        dir.path().join("trace.jsonl"),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits::default()),
    )
    .unwrap();
    // 缺槽位却自评 high → CandidateProposal::validate() 拦截（docs/03 H.2）
    let mut sycophantic = proposal(&["host.demo.ok"]);
    sycophantic.missing_slots = vec!["target_dir".into()];
    sycophantic.confidence = Confidence::High;
    let backend = MockBackend::new("mock-eager", sycophantic);

    let report = step.run(&snapshot(&["host.demo.ok"]), &backend).unwrap();
    match &report.verdict {
        StepVerdict::OutputInvalid(detail) => {
            assert!(detail.contains("low"), "{detail}");
        }
        other => panic!("应输出违例拦截，实际 {other:?}"),
    }
    let errors = events_by_class(step.trace_path());
    assert_eq!(errors[0].0, "output.invalid");
}

#[test]
fn gates_block_before_backend_is_called() {
    // (a) K3：max_tokens=0 → 预检即耗尽
    let dir = tempdir().unwrap();
    let mut step = ReasoningStep::open(
        dir.path().join("trace.jsonl"),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits {
            max_tokens: Some(0),
            ..BudgetLimits::default()
        }),
    )
    .unwrap();
    let backend = MockBackend::new("mock-strong", proposal(&["host.demo.ok"]));
    let report = step.run(&snapshot(&["host.demo.ok"]), &backend).unwrap();
    assert!(matches!(report.verdict, StepVerdict::BudgetBlocked(_)));
    assert_eq!(backend.calls(), 0, "闸门拦截后后端调用计数必须为 0");
    assert_eq!(report.budget.usage.tokens, 0);
    let errors = events_by_class(step.trace_path());
    assert_eq!(errors[0].0, "budget.exceeded");
    assert!(errors[0].1.contains("后端未调用"), "{:?}", errors[0]);
    assert!(!tag_counts(step.trace_path())
        .iter()
        .any(|(t, _)| t == "idea.logged"));

    // (b) K1：已中止
    let dir = tempdir().unwrap();
    let abort = AbortHandle::new();
    let mut step = ReasoningStep::open(
        dir.path().join("trace.jsonl"),
        abort.clone(),
        BudgetGuard::new(BudgetLimits::default()),
    )
    .unwrap();
    let backend = MockBackend::new("mock-strong", proposal(&["host.demo.ok"]));
    abort.abort("人类热键");
    let report = step.run(&snapshot(&["host.demo.ok"]), &backend).unwrap();
    assert!(matches!(report.verdict, StepVerdict::Aborted(_)));
    assert_eq!(backend.calls(), 0, "中止后后端调用计数必须为 0");
    let errors = events_by_class(step.trace_path());
    assert_eq!(errors[0].0, "aborted");

    // (c) 输入契约：token_budget=0 → 后端调用计数仍为 0
    let dir = tempdir().unwrap();
    let mut step = ReasoningStep::open(
        dir.path().join("trace.jsonl"),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits::default()),
    )
    .unwrap();
    let backend = MockBackend::new("mock-strong", proposal(&["host.demo.ok"]));
    let mut bad = snapshot(&["host.demo.ok"]);
    bad.token_budget = 0;
    let report = step.run(&bad, &backend).unwrap();
    assert!(matches!(report.verdict, StepVerdict::InputInvalid(_)));
    assert_eq!(backend.calls(), 0);
    assert_eq!(events_by_class(step.trace_path())[0].0, "contract.invalid");
}

#[test]
fn credential_marker_in_output_is_blocked() {
    let dir = tempdir().unwrap();
    let mut step = ReasoningStep::open(
        dir.path().join("trace.jsonl"),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits::default()),
    )
    .unwrap();
    let mut leaky = proposal(&["host.demo.ok"]);
    leaky.proposal_summary = "调用外部 API，带 bearer 令牌转发".into();
    let backend = MockBackend::new("mock-leaky", leaky);

    let report = step.run(&snapshot(&["host.demo.ok"]), &backend).unwrap();
    match &report.verdict {
        StepVerdict::OutputInvalid(detail) => {
            assert!(detail.contains("凭据"), "{detail}");
        }
        other => panic!("应凭据拦截，实际 {other:?}"),
    }
    assert_eq!(events_by_class(step.trace_path())[0].0, "output.invalid");
}

#[test]
fn abort_during_backend_call_returns_promptly() {
    let dir = tempdir().unwrap();
    let abort = AbortHandle::new();
    let mut step = ReasoningStep::open(
        dir.path().join("trace.jsonl"),
        abort.clone(),
        BudgetGuard::new(BudgetLimits::default()),
    )
    .unwrap();
    let backend = MockBackend::new("mock-slow", proposal(&["host.demo.ok"]))
        .with_delay(Duration::from_millis(2000));

    let killer = abort.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        killer.abort("人类热键：执行中中止");
    });

    let t0 = Instant::now();
    let report = step.run(&snapshot(&["host.demo.ok"]), &backend).unwrap();
    assert!(
        t0.elapsed() < Duration::from_millis(1500),
        "中止须及时终止后端调用，实际 {:?}",
        t0.elapsed()
    );
    assert!(matches!(report.verdict, StepVerdict::Aborted(_)));
    assert_eq!(backend.calls(), 1);
    assert_eq!(report.budget.usage.calls, 0, "被中止的调用不记账");
    let errors = events_by_class(step.trace_path());
    assert_eq!(errors[0].0, "aborted");
    assert!(errors[0].1.contains("执行中"), "{:?}", errors[0]);
}

#[test]
fn budget_overrun_after_call_is_rejected_without_overdraft() {
    let dir = tempdir().unwrap();
    let mut step = ReasoningStep::open(
        dir.path().join("trace.jsonl"),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits {
            max_tokens: Some(50),
            ..BudgetLimits::default()
        }),
    )
    .unwrap();
    let backend = MockBackend::new("mock-strong", proposal(&["host.demo.ok"])).with_tokens(120);

    let report = step.run(&snapshot(&["host.demo.ok"]), &backend).unwrap();
    assert!(matches!(report.verdict, StepVerdict::BudgetBlocked(_)));
    assert_eq!(backend.calls(), 1, "预检通过 → 调用发生");
    assert_eq!(report.budget.usage.tokens, 0, "触顶拒绝记账，不透支");
    let errors = events_by_class(step.trace_path());
    assert_eq!(errors[0].0, "budget.exceeded");
    assert!(
        errors[0].1.contains("120"),
        "真实消耗写入拦截事件: {:?}",
        errors[0]
    );
}

#[test]
fn subprocess_backend_roundtrip_and_failure() {
    let dir = tempdir().unwrap();

    // 合法输出：包装对象 {proposal, tokens_used}
    let fixture = dir.path().join("backend-out.json");
    let wrapper = serde_json::json!({
        "proposal": proposal(&["host.demo.ok"]),
        "tokens_used": 7
    });
    std::fs::write(&fixture, serde_json::to_vec(&wrapper).unwrap()).unwrap();

    let mut step = ReasoningStep::open(
        dir.path().join("trace.jsonl"),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits::default()),
    )
    .unwrap();
    let backend = SubprocessJsonBackend::new(
        "sub-cat",
        "cat",
        vec![fixture.to_string_lossy().into_owned()],
    );
    let report = step.run(&snapshot(&["host.demo.ok"]), &backend).unwrap();
    assert_eq!(
        report.verdict,
        StepVerdict::Accepted,
        "{:?}",
        report.verdict
    );
    let resp = report.response.unwrap();
    assert_eq!(resp.tokens_used, 7);
    assert_eq!(report.budget.usage.tokens, 7);

    // 后端不存在 → BackendFailed，error(class=backend.error) 留痕
    let dir2 = tempdir().unwrap();
    let mut step2 = ReasoningStep::open(
        dir2.path().join("trace.jsonl"),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits::default()),
    )
    .unwrap();
    let missing =
        SubprocessJsonBackend::new("sub-missing", "dendro-definitely-missing-program", vec![]);
    let report = step2.run(&snapshot(&["host.demo.ok"]), &missing).unwrap();
    assert!(matches!(report.verdict, StepVerdict::BackendFailed(_)));
    assert_eq!(events_by_class(step2.trace_path())[0].0, "backend.error");

    // stdout 不是合法 CandidateProposal → InvalidOutput
    let dir3 = tempdir().unwrap();
    let junk = dir3.path().join("junk.json");
    std::fs::write(&junk, r#"{"not":"a-proposal"}"#).unwrap();
    let mut step3 = ReasoningStep::open(
        dir3.path().join("trace.jsonl"),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits::default()),
    )
    .unwrap();
    let junk_backend =
        SubprocessJsonBackend::new("sub-junk", "cat", vec![junk.to_string_lossy().into_owned()]);
    let report = step3
        .run(&snapshot(&["host.demo.ok"]), &junk_backend)
        .unwrap();
    assert!(matches!(report.verdict, StepVerdict::OutputInvalid(_)));
    assert_eq!(events_by_class(step3.trace_path())[0].0, "output.invalid");
}

// ---------------------------------------------------------------------------
// H.3 协议 v2：prompt_text 透传（propose_compiled 默认实现 / 子进程信封）
// ---------------------------------------------------------------------------

use std::cell::RefCell;

/// 记录 prompt_text 是否到达的最小后端（默认实现路径：只覆写 propose_compiled）。
struct RecordingBackend {
    inner: MockBackend,
    seen: RefCell<Option<Option<String>>>,
}

impl dendro_runtime::ComputeBackend for RecordingBackend {
    fn name(&self) -> &str {
        "recording"
    }
    fn propose(
        &self,
        snapshot: &WorkspaceSnapshot,
        abort: &AbortHandle,
    ) -> Result<dendro_runtime::ComputeResponse, dendro_runtime::ComputeError> {
        *self.seen.borrow_mut() = Some(None);
        self.inner.propose(snapshot, abort)
    }
    fn propose_compiled(
        &self,
        snapshot: &WorkspaceSnapshot,
        prompt_text: Option<&str>,
        abort: &AbortHandle,
    ) -> Result<dendro_runtime::ComputeResponse, dendro_runtime::ComputeError> {
        *self.seen.borrow_mut() = Some(prompt_text.map(str::to_string));
        self.inner.propose(snapshot, abort)
    }
}

#[test]
fn prompt_text_reaches_backend_via_run_with_prompt() {
    let dir = tempdir().unwrap();
    let backend = RecordingBackend {
        inner: MockBackend::new("mock-strong", proposal(&["host.demo.ok"])),
        seen: RefCell::new(None),
    };
    let mut step = ReasoningStep::open(
        dir.path().join("t1.jsonl"),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits::default()),
    )
    .unwrap();
    let report = step
        .run_with_prompt(
            &snapshot(&["host.demo.ok"]),
            &backend,
            None,
            Some("## 核心工具签名\n- tool.math.eval\n"),
        )
        .unwrap();
    assert_eq!(report.verdict, StepVerdict::Accepted);
    assert_eq!(
        backend.seen.borrow().as_ref().unwrap().as_deref(),
        Some("## 核心工具签名\n- tool.math.eval\n"),
        "prompt_text 必须原样到达 propose_compiled"
    );

    // 旧入口 run_with_vision / run → prompt=None（默认委托，行为不变）
    let backend2 = RecordingBackend {
        inner: MockBackend::new("mock-strong", proposal(&["host.demo.ok"])),
        seen: RefCell::new(None),
    };
    let mut step2 = ReasoningStep::open(
        dir.path().join("t2.jsonl"),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits::default()),
    )
    .unwrap();
    step2
        .run_with_vision(&snapshot(&["host.demo.ok"]), &backend2, None)
        .unwrap();
    assert!(
        backend2
            .seen
            .borrow()
            .as_ref()
            .unwrap()
            .as_deref()
            .is_none(),
        "run_with_vision 必须传 prompt=None"
    );
}

#[test]
fn subprocess_backend_sends_envelope_with_prompt_text() {
    let dir = tempdir().unwrap();
    // 回显后端：tokens_used = prompt_text 字符数（null → 0），证明信封字段真实到达 stdin
    let script = r#"
import json, sys
p = json.load(sys.stdin)
assert "snapshot" in p, "stdin 必须是 v2 信封"
prompt = p.get("prompt_text")
prop = {
    "proposal_summary": "envelope-ok",
    "premise_ids": [],
    "missing_slots": ["x"],
    "confidence": "low",
    "suggested_action": {"kind": "log_friction", "target": None, "detail": None},
}
print(json.dumps({"proposal": prop, "tokens_used": len(prompt) if prompt else 0}))
"#;
    let backend =
        SubprocessJsonBackend::new("sub-echo", "python3", vec!["-c".into(), script.into()]);
    let mut step = ReasoningStep::open(
        dir.path().join("t3.jsonl"),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits::default()),
    )
    .unwrap();
    let prompt = "PROMPT-标记-12345";
    let report = step
        .run_with_prompt(&snapshot(&[]), &backend, None, Some(prompt))
        .unwrap();
    assert_eq!(report.verdict, StepVerdict::Accepted);
    let resp = report.response.unwrap();
    assert_eq!(
        resp.tokens_used,
        prompt.chars().count() as u64,
        "prompt_text 必须经 stdin 信封原样到达子进程"
    );

    // propose()（无 prompt）→ 信封 prompt_text=null → 0
    let mut step2 = ReasoningStep::open(
        dir.path().join("t4.jsonl"),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits::default()),
    )
    .unwrap();
    let report2 = step2.run(&snapshot(&[]), &backend).unwrap();
    assert_eq!(report2.response.unwrap().tokens_used, 0);
}
