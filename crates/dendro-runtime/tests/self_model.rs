//! SelfModel 派生器测试（docs/03 E.2 派生口径 v2.4）：
//! 空/极少样本显式 insufficient、混合事件精确聚合、可复算逐字节一致、同 window 冲突拦截。

use chrono::{DateTime, Utc};
use dendro_proto::{
    Actor, Blame, Cost, ErrorData, EventKind, FactChange, FactCommittedData, FactProbeResult,
    FactProbedData, FactProposedData, FactSource, FactStaleData, FailureClass,
    FrictionDetectedData, FrictionType, IdeaLoggedData, Probe, StepActData, StepStatus, TraceEvent,
    Trust, VerifyOutcome, VerifyResult, SCHEMA_VERSION, SEMCONV_VERSION,
};
use dendro_runtime::self_model::{WindowSpec, MIN_SAMPLES};
use dendro_runtime::SelfModelBuilder;
use dendro_store::{SelfModelPutOutcome, SelfModelStore, StoreError, TraceStore};
use tempfile::tempdir;

const HASH64: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn ts(i: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_797_000_000 + i, 0).unwrap()
}

fn ev(id: &str, i: i64, kind: EventKind) -> TraceEvent {
    TraceEvent {
        event_id: id.into(),
        ts_wall: ts(i),
        ts_mono_ms: (1_797_000_000_000 + i * 1000) as u64,
        trace_id: Some("trace-sm".into()),
        task_id: Some("task-1".into()),
        session_id: None,
        actor: Actor::Daemon,
        host: "test-host".into(),
        schema_version: SCHEMA_VERSION.into(),
        semconv_version: SEMCONV_VERSION.into(),
        trust: Trust::Trusted,
        kind,
    }
}

fn step_act(
    cap: &str,
    channel: &str,
    ok: bool,
    ms: u64,
    tokens: Option<u64>,
    verify_fail: bool,
) -> EventKind {
    EventKind::StepAct(StepActData {
        step_id: format!("s-{cap}-{ms}"),
        capability: cap.into(),
        channel: channel.into(),
        action: "click".into(),
        params_redacted: None,
        state_hash_before: None,
        state_hash_after: None,
        status: if ok {
            StepStatus::Ok
        } else {
            StepStatus::Failed
        },
        verify: Some(VerifyResult {
            result: if verify_fail {
                VerifyOutcome::Fail
            } else {
                VerifyOutcome::Pass
            },
            evidence: None,
            confidence: None,
        }),
        duration_ms: ms,
        tokens_est: tokens,
        retry: 0,
    })
}

fn probe() -> Probe {
    Probe {
        kind: "file_exists".into(),
        spec: "/tmp/x".into(),
        timeout_ms: Some(1000),
        parse: None,
    }
}

