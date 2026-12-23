//! H.7 确定性上下文编译器测试（docs/03 v2.11）：P0 硬失败、依赖闭包整组进退、
//! pinned 硬保护、缓存友好物理顺序与跨轮前缀稳定、预算上限 + 防丢报告完整性、逐字节可复算。

use dendro_runtime::{
    estimate_tokens, CandidateSource, CandidateTool, CompileError, CompiledContext, ContextBudget,
    ContextCompileRequest, ContextCompiler, ContextFactInput, DropReason, SessionTurnSummary,
};

fn fact(
    id: &str,
    text: &str,
    verified: bool,
    pinned: bool,
    relevance: i32,
    deps: &[&str],
    note: Option<&str>,
) -> ContextFactInput {
    ContextFactInput {
        fact_id: id.into(),
        text: text.into(),
        verified,
        status_note: note.map(str::to_string),
        pinned,
        depends_on_facts: deps.iter().map(|s| s.to_string()).collect(),
        relevance_score: relevance,
        updated_at_ms: 1000,
    }
}

fn cand(id: &str, score: i32, executable: bool) -> CandidateTool {
    CandidateTool {
        tool_id: id.into(),
        summary: format!("{id} 的确定性摘要"),
        score,
        reasons: vec![],
        source: if executable {
            CandidateSource::Dispatch
        } else {
            CandidateSource::Registry
        },
        executable,
    }
}

fn turn(id: &str) -> SessionTurnSummary {
    SessionTurnSummary {
        turn_id: id.into(),
        intent_short: "重命名".into(),
        outcome: "完成".into(),
        digest_sha256: None,
    }
}

fn budget(max_input: usize) -> ContextBudget {
    ContextBudget {
        max_input_tokens: max_input,
        max_facts: 20,
        max_tools: 20,
        max_recent_turns: 20,
    }
}

fn request(facts: Vec<ContextFactInput>) -> ContextCompileRequest {
    ContextCompileRequest {
        system_contract: "你是年轮运行时，只引用已核验事实。".into(),
        output_schema_hint: "返回 JSON：{proposal, premise_ids}".into(),
        core_tool_signatures: vec![
            "tool.text.sha256(input)".into(),
            "tool.math.eval(input)".into(),
        ],
        user_input: "把下载目录里的照片按日期重命名".into(),
        facts,
        candidates: vec![],
        policy_rules: vec![],
        recent_turns: vec![],
        budget: budget(4000),
    }
}

// ---------------------------------------------------------------------------
// 场景 1：P0 超预算硬失败（绝不静默截断）
// ---------------------------------------------------------------------------

#[test]
fn p0_over_budget_fails_hard_without_truncation() {
    let mut req = request(vec![]);
    req.budget.max_input_tokens = 30; // 连契约头都装不下
    let err = ContextCompiler::compile(&req).unwrap_err();
    match &err {
        CompileError::P0ExceedsBudget { required, limit } => {
            assert!(*required > *limit, "{required} > {limit}");
        }
    }
    assert!(err.to_string().contains("拒绝静默截断"));
}

// ---------------------------------------------------------------------------
// 场景 2：依赖闭包整组进退（不留结论裁前提）
// ---------------------------------------------------------------------------

#[test]
fn dependency_closure_enters_and_exits_as_a_group() {
    // a 未验证 → b（依赖 a）绝不单独入选
    let req = request(vec![
        fact("fact.a", "宿主有批量重命名命令", false, false, 9, &[], None),
        fact(
            "fact.b",
            "重命名结果可按 sha256 校验",
            true,
            false,
            8,
            &["fact.a"],
            None,
        ),
    ]);
    let out = ContextCompiler::compile(&req).unwrap();
    assert!(out.included_fact_ids.is_empty(), "{out:?}");
    let reasons: Vec<(&str, DropReason)> = out
        .dropped_report
        .entries
        .iter()
        .map(|e| (e.id.as_str(), e.reason))
        .collect();
    assert_eq!(
        reasons,
        vec![
            ("fact.a", DropReason::Unverified),
            ("fact.b", DropReason::MissingDependency),
        ]
    );

    // 两者均验证且预算充足 → 同时入选（id 升序）
    let req2 = request(vec![
        fact("fact.a", "宿主有批量重命名命令", true, false, 9, &[], None),
        fact(
            "fact.b",
            "重命名结果可按 sha256 校验",
            true,
            false,
            8,
            &["fact.a"],
            None,
        ),
    ]);
    let out2 = ContextCompiler::compile(&req2).unwrap();
    assert_eq!(out2.included_fact_ids, vec!["fact.a", "fact.b"]);
    assert!(out2.dropped_report.entries.is_empty());
}

