//! H.13 propose-from-friction 离线测试（docs/03 v2.21）：
//! ① 阈值过滤与草稿字段完整性（仅高频组、真实 evidence、待人工审批）；
//! ② 确定性指纹幂等防重 + `--dry-run` 零写入；
//! ③ 报告联动诚实性（proposals_total 如实递增，未裁决草稿不冒充已生效收益）。

use std::path::Path;

use dendro_proto::{EventKind, FrictionDetectedData, FrictionType, ProposalStatus};
use dendro_runtime::propose::{friction_proposal_id, propose_from_friction};
use dendro_runtime::report::{build_report, render_md, PENDING_BASELINE};
use dendro_runtime::review::Reviewer;
use dendro_runtime::TraceSink;
use tempfile::tempdir;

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

/// 注入 `n` 条同组摩擦事件（前缀 `prefix`+序号），返回事件 id 清单。
fn seed_frictions(
    sink: &mut TraceSink,
    prefix: &str,
    tool: &str,
    code: &str,
    n: usize,
) -> Vec<String> {
    let mut ids = Vec::new();
    for i in 1..=n {
        let eid = format!("{prefix}{i}");
        sink.append(&eid, "friction.detected", friction(tool, code))
            .unwrap();
        ids.push(eid);
    }
    ids
}

fn open_sink(root: &Path) -> TraceSink {
    TraceSink::open(root.join("trace.jsonl"), "propose-test").unwrap()
}

#[test]
fn only_high_freq_groups_get_pending_human_drafts() {
    let td = tempdir().unwrap();
    let root = td.path();
    let mut sink = open_sink(root);
    seed_frictions(&mut sink, "be", "Bash", "QODER_NONZERO_EXIT", 3);
    seed_frictions(&mut sink, "fe", "Edit", "QODER_TOOL_ERROR", 6);
    drop(sink);

    let out = propose_from_friction(root, 5, 5, false).unwrap();
    assert_eq!(out.friction_total, 9);
    // 阈值过滤：仅 Edit×6 达 min-count=5
    assert_eq!(out.drafts.len(), 1);
    let d = &out.drafts[0];
    assert_eq!(d.tool_name, "Edit");
    assert_eq!(d.error_code, "QODER_TOOL_ERROR");
    assert_eq!(d.count, 6);
    assert_eq!(
        d.proposal_id,
        friction_proposal_id("Edit", "QODER_TOOL_ERROR")
    );
    assert!(d.proposal_id.starts_with("prop-fric-"));
    assert_eq!(d.proposal_id.len(), "prop-fric-".len() + 8);
    // 6/9 = 66.7%
    assert_eq!(
        d.title,
        format!(
            "高频摩擦规程：Edit × QODER_TOOL_ERROR（6 次 / {:.1}%）",
            600.0 / 9.0
        )
    );
    // evidence：3 条真实 trace 事件 id（Edit 组，绝不引 Bash 组或编造）
    assert_eq!(d.evidence_ids.len(), 3);
    let trace_txt = std::fs::read_to_string(root.join("trace.jsonl")).unwrap();
    let stored_ids: Vec<String> = trace_txt
        .lines()
        .filter_map(|l| {
            serde_json::from_str::<serde_json::Value>(l)
                .ok()
                .and_then(|v| v.get("event_id")?.as_str().map(str::to_string))
        })
        .collect();
    for e in &d.evidence_ids {
        assert!(
            stored_ids.contains(e),
            "evidence 必须是 trace 真实事件 id: {e}"
        );
        assert!(e.starts_with("ev-fe"), "evidence 应属 Edit 组: {e}");
        assert!(!e.starts_with("ev-be"));
    }
    // 模板建议：Edit×TOOL_ERROR → 编辑前精确读原文
    assert!(d.action_detail.contains("old_string"));
    assert!(d.action_detail.contains("重读"));
    assert!(!d.already_exists);
    assert_eq!(out.created, vec![d.proposal_id.clone()]);
    assert!(out.skipped_existing.is_empty());
    assert!(out.capacity_blocked.is_empty());

    // 落库字段：待人工审批草稿（approval.required=human、无裁决、pending_review、不自动生效）
    let txt = std::fs::read_to_string(root.join("proposals/proposals.jsonl")).unwrap();
    let rec: serde_json::Value = serde_json::from_str(txt.lines().next().unwrap()).unwrap();
    assert_eq!(rec["op"], "put");
    let p = &rec["proposal"];
    assert_eq!(p["proposal_id"], d.proposal_id);
    assert_eq!(p["approval"]["required"], "human");
    assert!(p["approval"]["decision"].is_null());
    assert_eq!(p["diff"]["status"], "pending_review");
    assert_eq!(
        p["diff"]["requires_human_approval"],
        serde_json::json!(true)
    );
    assert_eq!(p["diff"]["auto_apply"], serde_json::json!(false));
    assert_eq!(p["diff"]["tool_name"], "Edit");
    assert_eq!(p["diff"]["error_code"], "QODER_TOOL_ERROR");
    assert_eq!(p["tier"], "U");
    assert_eq!(p["operator"], "policy_update");
    assert_eq!(p["risk"]["level"], "R1");
    let traces = p["evidence"]["traces"].as_array().unwrap();
    assert_eq!(traces.len(), 3);
    for t in traces {
        let s = t.as_str().unwrap();
        assert!(
            s.starts_with("ev-fe"),
            "落库 evidence 应指向 Edit 组真实事件: {s}"
        );
        assert!(stored_ids.contains(&s.to_string()));
    }

    // 草稿进入 H.5 待审队列（不批不生效）
    let reviewer = Reviewer::open(root).unwrap();
    let pend = reviewer.pending();
    assert_eq!(pend.len(), 1);
    assert_eq!(pend[0].proposal_id, d.proposal_id);
    assert_eq!(pend[0].status, ProposalStatus::Draft);
    assert_eq!(pend[0].summary, d.title);
}

