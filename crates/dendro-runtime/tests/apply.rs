//! H.14 应用管道离线测试（docs/03 v2.24）：准入白名单 fail-closed、P4 挂起与
//! 小样本不挂起、H.5 回滚撤销、编译器注入块字节稳定 + 整条预算进退、
//! run 接线（gate.checked policy.injected 留痕）与 `--no-apply` 关闭。

use std::path::Path;

use chrono::{TimeZone, Utc};
use dendro_proto::{
    CandidateProposal, Confidence, EventKind, FrictionDetectedData, FrictionType,
    ProposalEventData, ProposalStage, StepActData, StepStatus, SuggestedAction,
};
use dendro_runtime::apply::{active_policy_rules, injectable_rules, REGRESSION_MIN_CALLS};
use dendro_runtime::context::{
    ContextBudget, ContextCompileRequest, ContextCompiler, PolicyRuleInput,
};
use dendro_runtime::run::{run_once, RunOptions};
use dendro_runtime::{MockBackend, TraceSink};
use serde_json::json;
use tempfile::tempdir;

fn step_act(step_id: &str, capability: &str) -> EventKind {
    EventKind::StepAct(StepActData {
        step_id: step_id.into(),
        capability: capability.into(),
        channel: "qoder".into(),
        action: capability.into(),
        params_redacted: None,
        state_hash_before: None,
        state_hash_after: None,
        status: StepStatus::Ok,
        verify: None,
        duration_ms: 1,
        tokens_est: None,
        retry: 0,
    })
}

fn friction(wanted: &str, code: &str) -> EventKind {
    EventKind::FrictionDetected(FrictionDetectedData {
        friction_type: FrictionType::ManualWorkaround,
        wanted: wanted.into(),
        workaround_cost: None,
        frequency: None,
        feasible_path: Some(format!("Qoder 会话审计回流（{code}）：沉淀确定性替代能力")),
        tier_feasible: None,
        step_id: None,
    })
}

/// H.14 完整形状的摩擦提案 put 记录（含 operator 与 diff.candidate）。
fn put(pid: &str, tool: &str, code: &str, operator: &str, kind: &str, detail: &str) -> String {
    json!({
        "op": "put",
        "proposal": {
            "proposal_id": pid,
            "operator": operator,
            "evidence": { "summary": format!("高频摩擦：{tool} × {code}（{pid}）") },
            "diff": {
                "tool_name": tool,
                "error_code": code,
                "status": "pending_review",
                "candidate": {
                    "suggested_action": { "kind": kind, "detail": detail }
                }
            },
            "approval": { "required": "human", "decision": null }
        }
    })
    .to_string()
}

fn approved_event(sink: &mut TraceSink, pid: &str, ts: chrono::DateTime<Utc>) {
    sink.append_at(
        pid,
        "proposal",
        ts,
        EventKind::Proposal(ProposalEventData {
            proposal_id: pid.into(),
            target_ref: format!("policy:{pid}"),
            stage: Some(ProposalStage::Approved),
            detail: None,
        }),
    )
    .unwrap();
}

fn write_journal(root: &Path, lines: &[String]) {
    std::fs::create_dir_all(root.join("proposals")).unwrap();
    std::fs::write(
        root.join("proposals").join("proposals.jsonl"),
        format!("{}\n", lines.join("\n")),
    )
    .unwrap();
}

// ---------------------------------------------------------------------------
// 1) 准入白名单 fail-closed
// ---------------------------------------------------------------------------

