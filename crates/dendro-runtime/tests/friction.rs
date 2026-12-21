//! 摩擦摄入链路测试（docs/03 H.4）：解析/脱敏、verified-only grounding、
//! 30+ 样本批量喂入后 SelfModel sample_sufficient=true、预算触顶仍摄入。

use dendro_proto::{
    find_forbidden_markers, CandidateProposal, Confidence, FrictionType, SuggestedAction,
};
use dendro_runtime::budget::{BudgetGuard, BudgetLimits};
use dendro_runtime::compute::{ComputeBackend, MockBackend};
use dendro_runtime::cycle::{probe, proposed_fact};
use dendro_runtime::friction::{WorkspaceBuilder, SUMMARY_MAX_CHARS};
use dendro_runtime::self_model::{WindowSpec, MIN_SAMPLES};
use dendro_runtime::{
    parse_friction_lines, sanitize, AbortHandle, FrictionIngestor, IngestStats, ReasoningStep,
    SelfModelBuilder, Severity,
};
use dendro_store::{FactStore, TraceStore};
use tempfile::tempdir;

fn conservative_proposal() -> CandidateProposal {
    CandidateProposal {
        proposal_summary: "记录摩擦并建议人工确认".into(),
        premise_ids: vec![],
        missing_slots: vec!["摩擦上下文".into()],
        confidence: Confidence::Low,
        suggested_action: SuggestedAction {
            kind: "log_friction".into(),
            target: None,
            detail: None,
        },
    }
}