fn mixed_events() -> Vec<TraceEvent> {
    vec![
        // step.act ×4：demo-task@v1 三条（2 ok 1 failed+verify_fail）+ 一条无版本引用（跳过能力统计）
        ev(
            "e01",
            1,
            step_act("demo-task@v1", "cli", true, 100, Some(10), false),
        ),
        ev(
            "e02",
            2,
            step_act("demo-task@v1", "a11y", true, 200, None, false),
        ),
        ev(
            "e03",
            3,
            step_act("demo-task@v1", "cli", false, 300, Some(30), true),
        ),
        ev(
            "e04",
            4,
            step_act("loose-task", "cli", true, 50, None, false),
        ),
        // friction ×1
        ev(
            "e05",
            5,
            EventKind::FrictionDetected(FrictionDetectedData {
                friction_type: FrictionType::MissingPrimitive,
                wanted: "批量重命名".into(),
                workaround_cost: Some(Cost::default()),
                frequency: Some(3),
                feasible_path: None,
                tier_feasible: None,
                step_id: None,
            }),
        ),
        // fact 闭环：proposed 1、probed 2、committed 1（New）、stale 1
        ev(
            "e06",
            6,
            EventKind::FactProposed(FactProposedData {
                fact_id: "host.demo.file".into(),
                subject: "demo:file".into(),
                predicate: "file_exists".into(),
                value_redacted: Some(serde_json::json!(true)),
                value_sha256: None,
                probe_ref: "file_exists#abc".into(),
                source: FactSource::Probe,
            }),
        ),
        ev(
            "e07",
            7,
            EventKind::FactProbed(FactProbedData {
                fact_id: "host.demo.file".into(),
                probe: probe(),
                result: FactProbeResult::Match,
                evidence_hash: HASH64.into(),
                duration_ms: 1,
            }),
        ),
        ev(
            "e08",
            8,
            EventKind::FactCommitted(FactCommittedData {
                fact_id: "host.demo.file".into(),
                version: "v-hash".into(),
                change: FactChange::New,
                last_verified: ts(8),
                source_trace: None,
            }),
        ),
        ev(
            "e09",
            9,
            EventKind::FactProbed(FactProbedData {
                fact_id: "host.demo.file".into(),
                probe: probe(),
                result: FactProbeResult::Mismatch,
                evidence_hash: HASH64.into(),
                duration_ms: 1,
            }),
        ),
        ev(
            "e10",
            10,
            EventKind::FactStale(FactStaleData {
                fact_id: "host.demo.file".into(),
                expected: serde_json::json!(true),
                observed: serde_json::json!({"summary": "missing"}),
                detected_at: ts(10),
                evidence_hash: HASH64.into(),
                dependent: vec!["demo-dependent".into()],
            }),
        ),
        // idea.logged ×3：两条可解析（同后端）+ 一条解析不出计量
        ev(
            "e11",
            11,
            EventKind::IdeaLogged(IdeaLoggedData {
                content_redacted:
                    "backend=mock-strong tokens_used=100 duration_ms=5 verdict=accepted | 摘要一"
                        .into(),
                step_id: None,
                friction_ref: None,
            }),
        ),
        ev(
            "e12",
            12,
            EventKind::IdeaLogged(IdeaLoggedData {
                content_redacted:
                    "backend=mock-strong tokens_used=200 duration_ms=7 verdict=accepted | 摘要二"
                        .into(),
                step_id: None,
                friction_ref: None,
            }),
        ),
        ev(
            "e13",
            13,
            EventKind::IdeaLogged(IdeaLoggedData {
                content_redacted: "随手想法：没有计量前缀".into(),
                step_id: None,
                friction_ref: None,
            }),
        ),
        // error ×4：三种 class
        ev(
            "e14",
            14,
            EventKind::Error(ErrorData {
                class: "budget.exceeded".into(),
                message: "steps 触顶".into(),
                blame: Blame::Env,
                failure_class: FailureClass::CommandEnvError,
                loss_est_ms: 0,
                loss_est_tokens: 0,
            }),
        ),
        ev(
            "e15",
            15,
            EventKind::Error(ErrorData {
                class: "budget.exceeded".into(),
                message: "tokens 触顶".into(),
                blame: Blame::Env,
                failure_class: FailureClass::CommandEnvError,
                loss_est_ms: 0,
                loss_est_tokens: 0,
            }),
        ),
        ev(
            "e16",
            16,
            EventKind::Error(ErrorData {
                class: "aborted".into(),
                message: "K1 中止".into(),
                blame: Blame::Human,
                failure_class: FailureClass::HumanWait,
                loss_est_ms: 0,
                loss_est_tokens: 0,
            }),
        ),
        ev(
            "e17",
            17,
            EventKind::Error(ErrorData {
                class: "output.hallucinated_premise".into(),
                message: "引用了 ghost.fact".into(),
                blame: Blame::Step,
                failure_class: FailureClass::ModelMisunderstanding,
                loss_est_ms: 0,
                loss_est_tokens: 0,
            }),
        ),
    ]
}