#[test]
fn admission_is_fail_closed_and_non_fric_is_ignored() {
    let dir = tempdir().unwrap();
    let t1 = Utc.with_ymd_and_hms(2026, 1, 2, 0, 0, 0).unwrap();
    let mut sink = TraceSink::open(dir.path().join("trace.jsonl"), "apply-admit").unwrap();
    write_journal(
        dir.path(),
        &[
            put(
                "prop-fric-a0000001",
                "Bash",
                "QODER_NONZERO_EXIT",
                "policy_update",
                "policy.precheck.add",
                "执行前先 ls 确认目标路径存在",
            ),
            put(
                "prop-fric-b0000002",
                "Bash",
                "QODER_NONZERO_EXIT",
                "policy_update",
                "capability.add",
                "动作类型不合格",
            ),
            put(
                "prop-fric-c0000003",
                "Edit",
                "QODER_TOOL_ERROR",
                "capability_create",
                "policy.precheck.add",
                "operator 不合格",
            ),
            put(
                "prop-fric-d0000004",
                "Edit",
                "QODER_TOOL_ERROR",
                "policy_update",
                "policy.precheck.add",
                "无批准锚点（草稿）",
            ),
            put(
                "prop-man-00000005",
                "Bash",
                "QODER_NONZERO_EXIT",
                "policy_update",
                "policy.precheck.add",
                "非 prop-fric 前缀，整个不进管道",
            ),
        ],
    );
    for pid in [
        "prop-fric-a0000001",
        "prop-fric-b0000002",
        "prop-fric-c0000003",
        "prop-man-00000005",
    ] {
        approved_event(&mut sink, pid, t1);
    }
    drop(sink);

    let proj = active_policy_rules(dir.path()).unwrap();
    assert_eq!(
        proj.rules
            .iter()
            .map(|r| r.proposal_id.as_str())
            .collect::<Vec<_>>(),
        vec!["prop-fric-a0000001"],
        "只有四条件全合格的提案成为规则"
    );
    assert_eq!(proj.rules[0].status, "active");
    assert_eq!(proj.rules[0].tool, "Bash");
    assert_eq!(proj.rules[0].action_kind, "policy.precheck.add");
    let ne: Vec<(&str, &str)> = proj
        .not_eligible
        .iter()
        .map(|n| (n.proposal_id.as_str(), n.reason.as_str()))
        .collect();
    assert_eq!(ne.len(), 2, "{ne:?}");
    assert!(
        ne[0].0 == "prop-fric-b0000002" && ne[0].1.contains("kind"),
        "{ne:?}"
    );
    assert!(
        ne[1].0 == "prop-fric-c0000003" && ne[1].1.contains("operator"),
        "{ne:?}"
    );

    let inputs = injectable_rules(dir.path());
    assert_eq!(inputs.len(), 1);
    assert_eq!(inputs[0].proposal_id, "prop-fric-a0000001");
}

// ---------------------------------------------------------------------------
// 2) P4 挂起（含小样本不挂起）与 H.5 人工回滚撤销
// ---------------------------------------------------------------------------

#[test]
fn p4_suspends_measured_regression_only() {
    let dir = tempdir().unwrap();
    let t0 = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let t1 = Utc.with_ymd_and_hms(2026, 1, 2, 0, 0, 0).unwrap();
    let t2 = Utc.with_ymd_and_hms(2026, 1, 3, 0, 0, 0).unwrap();
    write_journal(
        dir.path(),
        &[
            put(
                "prop-fric-a0000001",
                "Bash",
                "QODER_NONZERO_EXIT",
                "policy_update",
                "policy.precheck.add",
                "大样本实测回归 → 挂起",
            ),
            put(
                "prop-fric-f0000006",
                "Edit",
                "QODER_TOOL_ERROR",
                "policy_update",
                "policy.precheck.add",
                "小样本回归 → 不挂起只披露",
            ),
            put(
                "prop-fric-e0000007",
                "Bash",
                "QODER_NONZERO_EXIT",
                "policy_update",
                "policy.precheck.add",
                "H.5 人工回滚 → 撤销",
            ),
        ],
    );
    let mut sink = TraceSink::open(dir.path().join("trace.jsonl"), "apply-suspend").unwrap();
    // Bash 目标：基线 100 ok + 1 摩擦（1%）；观察期 36 调用 6 摩擦（16.7%）→ regressed 且 n≥30
    for n in 0..100 {
        sink.append_at(
            &format!("bb{n}"),
            "step.act",
            t0,
            step_act(&format!("b{n}"), "Bash"),
        )
        .unwrap();
    }
    sink.append_at(
        "bf",
        "friction.detected",
        t0,
        friction("Bash", "QODER_NONZERO_EXIT"),
    )
    .unwrap();
    // 观察期两组各半（a 与 e 共享 Bash 窗口，e 靠 withdrawn 退出）
    for n in 0..30 {
        sink.append_at(
            &format!("ba{n}"),
            "step.act",
            t2,
            step_act(&format!("ba{n}"), "Bash"),
        )
        .unwrap();
    }
    for n in 0..6 {
        sink.append_at(
            &format!("baf{n}"),
            "friction.detected",
            t2,
            friction("Bash", "QODER_NONZERO_EXIT"),
        )
        .unwrap();
    }
    // Edit 目标：基线 10 ok + 2 摩擦（20%）；观察期 9 调用 4 摩擦（44%）→ regressed 但 n<30
    for n in 0..10 {
        sink.append_at(
            &format!("eb{n}"),
            "step.act",
            t0,
            step_act(&format!("e{n}"), "Edit"),
        )
        .unwrap();
    }
    for n in 0..2 {
        sink.append_at(
            &format!("ebf{n}"),
            "friction.detected",
            t0,
            friction("Edit", "QODER_TOOL_ERROR"),
        )
        .unwrap();
    }
    for n in 0..5 {
        sink.append_at(
            &format!("ea{n}"),
            "step.act",
            t2,
            step_act(&format!("ea{n}"), "Edit"),
        )
        .unwrap();
    }
    for n in 0..4 {
        sink.append_at(
            &format!("eaf{n}"),
            "friction.detected",
            t2,
            friction("Edit", "QODER_TOOL_ERROR"),
        )
        .unwrap();
    }
    for pid in [
        "prop-fric-a0000001",
        "prop-fric-f0000006",
        "prop-fric-e0000007",
    ] {
        approved_event(&mut sink, pid, t1);
    }
    drop(sink);
    // H.5 人工回滚信号：journal 追加 transition(next=withdrawn)
    std::fs::OpenOptions::new()
        .append(true)
        .open(dir.path().join("proposals").join("proposals.jsonl"))
        .and_then(|mut f| {
            use std::io::Write;
            writeln!(
                f,
                "{{\"op\":\"transition\",\"proposal_id\":\"prop-fric-e0000007\",\"next\":\"withdrawn\",\"at\":\"2026-01-03T00:00:00Z\",\"note\":null}}"
            )
        })
        .unwrap();

    let proj = active_policy_rules(dir.path()).unwrap();
    let status = |pid: &str| {
        proj.rules
            .iter()
            .find(|r| r.proposal_id == pid)
            .map(|r| r.status.as_str())
    };
    assert_eq!(status("prop-fric-a0000001"), Some("suspended"));
    assert_eq!(
        status("prop-fric-f0000006"),
        Some("active"),
        "n=9 < REGRESSION_MIN_CALLS={REGRESSION_MIN_CALLS} 不挂起"
    );
    assert_eq!(status("prop-fric-e0000007"), Some("withdrawn"));
    let inputs: Vec<String> = injectable_rules(dir.path())
        .into_iter()
        .map(|r| r.proposal_id)
        .collect();
    assert_eq!(inputs, vec!["prop-fric-f0000006"], "挂起与撤销都不得注入");
}

