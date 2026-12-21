//! 提案落库与人工审批闭环测试（docs/03 H.5）：
//! Accepted 落库 / 拦截隔离、批准闭环幂等、驳回闭环且原提案不可变、一提案一裁决冲突保护。

use dendro_proto::{
    CandidateProposal, Confidence, DecisionOutcome, ProposalStatus, SuggestedAction,
};
use dendro_runtime::budget::{BudgetGuard, BudgetLimits};
use dendro_runtime::compute::MockBackend;
use dendro_runtime::friction::WorkspaceBuilder;
use dendro_runtime::{
    parse_friction_lines, AbortHandle, LedgerOutcome, ProposalLedger, ReasoningStep, Reviewer,
};
use dendro_store::{FactStore, ProposalStore};
use tempfile::{tempdir, TempDir};

fn candidate(summary: &str, premise_ids: Vec<String>) -> CandidateProposal {
    CandidateProposal {
        proposal_summary: summary.into(),
        premise_ids,
        missing_slots: vec!["目标工具状态".into()],
        confidence: Confidence::Low,
        suggested_action: SuggestedAction {
            kind: "log_friction".into(),
            target: None,
            detail: None,
        },
    }
}

/// 摄入一条摩擦 → L4 Accepted → 落库提案；返回 (工作目录, proposal_id)。
fn accepted_proposal(line: &str, cand: CandidateProposal) -> (TempDir, String) {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let record = &parse_friction_lines(line)[0];
    let facts = FactStore::open(root.join("facts")).unwrap();
    let snapshot = WorkspaceBuilder::build(record, &facts, 1024).unwrap();
    let backend = MockBackend::new("mock", cand.clone());
    let mut step = ReasoningStep::open(
        root.join("trace.jsonl"),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits::default()),
    )
    .unwrap();
    let report = step.run(&snapshot, &backend).unwrap();
    assert!(report.verdict.accepted(), "{:?}", report.verdict);
    let resp = report.response.clone().expect("Accepted 必带响应");
    let mut ledger = ProposalLedger::open(root).unwrap();
    let outcome = ledger
        .record_accepted(&resp.proposal, &snapshot.trace_id, &report.trace_event_ids)
        .unwrap();
    let id = match outcome {
        LedgerOutcome::Stored(id) => id,
        other => panic!("首次落库必须 Stored，实际 {other:?}"),
    };
    (dir, id)
}

#[test]
fn accepted_lands_in_store_and_blocked_never_does() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let facts = FactStore::open(root.join("facts")).unwrap();
    let mut step = ReasoningStep::open(
        root.join("trace.jsonl"),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits::default()),
    )
    .unwrap();
    let mut ledger = ProposalLedger::open(root).unwrap();

    // ① 正常候选：Accepted → 落库 Stored
    let snap_ok = WorkspaceBuilder::build(
        &parse_friction_lines("[git] error: fetch failed timeout")[0],
        &facts,
        1024,
    )
    .unwrap();
    let backend_ok = MockBackend::new("mock", candidate("修复 git 超时通道", vec![]));
    let report = step.run(&snap_ok, &backend_ok).unwrap();
    assert!(report.verdict.accepted());
    let resp = report.response.clone().unwrap();
    let outcome = ledger
        .record_accepted(&resp.proposal, &snap_ok.trace_id, &report.trace_event_ids)
        .unwrap();
    let pid = match outcome {
        LedgerOutcome::Stored(id) => id,
        other => panic!("{other:?}"),
    };
    assert!(pid.starts_with("prop-"), "{pid}");

    // ② 幻觉前提候选：OutputHallucinated → 无响应可落库，提案库保持 1 条
    let snap_bad = WorkspaceBuilder::build(
        &parse_friction_lines("[curl] error: connection refused while retrying")[0],
        &facts,
        1024,
    )
    .unwrap();
    let backend_bad = MockBackend::new(
        "mock",
        candidate("引用不存在的前提", vec!["fact-does-not-exist".into()]),
    );
    let report2 = step.run(&snap_bad, &backend_bad).unwrap();
    assert!(
        matches!(
            report2.verdict,
            dendro_runtime::StepVerdict::OutputHallucinated(_)
        ),
        "{:?}",
        report2.verdict
    );
    assert!(
        report2.response.is_none(),
        "被拦截输出严禁进入下游（StepReport 已不携带响应）"
    );

    let store = ProposalStore::open(root.join("proposals").join("proposals.jsonl")).unwrap();
    assert_eq!(
        store.proposal_ids(),
        vec![pid.clone()],
        "幻觉输出不得出现在提案库"
    );
    assert_eq!(store.status(&pid).unwrap(), ProposalStatus::Draft);
    let reopen = ProposalLedger::open(root).unwrap();
    assert_eq!(reopen.store().proposal_ids().len(), 1);
}