#[test]
fn dry_run_writes_nothing_and_rerun_is_idempotent() {
    let td = tempdir().unwrap();
    let root = td.path();
    let mut sink = open_sink(root);
    seed_frictions(&mut sink, "fe", "Edit", "QODER_TOOL_ERROR", 6);
    drop(sink);

    // dry-run：零写入（不创建 proposals 目录/文件，trace 不变）
    let trace_before = std::fs::read(root.join("trace.jsonl")).unwrap();
    let dry = propose_from_friction(root, 5, 5, true).unwrap();
    assert_eq!(dry.drafts.len(), 1);
    assert!(dry.created.is_empty());
    assert!(dry.skipped_existing.is_empty());
    assert!(
        !root.join("proposals").exists(),
        "dry-run 不得创建 proposals 目录"
    );
    assert_eq!(
        std::fs::read(root.join("trace.jsonl")).unwrap(),
        trace_before,
        "dry-run 不得改动 trace"
    );

    // 正式第一次：落库 1 条
    let pid = friction_proposal_id("Edit", "QODER_TOOL_ERROR");
    let first = propose_from_friction(root, 5, 5, false).unwrap();
    assert_eq!(first.created, vec![pid.clone()]);
    assert!(first.skipped_existing.is_empty());
    let proposals_after_first = std::fs::read(root.join("proposals/proposals.jsonl")).unwrap();
    let trace_after_first = std::fs::read(root.join("trace.jsonl")).unwrap();

    // 正式第二次：skipped_existing 命中，账本与 trace 逐字节零增长
    let second = propose_from_friction(root, 5, 5, false).unwrap();
    assert!(second.created.is_empty());
    assert_eq!(second.skipped_existing, vec![pid.clone()]);
    assert!(second.drafts[0].already_exists);
    assert_eq!(
        std::fs::read(root.join("proposals/proposals.jsonl")).unwrap(),
        proposals_after_first
    );
    assert_eq!(
        std::fs::read(root.join("trace.jsonl")).unwrap(),
        trace_after_first
    );

    // 摩擦增长（6→8，新事件不撞 id）不换指纹 → 依旧跳过
    let mut sink = open_sink(root);
    seed_frictions(&mut sink, "ge", "Edit", "QODER_TOOL_ERROR", 2);
    drop(sink);
    let third = propose_from_friction(root, 5, 5, false).unwrap();
    assert_eq!(third.drafts[0].count, 8);
    assert_eq!(third.drafts[0].proposal_id, pid);
    assert!(third.created.is_empty());
    assert_eq!(third.skipped_existing, vec![pid]);
    assert_eq!(
        std::fs::read(root.join("proposals/proposals.jsonl")).unwrap(),
        proposals_after_first,
        "同指纹摩擦增长不得重复建草稿"
    );
}

#[test]
fn report_linkage_counts_drafts_and_stays_honest() {
    let td = tempdir().unwrap();
    let root = td.path();
    let mut sink = open_sink(root);
    seed_frictions(&mut sink, "be", "Bash", "QODER_NONZERO_EXIT", 7);
    seed_frictions(&mut sink, "fe", "Edit", "QODER_TOOL_ERROR", 5);
    drop(sink);

    // 派生前：proposals_total = 0
    let before = build_report(root, 10).unwrap();
    assert_eq!(before.proposals_total, 0);

    let out = propose_from_friction(root, 5, 5, false).unwrap();
    assert_eq!(out.created.len(), 2);

    // 派生后：proposals_total 如实递增到 2
    let after = build_report(root, 10).unwrap();
    assert_eq!(after.proposals_total, 2);

    // 「问题→改进→好处」：草稿条目诚实标「待人工裁决」，before 保持 pending_baseline
    for (tool, code) in [("Bash", "QODER_NONZERO_EXIT"), ("Edit", "QODER_TOOL_ERROR")] {
        let pid = friction_proposal_id(tool, code);
        let entry = after
            .improvements
            .iter()
            .find(|i| i.evidence_id == pid)
            .unwrap_or_else(|| panic!("改进表应含草稿条目 {pid}"));
        assert_eq!(entry.before_metric, PENDING_BASELINE);
        assert_eq!(entry.after_metric, "待人工裁决");
        assert!(!entry.problem.contains("已生效"));
        assert!(!entry.benefit.contains('%'));
    }

    // md 渲染同样只呈现「待人工裁决」，不虚报收益
    let md = render_md(&after);
    assert!(md.contains("待人工裁决"));
    assert!(!md.contains("已裁决"));
}