// ---------------------------------------------------------------------------
// 3) 编译注入：字节稳定、物理位置、整条预算进退
// ---------------------------------------------------------------------------

fn rule(pid: &str, tool: &str, code: &str, detail: &str) -> PolicyRuleInput {
    PolicyRuleInput {
        proposal_id: pid.into(),
        tool: tool.into(),
        error_code: code.into(),
        detail: detail.into(),
    }
}

fn compile_with(rules: Vec<PolicyRuleInput>, max_input_tokens: usize) -> String {
    let req = ContextCompileRequest {
        system_contract: "你是年轮运行时。".into(),
        output_schema_hint: "返回 JSON。".into(),
        core_tool_signatures: vec!["tool.a(input)".into()],
        user_input: "整理下载目录".into(),
        facts: vec![],
        candidates: vec![],
        policy_rules: rules,
        recent_turns: vec![],
        budget: ContextBudget {
            max_input_tokens,
            max_facts: 8,
            max_tools: 8,
            max_recent_turns: 5,
        },
    };
    let out = ContextCompiler::compile(&req).unwrap();
    assert!(out.estimated_tokens <= max_input_tokens);
    out.prompt_text
}

#[test]
fn policy_block_is_deterministic_and_positioned() {
    // 乱序输入必须产出与升序输入逐字节一致的文本（Semi-Static 纪律）
    let a = rule(
        "prop-fric-aaaaaaaa",
        "Bash",
        "QODER_NONZERO_EXIT",
        "先 ls 再执行",
    );
    let b = rule(
        "prop-fric-bbbbbbbb",
        "Edit",
        "QODER_TOOL_ERROR",
        "先 read 再编辑",
    );
    let p1 = compile_with(vec![a.clone(), b.clone()], 4096);
    let p2 = compile_with(vec![b.clone(), a.clone()], 4096);
    let p3 = compile_with(vec![a.clone(), b.clone()], 4096);
    assert_eq!(p1, p2, "规则顺序内部重排后必须逐字节一致");
    assert_eq!(p1, p3, "重复编译必须逐字节一致");
    let header = p1.find("## 生效规程（H.14，已批 M 层政策）").unwrap();
    let tools = p1.find("## 候选工具").unwrap();
    let turns = p1.find("## 近期轮次摘要").unwrap();
    assert!(
        tools < header && header < turns,
        "块必须在候选工具后、轮次前"
    );
    let ia = p1.find("[prop-fric-aaaaaaaa]").unwrap();
    let ib = p1.find("[prop-fric-bbbbbbbb]").unwrap();
    assert!(ia < ib, "块内按 proposal_id 升序");
}

