//! H.12 审计对比面板离线测试：空 root 诚实零值、混合事件精确聚合、
//! 三渲染器有效性与 HTML 转义防护、只读保证（账本逐字节不变）、
//! v2.23 采纳后验证（pending 诚实 + before/after 实测对账）。

use std::path::Path;

use chrono::{TimeZone, Utc};
use dendro_proto::{
    Blame, Confidence, ErrorData, EventKind, FailureClass, FrictionDetectedData, FrictionType,
    IdeaLoggedData, ProposalEventData, ProposalStage, StepActData, StepObserveData, StepStatus,
    TaskEndData, TaskStatus, UserFeedback,
};
use dendro_runtime::report::{
    build_report, render_html, render_json, render_md, AuditReport, ProposalVerification,
    PENDING_BASELINE,
};
use dendro_runtime::TraceSink;
use tempfile::tempdir;

fn step_act(step_id: &str, channel: &str, capability: &str) -> EventKind {
    EventKind::StepAct(StepActData {
        step_id: step_id.into(),
        capability: capability.into(),
        channel: channel.into(),
        action: capability.into(),
        params_redacted: None,
        state_hash_before: None,
        state_hash_after: Some("aa".repeat(32)),
        status: StepStatus::Ok,
        verify: None,
        duration_ms: 1,
        tokens_est: None,
        retry: 0,
    })
}