// ---------------------------------------------------------------------------
// 场景 3：pinned 硬保护优先于高相关普通事实
// ---------------------------------------------------------------------------

#[test]
fn pinned_fact_wins_over_higher_relevance_normal_fact() {
    let long = "x".repeat(400);
    // 预算恰好只容 P0 + pinned，装不下 400 字的普通高分事实
    let mut req = request(vec![
        fact(
            "fact.pin",
            "关键前提：目标目录白名单",
            true,
            true,
            1,
            &[],
            None,
        ),
        fact("fact.hot", &long, true, false, 99, &[], None),
    ]);
    req.budget.max_input_tokens = 220;
    let out = ContextCompiler::compile(&req).unwrap();
    assert!(
        out.included_fact_ids.contains(&"fact.pin".to_string()),
        "{out:?}"
    );
    assert!(!out.included_fact_ids.contains(&"fact.hot".to_string()));
    assert!(out
        .dropped_report
        .entries
        .iter()
        .any(|e| e.id == "fact.hot" && e.reason == DropReason::BudgetExceeded));
    // pinned 不占 max_facts 名额：quota=1 时 pinned 仍进
    let mut req2 = request(vec![
        fact("fact.pin", "关键前提", true, true, 1, &[], None),
        fact("fact.other", "普通事实", true, false, 50, &[], None),
    ]);
    req2.budget = ContextBudget {
        max_facts: 1,
        ..budget(4000)
    };
    let out2 = ContextCompiler::compile(&req2).unwrap();
    assert_eq!(out2.included_fact_ids, vec!["fact.other", "fact.pin"]);
}

// ---------------------------------------------------------------------------
// 场景 4：缓存友好物理顺序 + 仅改 user_input 时前缀逐字节稳定
// ---------------------------------------------------------------------------

#[test]
fn physical_layout_is_cache_friendly_and_prefix_stable() {
    let mut req = request(vec![
        fact("fact.z", "zeta", true, false, 5, &[], None),
        fact("fact.a", "alpha", true, false, 9, &[], None),
    ]);
    req.core_tool_signatures
        .push("tool.time.diff(from,to)".into());
    req.candidates = vec![cand("cli.rg", 40, true), cand("cli.fd", 30, false)];
    req.recent_turns = vec![turn("turn-1"), turn("turn-2")];
    let out = ContextCompiler::compile(&req).unwrap();
    let t = &out.prompt_text;

    let order = [
        "## 系统契约",
        "## 输出结构约束",
        "## 核心工具签名",
        "## 已核验事实",
        "## 候选工具",
        "## 近期轮次摘要",
        "## 本轮用户输入",
    ];
    let mut last = 0usize;
    for head in order {
        let at = t.find(head).unwrap_or_else(|| panic!("缺区块 {head}"));
        assert!(at >= last, "区块顺序错乱: {head}");
        last = at;
    }
    // Static Prefix：签名按字典序
    let sig_block = &t[t.find("## 核心工具签名").unwrap()..t.find("## 已核验事实").unwrap()];
    let math = sig_block.find("tool.math.eval").unwrap();
    let diff = sig_block.find("tool.time.diff").unwrap();
    let sha = sig_block.find("tool.text.sha256").unwrap();
    assert!(math < sha && sha < diff, "签名字典序: {sig_block}");
    // Semi-Static：事实按 fact_id 升序
    let alpha = t.find("[fact.a] alpha").unwrap();
    let zeta = t.find("[fact.z] zeta").unwrap();
    assert!(alpha < zeta);
    // Dynamic Tail：user_input 在最尾
    assert!(t.ends_with("把下载目录里的照片按日期重命名\n"));
    // 轮次时间正序
    assert!(t.find("turn-1").unwrap() < t.find("turn-2").unwrap());

    // 仅替换 user_input → Static + Semi-Static 前缀逐字节不变
    let mut req2 = req.clone();
    req2.user_input = "换一个完全不同的任务描述".into();
    let out2 = ContextCompiler::compile(&req2).unwrap();
    let cut = out.prompt_text.find("## 候选工具").unwrap();
    assert_eq!(
        &out.prompt_text[..cut],
        &out2.prompt_text[..out2.prompt_text.find("## 候选工具").unwrap()],
        "静态+半静态前缀必须逐字节一致"
    );
    assert!(out2.prompt_text.ends_with("换一个完全不同的任务描述\n"));
}