fn write_trace(path: &std::path::Path, events: &[TraceEvent]) {
    let mut text = String::new();
    for e in events {
        text.push_str(&serde_json::to_string(e).unwrap());
        text.push('\n');
    }
    std::fs::write(path, text).unwrap();
}

#[test]
fn empty_and_tiny_traces_mark_insufficient_but_stay_valid() {
    let dir = tempdir().unwrap();

    // 空 trace
    let trace = TraceStore::open(dir.path().join("empty.jsonl")).unwrap();
    let report = SelfModelBuilder::new()
        .derive(&trace, &WindowSpec::full_range("self.empty"))
        .unwrap();
    assert_eq!(report.total_events, 0);
    assert!(!report.sample_sufficient);
    assert_eq!(report.fact_cycle.pass_ratio, None, "无样本不脑补比例");
    assert!(report.model.validate().is_empty());
    assert_eq!(
        report.model.derived_at,
        DateTime::UNIX_EPOCH,
        "空窗口取 UNIX epoch（确定性）"
    );
    assert_eq!(report.model.source_window.trace_count, 0);

    // 极少样本：条目级 insufficient 必须显式标注，且仍能落盘
    let tiny = vec![ev(
        "t1",
        1,
        step_act("tiny-cap@v1", "cli", true, 10, None, false),
    )];
    write_trace(&dir.path().join("tiny.jsonl"), &tiny);
    let trace = TraceStore::open(dir.path().join("tiny.jsonl")).unwrap();
    let report = SelfModelBuilder::new()
        .derive(&trace, &WindowSpec::full_range("self.tiny"))
        .unwrap();
    assert_eq!(report.total_events, 1);
    assert!(!report.sample_sufficient, "1 < MIN_SAMPLES({MIN_SAMPLES})");
    let cap = &report.model.capabilities[0];
    assert_eq!(cap.runs, 1);
    assert!(cap.insufficient, "runs < 30 必须显式标 insufficient");
    assert!(report.model.validate().is_empty());

    let mut store = SelfModelStore::open(dir.path().join("models.jsonl")).unwrap();
    assert_eq!(
        store.put(&report.model).unwrap(),
        SelfModelPutOutcome::Stored
    );
}

