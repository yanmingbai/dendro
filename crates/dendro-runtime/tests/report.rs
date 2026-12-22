//! H.12 审计对比面板离线测试：空 root 诚实零值、混合事件精确聚合、
//! 三渲染器有效性与 HTML 转义防护、只读保证（账本逐字节不变）。

use std::path::Path;

use dendro_proto::{
    Blame, Confidence, ErrorData, EventKind, FailureClass, FrictionDetectedData, FrictionType,
    IdeaLoggedData, StepActData, StepObserveData, StepStatus, TaskEndData, TaskStatus,
    UserFeedback,
};
use dendro_runtime::report::{
    build_report, render_html, render_json, render_md, AuditReport, PENDING_BASELINE,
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