// ---------------------------------------------------------------------------
// 场景 5：预算硬上限、P1>P2>P3 优先序与 dropped_report 完整性
// ---------------------------------------------------------------------------

#[test]
fn budget_cap_respects_priority_and_reports_every_drop() {
    let mut req = request(vec![
        fact("fact.p", "钉住的先决事实", true, true, 0, &[], None),
        fact("fact.g", "高相关事实", true, false, 9, &[], None),
        fact(
            "fact.s",
            "陈旧事实 已 stale",
            true,
            false,
            9,
            &[],
            Some("probe stale"),
        ),
        fact("fact.u", "未核验", false, false, 9, &[], None),
    ]);
    req.candidates = vec![
        cand("cli.exec", 50, true),
        cand("cli.reg", 40, false),
        cand("cli.zero", 0, true),
    ];
    req.recent_turns = (1..=5).map(|i| turn(&format!("turn-{i}"))).collect();
    req.budget = ContextBudget {
        max_input_tokens: 400,
        max_facts: 20,
        max_tools: 20,
        max_recent_turns: 3,
    };

    let out = ContextCompiler::compile(&req).unwrap();
    // 硬上限不变量
    assert!(out.estimated_tokens <= 400, "{}", out.estimated_tokens);
    // P1 保住：可核验事实全进；stale / 未核验被显式记弃
    assert_eq!(out.included_fact_ids, ["fact.g", "fact.p"]);
    let by_id: std::collections::BTreeMap<&str, DropReason> = out
        .dropped_report
        .entries
        .iter()
        .map(|e| (e.id.as_str(), e.reason))
        .collect();
    assert_eq!(by_id["fact.s"], DropReason::StaleOrSuspect);
    assert_eq!(by_id["fact.u"], DropReason::Unverified);
    assert_eq!(by_id["cli.zero"], DropReason::ZeroRelevance);
    // P2 排序：executable 优先（都进了预算则保序）
    if !out.included_tool_ids.is_empty() {
        assert_eq!(out.included_tool_ids[0], "cli.exec");
    }
    // P3 名额 3：最新 3 轮入选，最旧 2 轮 LimitExceeded
    assert_eq!(out.included_turn_ids, ["turn-3", "turn-4", "turn-5"]);
    assert_eq!(by_id["turn-1"], DropReason::LimitExceeded);
    assert_eq!(by_id["turn-2"], DropReason::LimitExceeded);
    // 防丢完整性：每个未入选输入 id 都能在 dropped_report 找到，且计数一致
    let counts = &out.dropped_report.counts_by_layer;
    assert_eq!(
        counts.values().sum::<usize>(),
        out.dropped_report.entries.len()
    );
    for e in &out.dropped_report.entries {
        assert!(counts.get(&e.layer).copied().unwrap_or(0) > 0, "{e:?}");
    }
    let all_in: usize =
        out.included_fact_ids.len() + out.included_tool_ids.len() + out.included_turn_ids.len();
    let all_dropped = out.dropped_report.entries.len();
    let all_input = 4 + 3 + 5; // 提交时要求全量对账：无静默丢失
    assert_eq!(all_in + all_dropped, all_input, "{out:?}");
}

// ---------------------------------------------------------------------------
// 场景 6：逐字节可复算 + 循环依赖不死循环
// ---------------------------------------------------------------------------

#[test]
fn compile_is_deterministic_and_survives_dependency_cycles() {
    let mut req = request(vec![
        fact("fact.x", "x 依赖 y", true, false, 7, &["fact.y"], None),
        fact("fact.y", "y 依赖 x", true, false, 6, &["fact.x"], None),
    ]);
    req.candidates = vec![cand("b.tool", 20, false), cand("a.tool", 20, true)];
    req.recent_turns = vec![turn("t1"), turn("t2")];

    let a = ContextCompiler::compile(&req).unwrap();
    let b = ContextCompiler::compile(&req).unwrap();
    fn snap(c: &CompiledContext) -> String {
        format!(
            "{}|{}|{:?}|{:?}|{:?}|{:?}",
            c.prompt_text,
            c.estimated_tokens,
            c.included_fact_ids,
            c.included_tool_ids,
            c.included_turn_ids,
            c.dropped_report
                .entries
                .iter()
                .map(|e| (e.layer.clone(), e.id.clone(), e.reason.as_str()))
                .collect::<Vec<_>>()
        )
    }
    assert_eq!(snap(&a), snap(&b), "同输入必逐字节一致");
    // 循环依赖折叠为一组整组进退（预算充足 → 双双入选）
    assert_eq!(a.included_fact_ids, ["fact.x", "fact.y"]);

    // 输入乱序不影响输出（确定性重排）
    req.facts.reverse();
    req.candidates.reverse();
    let c = ContextCompiler::compile(&req).unwrap();
    assert_eq!(snap(&a), snap(&c));

    // 估算口径自身：ASCII 4 字折 1、CJK 每字 2
    assert_eq!(estimate_tokens("abcd"), 1);
    assert_eq!(estimate_tokens("abcde"), 2, "ceil(5/4)");
    assert_eq!(estimate_tokens("年轮"), 4);
    assert_eq!(estimate_tokens(""), 0);
}