#[test]
fn mixed_events_aggregate_exactly() {
    let dir = tempdir().unwrap();
    write_trace(&dir.path().join("trace.jsonl"), &mixed_events());
    let trace = TraceStore::open(dir.path().join("trace.jsonl")).unwrap();
    let report = SelfModelBuilder::new()
        .derive(&trace, &WindowSpec::full_range("self.mix"))
        .unwrap();

    // 总量与标签计数
    assert_eq!(report.total_events, 17);
    let tags: std::collections::HashMap<&str, usize> = report
        .tag_counts
        .iter()
        .map(|(t, n)| (t.as_str(), *n))
        .collect();
    assert_eq!(tags["step.act"], 4);
    assert_eq!(tags["friction.detected"], 1);
    assert_eq!(tags["fact.proposed"], 1);
    assert_eq!(tags["fact.probed"], 2);
    assert_eq!(tags["fact.committed"], 1);
    assert_eq!(tags["fact.stale"], 1);
    assert_eq!(tags["idea.logged"], 3);
    assert_eq!(tags["error"], 4);

    // fact 闭环
    assert_eq!(report.fact_cycle.proposed, 1);
    assert_eq!(report.fact_cycle.probed, 2);
    assert_eq!(report.fact_cycle.committed, 1);
    assert_eq!(report.fact_cycle.committed_noop, 0);
    assert_eq!(report.fact_cycle.stale, 1);
    assert_eq!(report.fact_cycle.pass_ratio, Some(0.5));

    // L4 计量：同后端聚合 + 解析失败显式计数
    assert_eq!(report.l4_calls.len(), 1);
    assert_eq!(report.l4_calls[0].backend, "mock-strong");
    assert_eq!(report.l4_calls[0].calls, 2);
    assert_eq!(report.l4_calls[0].tokens_used, 300);
    assert_eq!(report.l4_calls[0].duration_ms_total, 12);
    assert_eq!(report.l4_unparsed, 1);

    // 错误分类分布（升序）
    assert_eq!(
        report.error_classes,
        vec![
            ("aborted".to_string(), 1),
            ("budget.exceeded".to_string(), 2),
            ("output.hallucinated_premise".to_string(), 1),
        ]
    );

    // SelfModel 契约字段
    let m = &report.model;
    assert!(m.validate().is_empty(), "{:?}", m.validate());
    assert_eq!(m.id, "self.mix");
    assert_eq!(m.derived_at, ts(17), "derived_at := window.to_ts");
    assert_eq!(m.source_window.from_ts, ts(1));
    assert_eq!(m.source_window.trace_count, 17);

    // capabilities：无 @version 的 loose-task 被跳过
    assert_eq!(m.capabilities.len(), 1);
    let cap = &m.capabilities[0];
    assert_eq!(cap.capability_id, "demo-task");
    assert_eq!(cap.version, "v1");
    assert_eq!(cap.runs, 3);
    assert!((cap.success_rate - 2.0 / 3.0).abs() < 1e-12);
    assert_eq!(cap.failure_modes, vec!["failed", "verify_fail"]);
    let cost = cap.avg_cost.as_ref().unwrap();
    assert_eq!(cost.time_ms, 200, "(100+200+300)/3");
    assert_eq!(cost.tokens, 20, "(10+30)/2，None 不计入分母");
    assert!(cap.insufficient);

    // channels：cli 含无版本事件（3 条 2 ok，p50 下中位=100），a11y 1 条
    let cli = m.channels.iter().find(|c| c.channel_id == "cli").unwrap();
    assert_eq!(cli.p50_ms, 100);
    assert!((cli.success_rate - 2.0 / 3.0).abs() < 1e-12);
    let a11y = m.channels.iter().find(|c| c.channel_id == "a11y").unwrap();
    assert_eq!(a11y.p50_ms, 200);
    assert_eq!(a11y.success_rate, 1.0);

    // coverage_gaps：摩擦按类型聚类，使用精度无数据留空
    assert_eq!(m.coverage_gaps.len(), 1);
    assert_eq!(
        m.coverage_gaps[0].intent_cluster,
        "friction.missing_primitive"
    );
    assert_eq!(m.coverage_gaps[0].sample_n, 1);
    assert_eq!(m.coverage_gaps[0].actual_usage_accuracy, None);
    assert!(m.coverage_gaps[0].insufficient);

    // corruptions：fact.stale + output.hallucinated_premise，各带证据事件 id
    assert_eq!(m.corruptions.len(), 2);
    assert_eq!(m.corruptions[0].capability_id, "host.demo.file");
    assert_eq!(m.corruptions[0].evidence_trace_ids, vec!["e10"]);
    assert_eq!(m.corruptions[1].capability_id, "l4.output");
    assert_eq!(m.corruptions[1].evidence_trace_ids, vec!["e17"]);
}

#[test]
fn derivation_is_byte_identical_and_store_idempotent() {
    let dir = tempdir().unwrap();
    write_trace(&dir.path().join("trace.jsonl"), &mixed_events());
    let trace = TraceStore::open(dir.path().join("trace.jsonl")).unwrap();
    let builder = SelfModelBuilder::new();
    let window = WindowSpec::full_range("self.repro");

    let r1 = builder.derive(&trace, &window).unwrap();
    let r2 = builder.derive(&trace, &window).unwrap();
    assert_eq!(
        serde_json::to_vec(&r1.model).unwrap(),
        serde_json::to_vec(&r2.model).unwrap(),
        "同 window + 同 trace 必须逐字节一致（可复算）"
    );

    let mut store = SelfModelStore::open(dir.path().join("models.jsonl")).unwrap();
    assert_eq!(store.put(&r1.model).unwrap(), SelfModelPutOutcome::Stored);
    assert_eq!(
        store.put(&r2.model).unwrap(),
        SelfModelPutOutcome::Duplicate,
        "再次派生写入必须幂等，不得报 Conflict"
    );
}