#[test]
fn parse_mixed_lines_redacts_skips_and_classifies() {
    let input = "\
2026-12-22T10:00:01 [agentdesk] Error: ui_snapshot timeout after 3000ms

{\"ts\":\"2026-12-22 10:00:02\",\"level\":\"error\",\"tool\":\"qodercli\",\"message\":\"command not found: foo\"}
fetch with authorization: Bearer abc123 failed
note: cache warmed
";
    let records = parse_friction_lines(input);
    assert_eq!(records.len(), 4, "空行必须跳过");

    // 行 1：时间戳 + [source] + 错误关键词 + timeout → channel_unavailable
    let r0 = &records[0];
    assert_eq!(r0.source, "agentdesk");
    assert_eq!(r0.severity, Severity::Error);
    assert_eq!(r0.friction_type, FrictionType::ChannelUnavailable);
    assert_eq!(
        r0.timestamp.unwrap().to_rfc3339(),
        "2026-12-22T10:00:01+00:00"
    );
    assert!(!r0.redacted);
    assert!(r0.summary.contains("timeout"), "{}", r0.summary);

    // 行 2：JSONL，level=error，command not found → missing_primitive
    let r1 = &records[1];
    assert_eq!(r1.source, "qodercli");
    assert_eq!(r1.severity, Severity::Error);
    assert_eq!(r1.friction_type, FrictionType::MissingPrimitive);
    assert_eq!(
        r1.timestamp.unwrap().to_rfc3339(),
        "2026-12-22T10:00:02+00:00"
    );

    // 行 3：凭据行整体脱敏，原文（含 Bearer 值）不得残留
    let r2 = &records[2];
    assert!(r2.redacted, "命中凭据标记必须标 redacted");
    assert!(r2.summary.starts_with("[redacted:"), "{}", r2.summary);
    assert!(!r2.summary.contains("abc123"), "凭据值不得残留");
    assert_eq!(r2.severity, Severity::Error);

    // 行 4：普通操作行 → info
    let r3 = &records[3];
    assert_eq!(r3.severity, Severity::Info);
    assert_eq!(r3.source, "log");

    // 脱敏纪律：所有 summary 必须通过凭据扫描（可直接入快照 / trace）
    for r in &records {
        assert!(
            find_forbidden_markers(&r.summary).is_empty(),
            "summary 仍含凭据标记: {}",
            r.summary
        );
    }

    // 截断纪律：超长行截到 SUMMARY_MAX_CHARS（+省略号 1 字符）
    let long = format!("[tool] {}", "x".repeat(400));
    let recs = parse_friction_lines(&long);
    assert_eq!(recs[0].summary.chars().count(), SUMMARY_MAX_CHARS + 1);
}

#[test]
fn sanitize_replaces_markers_without_retriggering_scan() {
    let (s, redacted) = sanitize("curl -H 'authorization: xyz' --cookie: a=b");
    assert!(redacted);
    assert!(find_forbidden_markers(&s).is_empty(), "{s}");
    assert!(!s.contains("xyz"));

    let (s2, r2) = sanitize("plain\ttext\n");
    assert!(!r2);
    assert_eq!(s2, "plain text", "控制字符替换为空格并 trim");
}

#[test]
fn workspace_builder_only_grounds_verified_trusted_relevant_facts() {
    let dir = tempdir().unwrap();
    let mut facts = FactStore::open(dir.path().join("facts")).unwrap();

    // verified + trusted + 相关（subject 含来源名）→ 必须入选
    let relevant = proposed_fact(
        "host.agentdesk.available",
        "agentdesk",
        "available",
        serde_json::json!(true),
        probe("cmd_exit_zero", "true", None),
    );
    facts.put(&relevant).unwrap();
    facts
        .verify("host.agentdesk.available", chrono::Utc::now(), "probe")
        .unwrap();

    // verified + trusted 但不相关 → 不入选
    let unrelated = proposed_fact(
        "host.ffmpeg.installed",
        "ffmpeg",
        "installed",
        serde_json::json!(true),
        probe("cmd_exit_zero", "true", None),
    );
    facts.put(&unrelated).unwrap();
    facts
        .verify("host.ffmpeg.installed", chrono::Utc::now(), "probe")
        .unwrap();

    // 曾 verified 现已 stale → 不入选
    let stale = proposed_fact(
        "host.agentdesk.stale",
        "agentdesk-old",
        "available",
        serde_json::json!(true),
        probe("cmd_exit_zero", "true", None),
    );
    facts.put(&stale).unwrap();
    facts
        .verify("host.agentdesk.stale", chrono::Utc::now(), "probe")
        .unwrap();
    facts
        .mark_stale("host.agentdesk.stale", "探针不一致", "probe")
        .unwrap();

    // untrusted（人工确认转写后 verified，但 trust 仍 untrusted）→ 绝不入选
    let mut untrusted = proposed_fact(
        "host.agentdesk.note",
        "agentdesk-external-note",
        "documented",
        serde_json::json!(true),
        probe("cmd_exit_zero", "true", None),
    );
    untrusted.source = dendro_proto::FactSource::External;
    untrusted.trust = dendro_proto::Trust::Untrusted;
    facts.put(&untrusted).unwrap();
    facts
        .confirm_by_human("host.agentdesk.note", "human")
        .unwrap();
    facts
        .verify("host.agentdesk.note", chrono::Utc::now(), "human")
        .unwrap();

    // proposed（未 verified）→ 不入选
    let proposed_only = proposed_fact(
        "host.agentdesk.proposed",
        "agentdesk-proposed",
        "maybe",
        serde_json::json!(true),
        probe("cmd_exit_zero", "true", None),
    );
    facts.put(&proposed_only).unwrap();

    let records = parse_friction_lines("[agentdesk] Error: ui_snapshot failed");
    let snapshot = WorkspaceBuilder::build(&records[0], &facts, 2048).unwrap();
    assert_eq!(
        snapshot.grounded_facts,
        vec!["host.agentdesk.available".to_string()],
        "只收 verified+trusted+相关；stale/untrusted/proposed 一律排除"
    );
    assert!(snapshot.validate().is_empty(), "{:?}", snapshot.validate());
    assert_eq!(snapshot.token_budget, 2048);
    assert!(snapshot.current_goal.contains("ui_snapshot failed"));
    assert!(snapshot.trace_id.starts_with("friction-"));
}

#[test]
fn batch_32_records_reach_sample_sufficient_with_exact_stats() {
    let dir = tempdir().unwrap();
    let root = dir.path();

    // 32 条摩擦日志（> MIN_SAMPLES=30）
    let input: String = (0..32)
        .map(|i| format!("[tool-x] error: failure #{i}\n"))
        .collect();
    let records = parse_friction_lines(&input);
    assert_eq!(records.len(), 32);

    let mut ingestor = FrictionIngestor::open(root).unwrap();
    let backend = MockBackend::new("mock", conservative_proposal());
    let mut step = ReasoningStep::open(
        root.join("trace.jsonl"),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits {
            max_calls: Some(30), // 故意小于 32：验证触顶后仍摄入、只拦 L4
            ..BudgetLimits::default()
        }),
    )
    .unwrap();

    let mut stats = IngestStats {
        parsed: records.len(),
        ..Default::default()
    };
    for record in &records {
        let snapshot = ingestor.record_friction(record, 1024).unwrap();
        stats.ingested += 1;
        let report = step.run(&snapshot, &backend).unwrap();
        stats.tally(&report.verdict);
    }

    assert_eq!(stats.ingested, 32, "预算触顶不得影响摩擦摄入");
    assert_eq!(stats.accepted, 30);
    assert_eq!(
        stats.blocked,
        vec![("budget.exceeded".to_string(), 2)],
        "后 2 条 L4 被 K3 拦截"
    );
    assert_eq!(backend.calls(), 30, "拦截后后端不再被调用");

    // SelfModel 派生：32 friction + 30 idea.logged + 2 error = 64 事件 ≥ 30
    let trace = TraceStore::open(root.join("trace.jsonl")).unwrap();
    let report = SelfModelBuilder::new()
        .derive(&trace, &WindowSpec::full_range("self.friction.batch"))
        .unwrap();
    assert_eq!(report.total_events, 64);
    assert!(
        report.sample_sufficient,
        "64 ≥ MIN_SAMPLES({MIN_SAMPLES}) 必须样本充足"
    );
    let tags: std::collections::HashMap<&str, usize> = report
        .tag_counts
        .iter()
        .map(|(t, n)| (t.as_str(), *n))
        .collect();
    assert_eq!(tags["friction.detected"], 32);
    assert_eq!(tags["idea.logged"], 30);
    assert_eq!(tags["error"], 2);
    assert_eq!(
        report.error_classes,
        vec![("budget.exceeded".to_string(), 2)]
    );

    // coverage_gaps：32 条同类摩擦聚成一簇，样本 ≥30 → insufficient=false
    assert_eq!(report.model.coverage_gaps.len(), 1);
    let gap = &report.model.coverage_gaps[0];
    assert_eq!(gap.intent_cluster, "friction.manual_workaround");
    assert_eq!(gap.sample_n, 32);
    assert!(!gap.insufficient);
    assert!(report.model.validate().is_empty());

    // 派生器落盘幂等
    let mut store = dendro_store::SelfModelStore::open(root.join("models.jsonl")).unwrap();
    assert_eq!(
        store.put(&report.model).unwrap(),
        dendro_store::SelfModelPutOutcome::Stored
    );
    let again = SelfModelBuilder::new()
        .derive(&trace, &WindowSpec::full_range("self.friction.batch"))
        .unwrap();
    assert_eq!(
        store.put(&again.model).unwrap(),
        dendro_store::SelfModelPutOutcome::Duplicate
    );
}