// ---------------------------------------------------------------------------
// H.7 闸门接线：CompiledContext::allowlist() → ReasoningStep 幻觉闸门 /
// dispatch_from_proposal 执行闸门（偷渡前提拦截、越权工具拦截、双命中放行）
// ---------------------------------------------------------------------------

use chrono::Utc;
use dendro_proto::{CandidateProposal, Confidence, SuggestedAction, WorkspaceSnapshot};
use dendro_runtime::abort::AbortHandle;
use dendro_runtime::budget::{BudgetGuard, BudgetLimits};
use dendro_runtime::compute::MockBackend;
use dendro_runtime::finder::{dispatch_from_proposal, dispatch_from_proposal_with_vision};
use dendro_runtime::step::{ReasoningStep, StepVerdict};
use dendro_runtime::{DispatchStatus, ToolDispatch, TraceSink};
use dendro_store::TraceStore;
use tempfile::tempdir;

fn snapshot_with(grounded: &[&str]) -> WorkspaceSnapshot {
    WorkspaceSnapshot {
        trace_id: "trace-vision".into(),
        current_goal: "验证本轮视野白名单闸门".into(),
        active_constraints: vec!["A3 不外发".into()],
        grounded_facts: grounded.iter().map(|s| s.to_string()).collect(),
        recent_anomalies: vec![],
        token_budget: 4096,
        created_at: Utc::now(),
    }
}

fn l4_proposal(premises: &[&str]) -> CandidateProposal {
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

fn tool_call_proposal(target: &str, detail: &str) -> CandidateProposal {
    CandidateProposal {
        proposal_summary: "用确定性工具完成本轮计算".into(),
        premise_ids: vec![],
        missing_slots: vec![],
        confidence: Confidence::Medium,
        suggested_action: SuggestedAction {
            kind: "tool_call".into(),
            target: Some(target.into()),
            detail: Some(detail.into()),
        },
    }
}

fn error_classes(trace_path: &std::path::Path) -> Vec<(String, String)> {
    TraceStore::open(trace_path)
        .unwrap()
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

fn open_step(dir: &std::path::Path, name: &str) -> ReasoningStep {
    ReasoningStep::open(
        dir.join(format!("{name}.jsonl")),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits::default()),
    )
    .unwrap()
}

#[test]
fn smuggled_premise_outside_round_vision_is_blocked_as_hallucination() {
    let dir = tempdir().unwrap();
    // fact.b 未核验 → 编译时被拒入本轮视野（但仍在快照 grounded_facts 里）
    let req = request(vec![
        fact("fact.a", "已核验前提", true, false, 9, &[], None),
        fact("fact.b", "未核验前提", false, false, 8, &[], None),
    ]);
    let ctx = ContextCompiler::compile(&req).unwrap();
    assert_eq!(ctx.included_fact_ids, ["fact.a"]);
    let allow = ctx.allowlist();
    assert!(allow.contains_fact("fact.a") && !allow.contains_fact("fact.b"));

    let snapshot = snapshot_with(&["fact.a", "fact.b"]);
    let backend = MockBackend::new("mock-smuggle", l4_proposal(&["fact.a", "fact.b"]));
    let mut step = open_step(dir.path(), "smuggle");
    let report = step
        .run_with_vision(&snapshot, &backend, Some(&allow))
        .unwrap();
    match &report.verdict {
        StepVerdict::OutputHallucinated(detail) => {
            assert!(detail.contains("fact.b"), "{detail}");
            assert!(detail.contains("未入本轮视野"), "{detail}");
        }
        other => panic!("偷渡前提应拒为 OutputHallucinated，实际 {other:?}"),
    }
    assert!(report.response.is_none(), "被拒输出不得入报告");
    let errors = error_classes(step.trace_path());
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].0, "output.hallucinated_premise");
    assert!(errors[0].1.contains("fact.b"), "{errors:?}");

    // 对照：同一提案不带视野（run()）→ grounded_facts 口径下放行
    let backend2 = MockBackend::new("mock-smuggle", l4_proposal(&["fact.a", "fact.b"]));
    let mut step2 = open_step(dir.path(), "smuggle-novision");
    let report2 = step2.run(&snapshot, &backend2).unwrap();
    assert_eq!(report2.verdict, StepVerdict::Accepted);
}