#[test]
fn modified_trace_same_window_triggers_conflict() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("trace.jsonl");
    write_trace(&path, &mixed_events());

    let trace = TraceStore::open(&path).unwrap();
    let window = WindowSpec::full_range("self.conflict");
    let before = SelfModelBuilder::new().derive(&trace, &window).unwrap();
    let mut store = SelfModelStore::open(dir.path().join("models.jsonl")).unwrap();
    store.put(&before.model).unwrap();
    drop(trace);

    // 人为篡改一条事件内容（保持事件数与时间边界不变 → source_window 相同）
    let text = std::fs::read_to_string(&path).unwrap();
    let tampered = text.replacen("\"status\":\"ok\"", "\"status\":\"failed\"", 1);
    assert_ne!(text, tampered, "篡改必须实际生效");
    std::fs::write(&path, tampered).unwrap();

    let trace = TraceStore::open(&path).unwrap();
    let after = SelfModelBuilder::new().derive(&trace, &window).unwrap();
    assert_eq!(
        after.model.source_window, before.model.source_window,
        "窗口（含 trace_count）不变，才构成同 window 冲突场景"
    );
    assert_ne!(after.model, before.model);
    let err = store.put(&after.model).unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err}");
}

#[test]
fn bad_window_label_is_rejected_by_contract() {
    let dir = tempdir().unwrap();
    let trace = TraceStore::open(dir.path().join("trace.jsonl")).unwrap();
    let err = SelfModelBuilder::new()
        .derive(&trace, &WindowSpec::full_range("Bad Label"))
        .unwrap_err();
    assert!(matches!(err, StoreError::Invalid { .. }), "{err}");
}

#[test]
fn explicit_window_bounds_filter_events() {
    let dir = tempdir().unwrap();
    write_trace(&dir.path().join("trace.jsonl"), &mixed_events());
    let trace = TraceStore::open(dir.path().join("trace.jsonl")).unwrap();
    // 只取前 10 条事件的时间窗
    let window = WindowSpec {
        label: "self.slice".into(),
        from: Some(ts(1)),
        to: Some(ts(10)),
    };
    let report = SelfModelBuilder::new().derive(&trace, &window).unwrap();
    assert_eq!(report.total_events, 10);
    assert_eq!(report.model.source_window.trace_count, 10);
    assert_eq!(report.model.derived_at, ts(10));
    assert!(report.error_classes.is_empty(), "error 事件都在窗口外");
}

// ---------------------------------------------------------------------------
// v2.10 任务 2：actual_usage_accuracy 确定性数据源（dispatch step.act vs error(tool.*)）
// ---------------------------------------------------------------------------

fn tool_error(id: &str, i: i64, class: &str) -> TraceEvent {
    ev(
        id,
        i,
        EventKind::Error(ErrorData {
            class: class.into(),
            message: format!("{class} 触发"),
            blame: Blame::Step,
            failure_class: FailureClass::MissingTool,
            loss_est_ms: 0,
            loss_est_tokens: 0,
        }),
    )
}