#[test]
fn policy_rules_drop_whole_on_budget() {
    let small = rule("prop-fric-aaaaaaaa", "Bash", "QODER_NONZERO_EXIT", "短");
    let long = rule(
        "prop-fric-bbbbbbbb",
        "Edit",
        "QODER_TOOL_ERROR",
        &"长".repeat(400),
    );
    let mk = |rules: Vec<PolicyRuleInput>, limit: usize| ContextCompileRequest {
        system_contract: "你是年轮运行时。".into(),
        output_schema_hint: "返回 JSON。".into(),
        core_tool_signatures: vec!["tool.a(input)".into()],
        user_input: "整理下载目录".into(),
        facts: vec![],
        candidates: vec![],
        policy_rules: rules,
        recent_turns: vec![],
        budget: ContextBudget {
            max_input_tokens: limit,
            max_facts: 8,
            max_tools: 8,
            max_recent_turns: 5,
        },
    };
    let both =
        ContextCompiler::compile(&mk(vec![small.clone(), long.clone()], usize::MAX)).unwrap();
    let small_out = ContextCompiler::compile(&mk(vec![small.clone()], usize::MAX)).unwrap();
    assert_eq!(
        both.included_policy_ids,
        vec!["prop-fric-aaaaaaaa", "prop-fric-bbbbbbbb"]
    );
    // 收紧到刚好装不下长条：整条退出（不截断），小条保留
    let limit = small_out.estimated_tokens + 1;
    assert!(
        both.estimated_tokens > limit,
        "夹具失效：长条成本必须 > 1 token（{} vs {limit}）",
        both.estimated_tokens
    );
    let tight = ContextCompiler::compile(&mk(vec![small, long], limit)).unwrap();
    assert_eq!(tight.included_policy_ids, vec!["prop-fric-aaaaaaaa"]);
    assert!(tight.estimated_tokens <= limit);
    let pd = tight
        .dropped_report
        .entries
        .iter()
        .find(|e| e.layer == "policies")
        .expect("预算不足必须整条记入 policies 层");
    assert_eq!(pd.id, "prop-fric-bbbbbbbb");
    assert_eq!(
        pd.reason,
        dendro_runtime::context::DropReason::BudgetExceeded
    );
    assert!(tight.prompt_text.contains("[prop-fric-aaaaaaaa]"));
    assert!(
        !tight.prompt_text.contains("prop-fric-bbbbbbbb"),
        "被丢弃规则不得留下残行"
    );
}

// ---------------------------------------------------------------------------
// 4) run 接线：注入留痕 gate.checked(policy.injected)，--no-apply 全关
// ---------------------------------------------------------------------------