fn error(class: &str) -> EventKind {
    EventKind::Error(ErrorData {
        class: class.into(),
        message: "测试错误".into(),
        blame: Blame::Env,
        failure_class: FailureClass::CommandEnvError,
        loss_est_ms: 0,
        loss_est_tokens: 0,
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

/// 注入混合事件的账本 root：3 ok(1 direct) / 2 error / 1 mismatch / 3 friction /
/// 1 护栏落盘 / idea.logged×2(tokens 510+100) / task.end(tokens_est=908) / 1 提案 / 2 产物文件。
fn seed_mixed_root(root: &Path) {
    let mut sink = TraceSink::open(root.join("trace.jsonl"), "report-test").unwrap();
    sink.append("q1", "step.act", step_act("qoder-t1", "qoder", "Edit"))
        .unwrap();
    sink.append("q2", "step.act", step_act("qoder-t2", "qoder", "Bash"))
        .unwrap();
    sink.append(
        "d1",
        "step.act",
        step_act("direct-tool.math.eval", "dispatch", "tool.math.eval"),
    )
    .unwrap();
    sink.append("e1", "error", error("qoder.tool_error"))
        .unwrap();
    sink.append("e2", "error", error("qoder.tool_error"))
        .unwrap();
    sink.append("e3", "error", error("qoder.malformed_line"))
        .unwrap();
    sink.append(
        "f1",
        "friction.detected",
        friction("Edit", "QODER_TOOL_ERROR"),
    )
    .unwrap();
    sink.append(
        "f2",
        "friction.detected",
        friction("Edit", "QODER_TOOL_ERROR"),
    )
    .unwrap();
    sink.append(
        "f3",
        "friction.detected",
        friction("Bash", "QODER_NONZERO_EXIT"),
    )
    .unwrap();
    sink.append(
        "g1",
        "step.observe",
        EventKind::StepObserve(StepObserveData {
            channel: "artifact".into(),
            state_hash: "bb".repeat(32),
            element_count: 822,
            confidence: Confidence::High,
            cost: None,
        }),
    )
    .unwrap();
    sink.append(
        "i1",
        "idea.logged",
        EventKind::IdeaLogged(IdeaLoggedData {
            content_redacted:
                "backend=dashscope tokens_used=510 duration_ms=5 verdict=accepted | x".into(),
            step_id: None,
            friction_ref: None,
        }),
    )
    .unwrap();
    sink.append(
        "i2",
        "idea.logged",
        EventKind::IdeaLogged(IdeaLoggedData {
            content_redacted:
                "backend=dashscope tokens_used=100 duration_ms=3 verdict=accepted | y".into(),
            step_id: None,
            friction_ref: None,
        }),
    )
    .unwrap();
    sink.append_task(
        "t1",
        "t1",
        "task.end",
        EventKind::TaskEnd(TaskEndData {
            status: TaskStatus::Done,
            deliverables: vec![],
            user_feedback: UserFeedback::None,
            self_assessment: Some("path=proposed".into()),
            duration_ms: 10,
            turns: Some(1),
            tokens_est: Some(908),
        }),
    )
    .unwrap();

    std::fs::create_dir_all(root.join("proposals")).unwrap();
    std::fs::write(
        root.join("proposals").join("proposals.jsonl"),
        format!(
            "{}\n",
            serde_json::json!({
                "op": "put",
                "proposal": {
                    "proposal_id": "prop-test1",
                    "evidence": { "summary": "把重命名剧本蒸馏为 deterministic_api" },
                    "approval": { "required": "auto", "decision": null },
                }
            })
        ),
    )
    .unwrap();
    std::fs::create_dir_all(root.join("artifacts")).unwrap();
    std::fs::write(root.join("artifacts").join("a1.txt"), "x".repeat(100)).unwrap();
    std::fs::write(root.join("artifacts").join("a2.md"), "y".repeat(50)).unwrap();
}

fn snapshot_root(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    fn walk(dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .map(|r| r.filter_map(|e| e.ok()).collect())
            .unwrap_or_default();
        entries.sort_by_key(|e| e.path());
        for e in entries {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else {
                out.push((p.to_string_lossy().into_owned(), std::fs::read(&p).unwrap()));
            }
        }
    }
    walk(root, &mut out);
    out.sort();
    out
}

// ---------------------------------------------------------------------------
// 1) 空 root：零值诚实报告，不报错、不创建任何文件
// ---------------------------------------------------------------------------

#[test]
fn empty_root_yields_honest_zero_report() {
    let dir = tempdir().unwrap();
    let before = snapshot_root(dir.path());
    let report = build_report(dir.path(), 10).unwrap();
    assert_eq!(report.events_total, 0);
    assert_eq!(report.proposals_total, 0);
    let k = &report.kpi;
    assert_eq!(
        (
            k.tool_ok,
            k.tool_error,
            k.tool_blocked,
            k.tool_mismatch,
            k.friction_total,
            k.guardrail_events,
            k.artifact_files,
            k.direct_count
        ),
        (0, 0, 0, 0, 0, 0, 0, 0)
    );
    assert_eq!(k.direct_ratio, None, "零闭环占比无定义，不以 0 冒充");
    assert_eq!(k.api_tokens_sum, None);
    assert_eq!(k.token_unknown_ratio, None);
    assert!(report.top_friction.is_empty());
    assert!(report.improvements.is_empty());
    // 诚实声明显式列出 unknown 项
    assert!(report
        .disclosure
        .unknown
        .iter()
        .any(|u| u.contains("token_unknown_ratio")));
    // 只读：空 root 前后零文件变化（不创建 trace.jsonl）
    assert_eq!(snapshot_root(dir.path()), before);
    // 三渲染器对零值报告都不 panic
    assert!(render_json(&report).contains("\"events_total\": 0"));
    assert!(render_md(&report).contains("无摩擦事件"));
    assert!(render_html(&report).contains("<!DOCTYPE html>"));
}

// ---------------------------------------------------------------------------
// 2) 混合事件：KPI 聚合 / Top 榜排序 / 对比表 / 诚实声明全部精确
// ---------------------------------------------------------------------------

#[test]
fn mixed_events_aggregate_exactly() {
    let dir = tempdir().unwrap();
    seed_mixed_root(dir.path());
    let r = build_report(dir.path(), 10).unwrap();
    let k = &r.kpi;

    assert_eq!(r.events_total, 13);
    assert_eq!(r.proposals_total, 1);
    assert_eq!(k.tool_ok, 3, "qoder×2 + direct×1");
    assert_eq!(k.tool_error, 2);
    assert_eq!(k.tool_blocked, 0);
    assert_eq!(k.tool_mismatch, 1);
    assert_eq!(k.friction_total, 3);
    assert_eq!(k.guardrail_events, 1);
    assert_eq!(k.artifact_files, 2);
    assert_eq!(k.artifact_bytes, 150);
    assert_eq!(k.direct_count, 1);
    assert_eq!(k.direct_ratio, Some(1.0 / 6.0), "1 / 闭环总数 6");
    assert_eq!(k.api_tokens_sum, Some(610), "510+100 实耗");
    assert_eq!(k.estimated_tokens_sum, Some(908), "叠加口径单列");
    assert_eq!(k.token_unknown_ratio, None, "trace 无 usage 数据源");
    assert_eq!(k.credits_reference, None);

    // Top 榜：Edit×2 在前（占比 2/3），Bash×1 在后，样本事件 id 可回溯
    assert_eq!(r.top_friction.len(), 2);
    assert_eq!(r.top_friction[0].tool_name, "Edit");
    assert_eq!(r.top_friction[0].error_code, "QODER_TOOL_ERROR");
    assert_eq!(r.top_friction[0].count, 2);
    assert!((r.top_friction[0].share - 2.0 / 3.0).abs() < 1e-9);
    assert_eq!(r.top_friction[0].sample_event_ids.len(), 2);
    assert_eq!(r.top_friction[1].tool_name, "Bash");
    assert_eq!(r.top_friction[1].error_code, "QODER_NONZERO_EXIT");

    // 对比表：摩擦 2 + 护栏 1 + direct 1 + 畸形 1 + 提案 1 = 6 条，evidence 全非空
    assert_eq!(r.improvements.len(), 6, "{:?}", r.improvements);
    assert!(r.improvements.iter().all(|i| !i.evidence_id.is_empty()));
    let guardrail = r
        .improvements
        .iter()
        .find(|i| i.action.contains("guardrail_response"))
        .unwrap();
    assert_eq!(guardrail.before_metric, "822 字符需内联");
    assert!(guardrail.after_metric.contains("≤500"));
    let direct = r
        .improvements
        .iter()
        .find(|i| i.action.contains("零 token 直通"))
        .unwrap();
    assert_eq!(direct.before_metric, PENDING_BASELINE, "无基线绝不编造");
    assert_eq!(direct.after_metric, "0 api_calls（trace 实测）");
    let proposal = r
        .improvements
        .iter()
        .find(|i| i.evidence_id == "prop-test1")
        .unwrap();
    assert_eq!(proposal.after_metric, "待人工裁决");

    // 诚实声明：实测/估算/参考/unknown 四类分列精确
    assert!(r
        .disclosure
        .measured
        .iter()
        .any(|m| m.contains("api_tokens_sum=610")));
    assert!(r
        .disclosure
        .estimated
        .iter()
        .any(|m| m.contains("estimated_tokens_sum=908") && m.contains("叠加口径")));
    assert!(r
        .disclosure
        .reference_only
        .iter()
        .any(|m| m.contains("credits")));
    assert!(r
        .disclosure
        .unknown
        .iter()
        .any(|u| u.contains("重跑 ingest-qoder")));
}

// ---------------------------------------------------------------------------
// 3) 三渲染器有效性 + HTML 转义防护（防 XSS / 标签破坏）
// ---------------------------------------------------------------------------

#[test]
fn renderers_are_valid_and_html_escapes_injection() {
    let dir = tempdir().unwrap();
    // 注入含 HTML/脚本的摩擦来源（模拟外部不可信 wanted 文本）
    let mut sink = TraceSink::open(dir.path().join("trace.jsonl"), "xss").unwrap();
    sink.append(
        "f1",
        "friction.detected",
        friction(
            "<script>alert('xss')</script> & \"tool\"",
            "QODER_TOOL_ERROR",
        ),
    )
    .unwrap();
    drop(sink);

    let r = build_report(dir.path(), 10).unwrap();
    // json：可完整反序列化回 AuditReport
    let json = render_json(&r);
    let back: AuditReport = serde_json::from_str(&json).unwrap();
    assert_eq!(back.kpi, r.kpi);
    assert_eq!(back.top_friction.len(), r.top_friction.len());
    // md：结构段齐全
    let md = render_md(&r);
    for head in [
        "# 年轮审计对比面板",
        "## 总览 KPI",
        "## Top 摩擦榜",
        "## 问题 → 改进 → 好处",
        "## 诚实声明",
    ] {
        assert!(md.contains(head), "缺 {head}");
    }
    // html：单文件、零外链、注入文本全部转义
    let html = render_html(&r);
    assert!(html.contains("<!DOCTYPE html>"));
    assert!(!html.contains("<script>"), "原始 script 标签绝不得出现");
    assert!(html.contains("&lt;script&gt;"), "注入文本必须被转义");
    assert!(
        !html.contains("https://") && !html.contains("http://"),
        "零 CDN/外链"
    );
    assert!(html.contains("&#39;") && html.contains("&quot;"));
}

// ---------------------------------------------------------------------------
// 4) 只读保证：report 前后 <root> 内所有账本文件逐字节不变
// ---------------------------------------------------------------------------

#[test]
fn report_is_strictly_read_only() {
    let dir = tempdir().unwrap();
    seed_mixed_root(dir.path());
    let before = snapshot_root(dir.path());
    assert!(!before.is_empty());

    let r = build_report(dir.path(), 10).unwrap();
    let _ = render_json(&r);
    let _ = render_md(&r);
    let _ = render_html(&r);
    // 再跑一遍（幂等 + 仍只读）
    let r2 = build_report(dir.path(), 10).unwrap();
    assert_eq!(r2.kpi, r.kpi);
    assert_eq!(r2.top_friction, r.top_friction);

    let after = snapshot_root(dir.path());
    assert_eq!(before, after, "report 前后 <root> 必须逐字节一致");
}

// ---------------------------------------------------------------------------
// 5) 多会话分组与趋势（v2.20）：3 个 ev-qdr-<fid> 会话 + 1 条无法归属事件
// ---------------------------------------------------------------------------

use dendro_runtime::qoder_adapter::{FileCursor, QoderIngestState};

fn qdr_id(fid: &str, line: usize, tag: &str) -> String {
    format!("ev-qdr-{fid}-l{line}-deadbeef-0-{tag}")
}

fn seed_sessions_root(root: &Path) {
    let mut sink = TraceSink::open(root.join("trace.jsonl"), "sessions-test").unwrap();
    // 会话 a：2 ok + 1 摩擦（Edit）
    for n in 1..=2 {
        sink.append_with_id(
            &qdr_id("aaaaaaaaaaaa", n, "step.act"),
            step_act(&format!("qoder-a{n}"), "qoder", "Edit"),
        )
        .unwrap();
    }
    sink.append_with_id(
        &qdr_id("aaaaaaaaaaaa", 3, "friction.detected"),
        friction("Edit", "QODER_TOOL_ERROR"),
    )
    .unwrap();
    // 会话 b：1 ok + 1 error + 3 摩擦（Bash×2 + Edit×1）
    sink.append_with_id(
        &qdr_id("bbbbbbbbbbbb", 1, "step.act"),
        step_act("qoder-b1", "qoder", "Bash"),
    )
    .unwrap();
    sink.append_with_id(
        &qdr_id("bbbbbbbbbbbb", 2, "error"),
        error("qoder.tool_error"),
    )
    .unwrap();
    for n in 3..=4 {
        sink.append_with_id(
            &qdr_id("bbbbbbbbbbbb", n, "friction.detected"),
            friction("Bash", "QODER_NONZERO_EXIT"),
        )
        .unwrap();
    }
    sink.append_with_id(
        &qdr_id("bbbbbbbbbbbb", 5, "friction.detected"),
        friction("Edit", "QODER_TOOL_ERROR"),
    )
    .unwrap();
    // 会话 c：1 ok、零摩擦
    sink.append_with_id(
        &qdr_id("cccccccccccc", 1, "step.act"),
        step_act("qoder-c1", "qoder", "Read"),
    )
    .unwrap();
    // 无法归属事件（run 主循环 id 口径）→ unscoped
    sink.append(
        "run-123",
        "step.act",
        step_act("direct-tool.math.eval", "dispatch", "tool.math.eval"),
    )
    .unwrap();

    // 状态文件：b 有 usage 累计（credits 2.5）；c usage_records=0（credits 必须保持 None）
    let mut state = QoderIngestState::default();
    state.files.insert(
        "bbbbbbbbbbbb".into(),
        FileCursor {
            file_name: "b.jsonl".into(),
            last_line_no: 5,
            last_line_sha256: "bb".repeat(32),
            first_line_sha256: "b1".repeat(32),
            lines_ingested: 5,
            usage_records: 10,
            credits_total: 2.5,
            token_unknown: 10,
        },
    );
    state.files.insert(
        "cccccccccccc".into(),
        FileCursor {
            file_name: "c.jsonl".into(),
            last_line_no: 1,
            last_line_sha256: "cc".repeat(32),
            first_line_sha256: "c1".repeat(32),
            lines_ingested: 1,
            usage_records: 0,
            credits_total: 0.0,
            token_unknown: 0,
        },
    );
    std::fs::write(
        root.join("qoder_ingest_state.json"),
        serde_json::to_vec_pretty(&state).unwrap(),
    )
    .unwrap();
}

#[test]
fn sessions_group_by_fingerprint_with_exact_trends() {
    let dir = tempdir().unwrap();
    seed_sessions_root(dir.path());
    let r = build_report(dir.path(), 10).unwrap();

    // 4 组：3 会话 + unscoped（无法归属事件不丢弃）；排序 = ts 升序 → id 升序
    assert_eq!(r.sessions.len(), 4);
    let ids: Vec<&str> = r.sessions.iter().map(|s| s.session_id.as_str()).collect();
    assert_eq!(
        ids,
        ["aaaaaaaaaaaa", "bbbbbbbbbbbb", "cccccccccccc", "unscoped"]
    );

    let (a, b, c, u) = (
        &r.sessions[0],
        &r.sessions[1],
        &r.sessions[2],
        &r.sessions[3],
    );
    // 会话 a：2 ok、1 摩擦、率 1/2、首会话 delta=None、无 credits 数据源保持 None
    assert_eq!((a.tool_ok, a.tool_error, a.friction_total), (2, 0, 1));
    assert_eq!(a.friction_rate, Some(0.5));
    assert_eq!(a.top_friction_key.as_deref(), Some("Edit×QODER_TOOL_ERROR"));
    assert_eq!(a.friction_delta_vs_prev, None, "首会话不编造基线");
    assert_eq!(a.credits_reference, None, "状态文件无该会话 → None 非 0");
    assert!(a.first_ts.is_some() && a.last_ts >= a.first_ts);
    // 会话 b：1 ok + 1 error、3 摩擦、率 3/2、delta=+2、credits=2.5（仅参考）
    assert_eq!((b.tool_ok, b.tool_error, b.friction_total), (1, 1, 3));
    assert_eq!(b.friction_rate, Some(1.5));
    assert_eq!(
        b.top_friction_key.as_deref(),
        Some("Bash×QODER_NONZERO_EXIT"),
        "并列外取 count 最大"
    );
    assert_eq!(b.friction_delta_vs_prev, Some(2));
    assert_eq!(b.credits_reference, Some(2.5));
    // 会话 c：零摩擦、delta=-3、usage_records=0 → credits 必须 None（绝不伪造 0）
    assert_eq!(c.friction_total, 0);
    assert_eq!(c.friction_rate, Some(0.0));
    assert_eq!(c.top_friction_key, None);
    assert_eq!(c.friction_delta_vs_prev, Some(-3));
    assert_eq!(c.credits_reference, None);
    // unscoped：无法归属的 step.act 落此组
    assert_eq!(u.tool_ok, 1);
    assert_eq!(u.friction_delta_vs_prev, Some(0));

    // 诚实声明覆盖会话口径
    assert!(r
        .disclosure
        .measured
        .iter()
        .any(|m| m.contains("ev-qdr-<fid12>") && m.contains("unscoped")));
    assert!(r
        .disclosure
        .unknown
        .iter()
        .any(|m| m.contains("friction_delta_vs_prev=None")));
}

#[test]
fn all_three_renderers_include_session_section_safely() {
    let dir = tempdir().unwrap();
    seed_sessions_root(dir.path());
    // 注入含 HTML 的摩擦来源（转义防护覆盖会话表）
    let mut sink = TraceSink::open(dir.path().join("trace.jsonl"), "xss2").unwrap();
    sink.append_with_id(
        &qdr_id("aaaaaaaaaaaa", 9, "friction.detected"),
        friction("<b>x</b>", "QODER_TOOL_ERROR"),
    )
    .unwrap();
    drop(sink);

    let r = build_report(dir.path(), 10).unwrap();
    // json：sessions 数组可反序列化回读
    let json = render_json(&r);
    assert!(json.contains("\"sessions\""));
    let back: AuditReport = serde_json::from_str(&json).unwrap();
    assert_eq!(back.sessions, r.sessions);
    // md：新段 + None 显示口径
    let md = render_md(&r);
    assert!(md.contains("## 多会话对比（按时间顺序）"));
    assert!(md.contains("| aaaaaaaaaaaa |"), "{md}");
    assert!(md.contains("无数据源"), "credits None → 无数据源");
    assert!(md.contains("（—）"), "首会话 delta → —");
    // html：新段 + 零 script + 转义防护
    let html = render_html(&r);
    assert!(html.contains("多会话对比（按时间顺序）"));
    assert!(html.contains("<code>aaaaaaaaaaaa</code>"));
    assert!(!html.contains("<script"));
    assert!(html.contains("&lt;b&gt;"), "注入文本必须被 esc() 转义");
    assert!(!html.contains("http://") && !html.contains("https://"));
}

// ---------------------------------------------------------------------------
// 6/7) v2.23 采纳后验证：pending 诚实 + before/after 实测对账
// ---------------------------------------------------------------------------

/// 写提案 journal：一条已批准 prop-fric（带目标键）+ 一条未批准 prop-fric 草稿。
fn write_fric_proposals(root: &Path) {
    std::fs::create_dir_all(root.join("proposals")).unwrap();
    let rec = |pid: &str| {
        serde_json::json!({
            "op": "put",
            "proposal": {
                "proposal_id": pid,
                "evidence": { "summary": format!("高频摩擦规程：Bash × QODER_NONZERO_EXIT（{pid}）") },
                "diff": { "tool_name": "Bash", "error_code": "QODER_NONZERO_EXIT", "status": "pending_review" },
                "approval": { "required": "human", "decision": null },
            }
        })
    };
    std::fs::write(
        root.join("proposals").join("proposals.jsonl"),
        format!(
            "{}\n{}\n",
            rec("prop-fric-deadbeef"),
            rec("prop-fric-cafe0000")
        ),
    )
    .unwrap();
}

/// JSON 往返后 f64 字段可能有 ulp 级偏差，按 9 位小数容差比较；其余字段精确相等。
fn assert_ver_close(a: &ProposalVerification, b: &ProposalVerification) {
    assert_eq!(a.proposal_id, b.proposal_id);
    assert_eq!(a.tool_name, b.tool_name);
    assert_eq!(a.error_code, b.error_code);
    assert_eq!(a.approved_at, b.approved_at);
    assert_eq!(
        (a.before_calls, a.before_friction),
        (b.before_calls, b.before_friction)
    );
    assert_eq!(
        (a.after_calls, a.after_friction),
        (b.after_calls, b.after_friction)
    );
    assert_eq!(a.verdict, b.verdict);
    assert_eq!(a.note, b.note);
    let round = |x: Option<f64>| x.map(|v| (v * 1e9).round() / 1e9);
    assert_eq!(round(a.before_rate), round(b.before_rate));
    assert_eq!(round(a.after_rate), round(b.after_rate));
    assert_eq!(round(a.rate_delta), round(b.rate_delta));
}

#[test]
fn approved_prop_fric_waits_for_observation_without_fabricating() {
    let dir = tempdir().unwrap();
    let mut sink = TraceSink::open(dir.path().join("trace.jsonl"), "verify-pending").unwrap();
    let t0 = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let t1 = Utc.with_ymd_and_hms(2026, 1, 2, 0, 0, 0).unwrap();
    // 基线期：10 次 Bash ok + 1 次目标摩擦
    for n in 0..10 {
        sink.append_at(
            &format!("b{n}"),
            "step.act",
            t0,
            step_act(&format!("q-b{n}"), "qoder", "Bash"),
        )
        .unwrap();
    }
    sink.append_at(
        "bf0",
        "friction.detected",
        t0,
        friction("Bash", "QODER_NONZERO_EXIT"),
    )
    .unwrap();
    // 批准事件（review.decide 写入）——其后无任何新事件
    sink.append_at(
        "prop-fric-deadbeef",
        "proposal",
        t1,
        EventKind::Proposal(ProposalEventData {
            proposal_id: "prop-fric-deadbeef".into(),
            target_ref: "policy:prop-fric-deadbeef".into(),
            stage: Some(ProposalStage::Approved),
            detail: None,
        }),
    )
    .unwrap();
    drop(sink);
    write_fric_proposals(dir.path());

    let r = build_report(dir.path(), 10).unwrap();
    // 仅已批准且有批准锚点的 prop-fric 进入验证（草稿 prop-fric-cafe0000 无锚点）
    assert_eq!(r.proposal_verifications.len(), 1);
    let v = &r.proposal_verifications[0];
    assert_eq!(v.proposal_id, "prop-fric-deadbeef");
    assert_eq!(v.tool_name, "Bash");
    assert_eq!(v.error_code, "QODER_NONZERO_EXIT");
    assert_eq!((v.before_calls, v.before_friction), (11, 1));
    assert!((v.before_rate.unwrap() - 1.0 / 11.0).abs() < 1e-9);
    assert_eq!((v.after_calls, v.after_friction), (0, 0));
    assert_eq!(v.after_rate, None, "观察期分母 0 → None，绝不以 0% 冒充");
    assert_eq!(v.rate_delta, None);
    assert_eq!(v.verdict, PENDING_BASELINE);
    assert!(v.note.contains("等待新会话"), "{:?}", v.note);

    // 改进表：该行保持 pending_baseline，after 注明已批准+等待观察
    let row = r
        .improvements
        .iter()
        .find(|i| i.evidence_id == "prop-fric-deadbeef")
        .unwrap();
    assert_eq!(row.before_metric, PENDING_BASELINE);
    assert!(row.after_metric.contains("已裁决: approved"));
    assert!(row.after_metric.contains("等待新会话"));
    // 三渲染器不得出现任何收益结论
    let md = render_md(&r);
    assert!(!md.contains("improved"), "无观察期绝不出 improved");
    let html = render_html(&r);
    assert!(!html.contains("improved"));
    let back: AuditReport = serde_json::from_str(&render_json(&r)).unwrap();
    assert_eq!(back.proposal_verifications.len(), 1);
    assert_ver_close(
        &back.proposal_verifications[0],
        &r.proposal_verifications[0],
    );
}

#[test]
fn approved_prop_fric_reconciles_measured_before_after() {
    let dir = tempdir().unwrap();
    let mut sink = TraceSink::open(dir.path().join("trace.jsonl"), "verify-delta").unwrap();
    let t0 = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let t1 = Utc.with_ymd_and_hms(2026, 1, 2, 0, 0, 0).unwrap();
    let t2 = Utc.with_ymd_and_hms(2026, 1, 3, 0, 0, 0).unwrap();
    // 基线期：90 ok + 10 目标摩擦 = 100 次调用 / 10.0%
    for n in 0..90 {
        sink.append_at(
            &format!("b{n}"),
            "step.act",
            t0,
            step_act(&format!("q-b{n}"), "qoder", "Bash"),
        )
        .unwrap();
    }
    for n in 0..10 {
        sink.append_at(
            &format!("bf{n}"),
            "friction.detected",
            t0,
            friction("Bash", "QODER_NONZERO_EXIT"),
        )
        .unwrap();
    }
    // 其他工具的摩擦不得进本提案分母
    sink.append_at(
        "ed0",
        "friction.detected",
        t0,
        friction("Edit", "QODER_TOOL_ERROR"),
    )
    .unwrap();
    // 批准分界
    sink.append_at(
        "prop-fric-deadbeef",
        "proposal",
        t1,
        EventKind::Proposal(ProposalEventData {
            proposal_id: "prop-fric-deadbeef".into(),
            target_ref: "policy:prop-fric-deadbeef".into(),
            stage: Some(ProposalStage::Approved),
            detail: None,
        }),
    )
    .unwrap();
    // 观察期新摄入：98 ok + 2 目标摩擦 = 100 次调用 / 2.0%
    for n in 0..98 {
        sink.append_at(
            &format!("a{n}"),
            "step.act",
            t2,
            step_act(&format!("q-a{n}"), "qoder", "Bash"),
        )
        .unwrap();
    }
    for n in 0..2 {
        sink.append_at(
            &format!("af{n}"),
            "friction.detected",
            t2,
            friction("Bash", "QODER_NONZERO_EXIT"),
        )
        .unwrap();
    }
    drop(sink);
    write_fric_proposals(dir.path());

    let r = build_report(dir.path(), 10).unwrap();
    let v = &r.proposal_verifications[0];
    assert_eq!(
        (v.before_calls, v.before_friction),
        (100, 10),
        "Edit 摩擦不入分母"
    );
    assert!((v.before_rate.unwrap() - 0.10).abs() < 1e-9);
    assert_eq!((v.after_calls, v.after_friction), (100, 2));
    assert!((v.after_rate.unwrap() - 0.02).abs() < 1e-9);
    assert!((v.rate_delta.unwrap() + 0.08).abs() < 1e-9, "Δ=-8.0pp");
    assert_eq!(v.verdict, "improved");
    assert!(v.approved_at.starts_with("2026-01-02T00:00:00"));
    assert!(v.note.contains("实测对比"));

    // 改进表行：pending_baseline 已被实测 X.X% → Y.Y%（ΔZ.Zpp｜n=A/B）替换
    let row = r
        .improvements
        .iter()
        .find(|i| i.evidence_id == "prop-fric-deadbeef")
        .unwrap();
    assert_eq!(row.before_metric, "10.0% → 2.0%｜Δ-8.0pp｜n=100/100");
    assert!(row.after_metric.contains("采纳后验证: improved"));

    // json：verdict 与全字段可反序列化回读
    let json = render_json(&r);
    assert!(json.contains("\"verdict\": \"improved\""));
    let back: AuditReport = serde_json::from_str(&json).unwrap();
    assert_eq!(
        back.proposal_verifications.len(),
        r.proposal_verifications.len()
    );
    assert_ver_close(
        &back.proposal_verifications[0],
        &r.proposal_verifications[0],
    );
    // md/html：实测串入表 + 诚实声明同步；html 零 script/外链
    let md = render_md(&r);
    assert!(md.contains("10.0% → 2.0%｜Δ-8.0pp｜n=100/100"), "{md}");
    assert!(md.contains("采纳后验证（v2.23）"));
    let html = render_html(&r);
    assert!(html.contains("10.0% → 2.0%｜Δ-8.0pp｜n=100/100"));
    assert!(html.contains("采纳后验证（v2.23）"));
    assert!(!html.contains("<script"));
    assert!(!html.contains("http://") && !html.contains("https://"));
    // 未批准草稿维持原口径（pending_baseline｜待人工裁决）
    let draft = r
        .improvements
        .iter()
        .find(|i| i.evidence_id == "prop-fric-cafe0000")
        .unwrap();
    assert_eq!(draft.before_metric, PENDING_BASELINE);
    assert_eq!(draft.after_metric, "待人工裁决");
}

#[test]
fn transition_records_do_not_double_count_proposals() {
    let dir = tempdir().unwrap();
    let mut sink = TraceSink::open(dir.path().join("trace.jsonl"), "verify-dedup").unwrap();
    let t0 = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let t1 = Utc.with_ymd_and_hms(2026, 1, 2, 0, 0, 0).unwrap();
    sink.append_at("b0", "step.act", t0, step_act("q-b0", "qoder", "Bash"))
        .unwrap();
    sink.append_at(
        "bf0",
        "friction.detected",
        t0,
        friction("Bash", "QODER_NONZERO_EXIT"),
    )
    .unwrap();
    sink.append_at(
        "prop-fric-deadbeef",
        "proposal",
        t1,
        EventKind::Proposal(ProposalEventData {
            proposal_id: "prop-fric-deadbeef".into(),
            target_ref: "policy:prop-fric-deadbeef".into(),
            stage: Some(ProposalStage::Approved),
            detail: None,
        }),
    )
    .unwrap();
    drop(sink);
    write_fric_proposals(dir.path());
    // 批准后 journal 追加 transition 记录（状态迁移不是新提案条目）
    use std::io::Write;
    let mut journal = std::fs::OpenOptions::new()
        .append(true)
        .open(dir.path().join("proposals").join("proposals.jsonl"))
        .unwrap();
    for next in ["approved", "applied"] {
        writeln!(
            journal,
            "{{\"op\":\"transition\",\"proposal_id\":\"prop-fric-deadbeef\",\"next\":\"{next}\",\"at\":\"2026-01-02T00:00:00Z\",\"note\":null}}"
        )
        .unwrap();
    }
    drop(journal);

    let r = build_report(dir.path(), 10).unwrap();
    assert_eq!(r.proposals_total, 2, "transition 记录不得虚增提案数");
    assert_eq!(r.proposal_verifications.len(), 1);
    let rows: Vec<_> = r
        .improvements
        .iter()
        .filter(|i| i.evidence_id == "prop-fric-deadbeef")
        .collect();
    assert_eq!(rows.len(), 1, "transition 记录不得复制提案行");
}