#[test]
fn tool_usage_accuracy_counts_dispatch_success_over_dispatch_plus_tool_errors() {
    let dir = tempdir().unwrap();
    let mut events = vec![
        // 分母内成功：dispatch 通道 step.act ×3（其中 1 条 status=failed 计失败）
        ev(
            "t01",
            1,
            step_act("tool.math.eval", "dispatch", true, 0, Some(0), false),
        ),
        ev(
            "t02",
            2,
            step_act("tool.time.diff", "dispatch", true, 1, Some(0), false),
        ),
        ev(
            "t03",
            3,
            step_act("tool.text.sha256", "dispatch", false, 1, Some(0), false),
        ),
        // 失败/拒绝：error(class 以 tool. 开头) ×2
        tool_error("t04", 4, "tool.handler_error"),
        tool_error("t05", 5, "tool.unknown_target"),
        // 干扰项：非 dispatch 通道 step.act 与非 tool. 错误一律不计
        ev(
            "t06",
            6,
            step_act("demo-task@v1", "cli", true, 9, None, false),
        ),
        tool_error("t07", 7, "budget.exceeded"),
        // 摩擦只贡献缺口样本数，不重复计负
        ev(
            "t08",
            8,
            EventKind::FrictionDetected(FrictionDetectedData {
                friction_type: FrictionType::MissingPrimitive,
                wanted: "ncdu".into(),
                workaround_cost: None,
                frequency: None,
                feasible_path: None,
                tier_feasible: None,
                step_id: None,
            }),
        ),
    ];
    write_trace(&dir.path().join("trace.jsonl"), &events);
    let trace = TraceStore::open(dir.path().join("trace.jsonl")).unwrap();
    let report = SelfModelBuilder::new()
        .derive(&trace, &WindowSpec::full_range("self.toolusage"))
        .unwrap();

    // 分子/分母保留供复算：success=2（t01,t02），failure=3（t03 + 两条 tool.* error）
    assert_eq!(report.tool_usage.success, 2);
    assert_eq!(report.tool_usage.failure, 3);
    assert_eq!(report.tool_usage.total(), 5);
    let acc = report.tool_usage.accuracy().expect("有样本必须给出比率");
    assert!((acc - 0.4).abs() < 1e-12, "{acc}");

    // 写入 SelfModel 对应统计字段（E.2 口径 = 实际使用精度）
    assert_eq!(report.model.coverage_gaps.len(), 1);
    let gap = &report.model.coverage_gaps[0];
    assert_eq!(gap.intent_cluster, "friction.missing_primitive");
    assert_eq!(gap.sample_n, 1, "friction 不重复计入分母");
    assert_eq!(gap.actual_usage_accuracy, Some(acc));
    assert!(report.model.validate().is_empty());

    // 确定性：同 trace 同窗口重导逐字节一致
    events.sort_by_key(|e| e.event_id.clone());
    let r2 = SelfModelBuilder::new()
        .derive(&trace, &WindowSpec::full_range("self.toolusage"))
        .unwrap();
    assert_eq!(r2.tool_usage, report.tool_usage);
    assert_eq!(r2.model, report.model);
}

#[test]
fn tool_usage_accuracy_stays_explicit_none_without_samples() {
    let dir = tempdir().unwrap();
    // 只有摩擦事件：零工具调用样本 → 显式 None，绝不填 0.0/1.0 冒充真实值
    let events = vec![ev(
        "u01",
        1,
        EventKind::FrictionDetected(FrictionDetectedData {
            friction_type: FrictionType::ManualWorkaround,
            wanted: "手动复制".into(),
            workaround_cost: None,
            frequency: None,
            feasible_path: None,
            tier_feasible: None,
            step_id: None,
        }),
    )];
    write_trace(&dir.path().join("trace.jsonl"), &events);
    let trace = TraceStore::open(dir.path().join("trace.jsonl")).unwrap();
    let report = SelfModelBuilder::new()
        .derive(&trace, &WindowSpec::full_range("self.nosamples"))
        .unwrap();

    assert_eq!(report.tool_usage.total(), 0);
    assert_eq!(report.tool_usage.accuracy(), None);
    assert_eq!(report.model.coverage_gaps[0].actual_usage_accuracy, None);
    assert!(report.model.coverage_gaps[0].insufficient);
    assert!(report.model.validate().is_empty());
}