#[test]
fn run_injects_policies_and_rolls_one_trace_event() {
    let dir = tempdir().unwrap();
    let t1 = Utc.with_ymd_and_hms(2026, 1, 2, 0, 0, 0).unwrap();
    write_journal(
        dir.path(),
        &[put(
            "prop-fric-a0000001",
            "Bash",
            "QODER_NONZERO_EXIT",
            "policy_update",
            "policy.precheck.add",
            "执行命令前先确认目标目录存在",
        )],
    );
    {
        let mut sink = TraceSink::open(dir.path().join("trace.jsonl"), "apply-run").unwrap();
        approved_event(&mut sink, "prop-fric-a0000001", t1);
    }

    let mock = MockBackend::new(
        "mock-never-called",
        CandidateProposal {
            proposal_summary: "占位".into(),
            premise_ids: vec![],
            missing_slots: vec![],
            confidence: Confidence::Low,
            suggested_action: SuggestedAction {
                kind: "distill_capability".into(),
                target: None,
                detail: None,
            },
        },
    );
    let opts = RunOptions {
        dry_run: true,
        ..Default::default()
    };
    let out = run_once(dir.path(), "把照片按日期重命名", &opts, &mock).unwrap();
    let prompt = match &out {
        dendro_runtime::RunOutcome::Compiled { context, .. } => context.prompt_text.clone(),
        other => panic!("dry-run 应产出 Compiled，得到 {}", other.path_label()),
    };
    assert!(prompt.contains("## 生效规程（H.14，已批 M 层政策）"));
    assert!(prompt.contains("[prop-fric-a0000001] tool=Bash × QODER_NONZERO_EXIT"));

    let raw = std::fs::read_to_string(dir.path().join("trace.jsonl")).unwrap();
    let injected: Vec<&str> = raw
        .lines()
        .filter(|l| l.contains("\"gate\":\"policy.injected\""))
        .collect();
    assert_eq!(injected.len(), 1, "每次 run 至多一条注入留痕");
    assert!(injected[0].contains("prop-fric-a0000001"));

    // --no-apply 等价路径：不注入、不留痕
    let off = RunOptions {
        dry_run: true,
        apply_policies: false,
        ..Default::default()
    };
    let out2 = run_once(dir.path(), "把照片按日期重命名", &off, &mock).unwrap();
    match &out2 {
        dendro_runtime::RunOutcome::Compiled { context, .. } => {
            assert!(!context.prompt_text.contains("生效规程"));
            assert!(context.included_policy_ids.is_empty());
        }
        other => panic!("dry-run 应产出 Compiled，得到 {}", other.path_label()),
    }
    let raw2 = std::fs::read_to_string(dir.path().join("trace.jsonl")).unwrap();
    assert_eq!(
        raw2.lines()
            .filter(|l| l.contains("\"gate\":\"policy.injected\""))
            .count(),
        1,
        "--no-apply 后不得新增留痕"
    );
}

// ---------------------------------------------------------------------------
// 5) 状态迁移留痕：suspended/withdrawn 各一条，重复 run 不重复记（trace 即记忆）
// ---------------------------------------------------------------------------

#[test]
fn transition_marks_are_written_once_and_idempotent() {
    let dir = tempdir().unwrap();
    let t0 = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let t1 = Utc.with_ymd_and_hms(2026, 1, 2, 0, 0, 0).unwrap();
    let t2 = Utc.with_ymd_and_hms(2026, 1, 3, 0, 0, 0).unwrap();
    write_journal(
        dir.path(),
        &[put(
            "prop-fric-a0000001",
            "Bash",
            "QODER_NONZERO_EXIT",
            "policy_update",
            "policy.precheck.add",
            "大样本回归 → suspended",
        )],
    );
    {
        let mut sink = TraceSink::open(dir.path().join("trace.jsonl"), "apply-marks").unwrap();
        for n in 0..100 {
            sink.append_at(
                &format!("bb{n}"),
                "step.act",
                t0,
                step_act(&format!("b{n}"), "Bash"),
            )
            .unwrap();
        }
        sink.append_at(
            "bf",
            "friction.detected",
            t0,
            friction("Bash", "QODER_NONZERO_EXIT"),
        )
        .unwrap();
        for n in 0..REGRESSION_MIN_CALLS {
            sink.append_at(
                &format!("ba{n}"),
                "step.act",
                t2,
                step_act(&format!("ba{n}"), "Bash"),
            )
            .unwrap();
        }
        for n in 0..10 {
            sink.append_at(
                &format!("baf{n}"),
                "friction.detected",
                t2,
                friction("Bash", "QODER_NONZERO_EXIT"),
            )
            .unwrap();
        }
        approved_event(&mut sink, "prop-fric-a0000001", t1);
    }
    let mock = MockBackend::new(
        "mock-never-called",
        CandidateProposal {
            proposal_summary: "占位".into(),
            premise_ids: vec![],
            missing_slots: vec![],
            confidence: Confidence::Low,
            suggested_action: SuggestedAction {
                kind: "distill_capability".into(),
                target: None,
                detail: None,
            },
        },
    );
    let opts = RunOptions {
        dry_run: true,
        ..Default::default()
    };
    run_once(dir.path(), "整理日志", &opts, &mock).unwrap();
    let count = |tag: &str| -> usize {
        std::fs::read_to_string(dir.path().join("trace.jsonl"))
            .unwrap()
            .lines()
            .filter(|l| l.contains(&format!("\"gate\":\"{tag}\"")))
            .count()
    };
    assert_eq!(count("policy.suspended"), 1, "挂起迁移必须留痕一条");
    assert_eq!(count("policy.injected"), 0, "挂起规则不得注入");
    // 第二次 run：留痕已存在 → 绝不重复记
    run_once(dir.path(), "整理日志", &opts, &mock).unwrap();
    assert_eq!(
        count("policy.suspended"),
        1,
        "留痕必须幂等（trace 即状态记忆）"
    );
}