#[test]
fn tool_outside_round_vision_is_rejected_before_permission_gate() {
    let dir = tempdir().unwrap();
    // 本轮编译没有任何候选工具 → 视野工具白名单为空
    let req = request(vec![]);
    let ctx = ContextCompiler::compile(&req).unwrap();
    let allow = ctx.allowlist();
    assert!(!allow.contains_tool("tool.text.sha256"));

    let mut dispatch = ToolDispatch::with_builtins(); // sha256 在编译期白名单内
    let proposal = tool_call_proposal("tool.text.sha256", r#"{"input":"dendro"}"#);

    let mut sink = TraceSink::open(dir.path().join("vision-deny.jsonl"), "vision-gate").unwrap();
    let outcome =
        dispatch_from_proposal_with_vision(&proposal, &mut dispatch, Some(&mut sink), Some(&allow));
    assert_eq!(outcome.status, DispatchStatus::Rejected);
    assert!(outcome.result.is_none(), "越界工具 handler 不得执行");
    assert_eq!(outcome.tool_id.as_deref(), Some("tool.text.sha256"));
    let reason = outcome.reject_reason.unwrap();
    assert!(reason.contains("未入本轮视野"), "{reason}");
    // 留痕：恰好一条 error(tool.out_of_vision)；无 step.act、无 friction（工具并未缺失）
    let tags = tag_counts(sink.path());
    assert_eq!(tags, vec![("error".to_string(), 1)], "{tags:?}");
    let errors = error_classes(sink.path());
    assert_eq!(errors[0].0, "tool.out_of_vision");

    // 对照：不带视野 → resolve_dispatch_permission 通过并真实执行
    let outcome2 = dispatch_from_proposal(&proposal, &mut dispatch, None);
    assert_eq!(outcome2.status, DispatchStatus::Executed);
    assert!(outcome2.result.unwrap().ok);
}

#[test]
fn fact_and_tool_both_in_vision_pass_both_gates() {
    let dir = tempdir().unwrap();
    let mut req = request(vec![fact(
        "fact.a",
        "已核验前提",
        true,
        false,
        9,
        &[],
        None,
    )]);
    req.candidates = vec![cand("tool.text.sha256", 30, true)];
    let ctx = ContextCompiler::compile(&req).unwrap();
    let allow = ctx.allowlist();
    assert!(allow.contains_fact("fact.a"));
    assert!(allow.contains_tool("tool.text.sha256"));

    // H.3 侧：前提全在视野内 → Accepted
    let backend = MockBackend::new("mock-ok", l4_proposal(&["fact.a"]));
    let mut step = open_step(dir.path(), "vision-ok");
    let report = step
        .run_with_vision(&snapshot_with(&["fact.a"]), &backend, Some(&allow))
        .unwrap();
    assert_eq!(report.verdict, StepVerdict::Accepted);
    assert_eq!(
        tag_counts(step.trace_path()),
        vec![("idea.logged".to_string(), 1)]
    );

    // H.6.1 侧：工具在视野内 → 真实执行并留 step.act
    let mut dispatch = ToolDispatch::with_builtins();
    let mut sink =
        TraceSink::open(dir.path().join("vision-ok-dispatch.jsonl"), "vision-ok").unwrap();
    let outcome = dispatch_from_proposal_with_vision(
        &tool_call_proposal("tool.text.sha256", r#"{"input":"dendro"}"#),
        &mut dispatch,
        Some(&mut sink),
        Some(&allow),
    );
    assert_eq!(outcome.status, DispatchStatus::Executed);
    let result = outcome.result.unwrap();
    assert!(result.ok, "{}", result.output);
    assert_eq!(result.output.len(), 64, "sha256 hex 输出");
    assert_eq!(tag_counts(sink.path()), vec![("step.act".to_string(), 1)]);
}