#[test]
fn ingested_friction_events_are_scan_clean_in_trace() {
    // 端到端脱敏验证：凭据行摄入后，trace 落盘内容不得含凭据原文
    let dir = tempdir().unwrap();
    let mut ingestor = FrictionIngestor::open(dir.path()).unwrap();
    let records = parse_friction_lines(
        "[curl] failed with api_key=SUPERSECRET and password: hunter2 in header",
    );
    assert_eq!(records.len(), 1);
    ingestor.record_friction(&records[0], 1024).unwrap();

    let raw = std::fs::read_to_string(ingestor.trace_path()).unwrap();
    assert!(!raw.contains("SUPERSECRET"), "trace 不得含凭据原文");
    assert!(!raw.contains("hunter2"), "trace 不得含凭据原文");
    assert!(raw.contains("[redacted:"), "{raw}");
    assert!(raw.contains("friction.detected"));

    // 事件本身能过 TraceStore 重开校验（validate 全量重跑）
    let reopened = TraceStore::open(ingestor.trace_path()).unwrap();
    assert_eq!(reopened.len(), 1);
}

#[test]
fn backend_trait_object_safety_guard() {
    // 保守提案必须能过硬校验（mock 后端离线恒 Accepted 的前提）
    let p = conservative_proposal();
    assert!(p.validate().is_empty(), "{:?}", p.validate());
    let b: &dyn ComputeBackend = &MockBackend::new("mock", p);
    assert_eq!(b.name(), "mock");
}