#[test]
fn approve_closed_loop_is_idempotent_on_reopen() {
    let (dir, pid) = accepted_proposal(
        "[make] error: build failed after target missing",
        candidate("补充构建目标缺失的定位原语", vec![]),
    );
    let root = dir.path();

    let mut reviewer = Reviewer::open(root).unwrap();
    let pending = reviewer.pending();
    assert_eq!(pending.len(), 1);
    let item = &pending[0];
    assert_eq!(item.proposal_id, pid);
    assert_eq!(item.status, ProposalStatus::Draft);
    assert_eq!(item.summary, "补充构建目标缺失的定位原语");
    assert_eq!(item.missing_slots, vec!["目标工具状态".to_string()]);
    assert_eq!(item.confidence, "low");
    assert_eq!(item.action_kind, "log_friction");
    assert!(item.premise_ids.is_empty());

    let rec = reviewer.decide(&pid, true, None, "tester").unwrap();
    assert_eq!(rec.outcome, DecisionOutcome::Applied);
    assert!(rec.gates.all_recorded() && rec.gates.all_passed());
    assert_eq!(rec.approver, "tester");
    let t = &rec.target;
    assert_eq!(t.version_before.as_deref(), Some("draft"));
    assert_eq!(t.version_after.as_deref(), Some("approved"));

    // 再次打开：幂等——已裁决提案不再出现在待审列表，记录不翻倍
    let reopened = Reviewer::open(root).unwrap();
    assert!(reopened.pending().is_empty(), "待审列表必须清空");
    assert_eq!(reopened.decisions().len(), 1);
    assert_eq!(
        reopened.proposals().status(&pid).unwrap(),
        ProposalStatus::Approved
    );

    // trace 留痕：proposal(approved) + decision.recorded
    let raw = std::fs::read_to_string(root.join("trace.jsonl")).unwrap();
    assert!(raw.contains("\"decision.recorded\""), "{raw}");
    assert_eq!(raw.matches("\"proposal\"").count(), 2); // created + approved
}

#[test]
fn reject_closed_loop_keeps_proposal_immutable() {
    let (dir, pid) = accepted_proposal(
        "[rsync] error: connection reset by peer mid transfer",
        candidate("为 rsync 通道增加重试原语", vec![]),
    );
    let root = dir.path();
    let proposals_file = root.join("proposals").join("proposals.jsonl");
    let before = std::fs::read_to_string(&proposals_file).unwrap();
    let put_line = before.lines().next().unwrap().to_string();

    let mut reviewer = Reviewer::open(root).unwrap();
    let rec = reviewer
        .decide(&pid, false, Some("证据不足，暂不批准"), "tester")
        .unwrap();
    assert_eq!(rec.outcome, DecisionOutcome::Rejected);
    assert!(rec.gates.constitutional.is_some(), "违宪门必录");
    assert_eq!(
        rec.gates.risk.as_ref().unwrap().detail.as_deref(),
        Some("证据不足，暂不批准")
    );
    assert!(!rec.gates.risk.as_ref().unwrap().pass);

    // 原提案 put 记录逐字节不变（journal 只追加 transition 行）
    let after = std::fs::read_to_string(&proposals_file).unwrap();
    assert_eq!(after.lines().next().unwrap(), put_line, "提案记录不可变");
    assert!(after.lines().count() > before.lines().count());
    let wrapper: serde_json::Value = serde_json::from_str(&put_line).unwrap();
    let restored: dendro_proto::Proposal =
        serde_json::from_value(wrapper["proposal"].clone()).unwrap();
    assert!(restored.validate().is_empty(), "{:?}", restored.validate());
    assert_eq!(
        restored,
        reviewer.proposals().latest(&pid).unwrap().proposal
    );

    let reopened = Reviewer::open(root).unwrap();
    assert!(reopened.pending().is_empty());
    assert_eq!(reopened.decisions().len(), 1);
}

#[test]
fn one_decision_per_proposal_conflicts_explicitly() {
    let (dir, pid) = accepted_proposal(
        "[docker] error: daemon socket connection refused",
        candidate("检查容器通道可用性", vec![]),
    );
    let root = dir.path();
    let mut reviewer = Reviewer::open(root).unwrap();
    reviewer.decide(&pid, true, None, "tester").unwrap();

    // 同提案二次裁决：显式拒绝（decision_id 确定性 + 提案级守卫双保险）
    let err = reviewer
        .decide(&pid, false, Some("试图翻案"), "tester")
        .unwrap_err();
    assert!(
        matches!(err, dendro_store::StoreError::Conflict(_)),
        "必须 Conflict，实际 {err:?}"
    );
    assert_eq!(reviewer.decisions().len(), 1, "不可变裁决不得翻倍");

    // 换 decision_id 绕开提案级守卫的企图：Reviewer 仍按 proposal_id 拦截
    let err2 = reviewer
        .decide(&pid, true, Some("换个 id 再来"), "tester")
        .unwrap_err();
    assert!(matches!(err2, dendro_store::StoreError::Conflict(_)));
    assert_eq!(reviewer.decisions().len(), 1);

    // 冲突拒绝后落盘内容不变
    let raw = std::fs::read_to_string(root.join("decisions").join("decisions.jsonl")).unwrap();
    assert_eq!(raw.lines().count(), 1);
}
