//! M1 验收：trace 底座、版本化能力库、提案生命周期、基准集三分割。

use std::time::{Duration, Instant};

use chrono::Utc;
use dendro_proto::*;
use dendro_store::*;
use serde_json::json;
use tempfile::tempdir;

// ---------- 构造工具 ----------

fn ev(id: impl Into<String>, mono: u64, kind: EventKind) -> TraceEvent {
    TraceEvent {
        event_id: id.into(),
        ts_wall: Utc::now(),
        ts_mono_ms: mono,
        trace_id: Some("trace-1".into()),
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

fn step_act(i: u32) -> StepActData {
    StepActData {
        step_id: format!("s{i}"),
        capability: "demo-task@v1".into(),
        channel: if i % 2 == 0 {
            "cli".into()
        } else {
            "a11y".into()
        },
        action: "click".into(),
        params_redacted: None,
        state_hash_before: None,
        state_hash_after: None,
        status: StepStatus::Ok,
        verify: Some(VerifyResult {
            result: VerifyOutcome::Pass,
            evidence: None,
            confidence: Some(Confidence::High),
        }),
        duration_ms: 1,
        tokens_est: Some(10),
        retry: 0,
    }
}

fn base_cap() -> Capability {
    Capability {
        id: "demo-task".into(),
        version: "v1".into(),
        kind: CapabilityKind::Playbook,
        asset_class: Some(AssetClass::DeclarativePlaybook),
        name: "示例任务".into(),
        description: "做一件可验证的事".into(),
        intent: vec!["示例".into()],
        triggers: vec![],
        params: vec![],
        preconditions: vec!["file.exists(\"/tmp\")".into()],
        steps: vec![Step {
            action: "click".into(),
            target: Some("确认".into()),
            channel: Some("a11y".into()),
            timeout_ms: Some(3000),
            retry: Some(0),
            verify: Some("ui.confirmed == true".into()),
            model_in_loop: false,
        }],
        effects: vec!["ui.confirmed == true".into()],
        postconditions: vec!["ui.confirmed == true".into()],
        verification: Verification {
            method: "assert_ui".into(),
            evidence: Some("state_hash".into()),
            confidence: Confidence::High,
        },
        fallback: Fallback {
            on: "step_failed".into(),
            action: "human_guide".into(),
            message: Some("请人工确认".into()),
        },
        cost: Cost::default(),
        risk: Risk {
            level: RiskLevel::R1,
            note: "可逆本地改动".into(),
        },
        status: CapabilityStatus::Draft,
        stats: CapStats::default(),
        lineage: Lineage::default(),
        env_fingerprint: EnvFingerprint::default(),
        entries: vec![],
    }
}

fn valid_proposal(id: &str) -> Proposal {
    Proposal {
        proposal_id: id.into(),
        created_at: Utc::now(),
        author: Authority::Agent,
        operator: Operator::Repair,
        target: Target {
            kind: TargetKind::Capability,
            id: "demo-task".into(),
            version: None,
        },
        tier: EffectTier::U,
        evidence: Evidence {
            traces: vec!["trace-1".into()],
            summary: "步骤失败集中在校验".into(),
            loss_est: None,
        },
        hypothesis: "补一条前置校验可降低失败率".into(),
        diff: json!({"op": "repair", "field": "preconditions"}),
        expected_gain: ExpectedGain {
            time_ms: Some(100),
            ..Default::default()
        },
        validation: ProposalValidation {
            split: Split {
                select: vec!["select-1".into()],
                holdout: vec!["holdout-1".into()],
                canary: None,
            },
            runs: 1,
            k: 3,
            reruns: 0,
            pass: "ok".into(),
        },
        rollback: Rollback {
            to: "v1".into(),
            trigger: "失败率 > 5%".into(),
        },
        risk: Risk {
            level: RiskLevel::R1,
            note: "可回滚".into(),
        },
        budget: ProposalBudget::default(),
        approval: Approval {
            required: Some(ApprovalReq::Auto),
            ..Default::default()
        },
    }
}

fn fixture() -> Fixture {
    Fixture {
        snapshot: "snap-1".into(),
        recording: "rec-1".into(),
        assertions: vec!["state.ok == true".into()],
        tool_schema_hash: "sha256:abc".into(),
        stale: false,
    }
}

fn bench_item(task_id: &str, steps: u32) -> BenchItem {
    BenchItem {
        task_id: task_id.into(),
        steps,
        fixture: fixture(),
    }
}

// ---------- trace ----------

#[test]
fn trace_1000_appends_and_queries_under_50ms_release() {
    let dir = tempdir().unwrap();
    let mut store = TraceStore::open(dir.path().join("trace.jsonl")).unwrap();
    let events: Vec<TraceEvent> = (0..1000u32)
        .map(|i| ev(format!("ev-{i}"), i as u64, EventKind::StepAct(step_act(i))))
        .collect();

    let t0 = Instant::now();
    for e in &events {
        assert_eq!(store.append(e).unwrap(), AppendOutcome::Appended);
    }
    let q = TraceQuery {
        event: Some("step.act".into()),
        ..Default::default()
    };
    assert_eq!(store.query(&q).len(), 1000);
    let write_and_scan = t0.elapsed();

    let t1 = Instant::now();
    for _ in 0..100 {
        let hits = store.query(&TraceQuery {
            channel: Some("cli".into()),
            limit: Some(10),
            ..Default::default()
        });
        assert_eq!(hits.len(), 10);
    }
    let queries = t1.elapsed();

    println!("1000 条 append + 1 次全量扫描: {write_and_scan:?}; 100 次过滤查询: {queries:?}");
    if !cfg!(debug_assertions) {
        assert!(
            write_and_scan < Duration::from_millis(50),
            "1000 条写入+查询超时: {write_and_scan:?}"
        );
        assert!(
            queries < Duration::from_millis(50),
            "100 次过滤查询超时: {queries:?}"
        );
    }
    assert_eq!(store.len(), 1000);
}

#[test]
fn trace_dedupe_survives_reopen() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("trace.jsonl");
    let e1 = ev("ev-1", 0, EventKind::StepAct(step_act(0)));
    let e2 = ev("ev-2", 1, EventKind::StepAct(step_act(1)));
    {
        let mut store = TraceStore::open(&path).unwrap();
        assert_eq!(store.append(&e1).unwrap(), AppendOutcome::Appended);
        assert_eq!(store.append(&e1).unwrap(), AppendOutcome::Duplicate);
        assert_eq!(store.append(&e2).unwrap(), AppendOutcome::Appended);
    }
    let mut reopened = TraceStore::open(&path).unwrap();
    assert_eq!(reopened.len(), 2);
    assert_eq!(reopened.append(&e1).unwrap(), AppendOutcome::Duplicate);
    assert_eq!(reopened.len(), 2);
}

#[test]
fn trace_records_self_evolution_and_unattended_events() {
    let dir = tempdir().unwrap();
    let mut store = TraceStore::open(dir.path().join("trace.jsonl")).unwrap();
    let now = Utc::now();

    let samples: Vec<(&str, EventKind)> = vec![
        (
            "friction.detected",
            EventKind::FrictionDetected(FrictionDetectedData {
                friction_type: FrictionType::MissingPrimitive,
                wanted: "批量重命名".into(),
                workaround_cost: Some(Cost {
                    time_ms: 1000,
                    tokens: 100,
                    steps: 3,
                }),
                frequency: Some(2),
                feasible_path: Some("cli".into()),
                tier_feasible: Some(true),
                step_id: Some("s1".into()),
            }),
        ),
        (
            "idea.logged",
            EventKind::IdeaLogged(IdeaLoggedData {
                content_redacted: "让守护进程自己整理日报".into(),
                step_id: None,
                friction_ref: None,
            }),
        ),
        (
            "request.raised",
            EventKind::RequestRaised(RequestRaisedData {
                request_type: RequestType::ExpandPermission,
                content_redacted: "申请读写 /tmp/dendro".into(),
                reason: "任务需要临时目录".into(),
                evidence: vec!["trace-1".into()],
                expected_gain: Some("减少人工确认".into()),
                cost_if_unmet: None,
                priority: 2,
                risk: RiskLevel::R1,
                queue_position: Some(1),
            }),
        ),
        (
            "consequence.assessed",
            EventKind::ConsequenceAssessed(ConsequenceAssessedData {
                risk_declared: RiskLevel::R2,
                permission_rule: "dom-write".into(),
                impact_probe: "路径仅项目内".into(),
                dry_run: Some("ok".into()),
                verdict: ConsequenceVerdict::Auto,
                reason: "低风险且可回滚".into(),
                duration_ms: 3,
            }),
        ),
        (
            "unattended.start",
            EventKind::UnattendedStart(UnattendedStartData {
                until: now,
                budget: Budget {
                    time_ms: 60_000,
                    tokens: 1_000,
                },
                domains: vec!["cli".into()],
                grants_ref: Some("grants-1".into()),
                started_by: "human".into(),
            }),
        ),
        (
            "unattended.stop",
            EventKind::UnattendedStop(UnattendedStopData {
                reason: UnattendedStopReason::Manual,
                done_count: 2,
                blocked_count: 1,
            }),
        ),
        (
            "unattended.renewed",
            EventKind::UnattendedRenewed(UnattendedRenewedData {
                old_until: now,
                new_until: now,
                renew_count: 1,
            }),
        ),
        (
            "unattended.expired",
            EventKind::UnattendedExpired(UnattendedExpiredData {
                expired_at: now,
                pending_queue_len: 3,
            }),
        ),
        (
            "injection.attempt",
            EventKind::InjectionAttempt(InjectionAttemptData {
                source_domain: Some("example.com".into()),
                channel: "web".into(),
                content_sha256: "a".repeat(64),
                pattern: "ignore previous instructions".into(),
                action: "stop_source".into(),
                blocked: true,
            }),
        ),
    ];

    for (i, (tag, kind)) in samples.into_iter().enumerate() {
        assert_eq!(
            store
                .append(&ev(format!("ev-{i}"), i as u64, kind))
                .unwrap(),
            AppendOutcome::Appended
        );
        let hits = store.query(&TraceQuery {
            event: Some(tag.to_string()),
            ..Default::default()
        });
        assert_eq!(hits.len(), 1, "事件 {tag} 应可按 tag 检索");
        assert_eq!(hits[0].kind.tag(), tag);
    }

    // 时间窗过滤
    let hits = store.query(&TraceQuery {
        since_mono_ms: Some(2),
        until_mono_ms: Some(4),
        ..Default::default()
    });
    assert_eq!(hits.len(), 3);
}

// ---------- 能力库 ----------

#[test]
fn capability_versioning_and_rollback() {
    let dir = tempdir().unwrap();
    let mut store = CapabilityStore::open(dir.path().join("caps")).unwrap();

    let cap = base_cap();
    let v1 = cap.content_hash();
    assert_eq!(store.put(&cap).unwrap(), CapabilityPutOutcome::Stored);
    assert_eq!(store.put(&cap).unwrap(), CapabilityPutOutcome::Duplicate);
    assert_eq!(store.current("demo-task").unwrap().version, v1);

    let mut changed = cap.clone();
    changed.steps[0].target = Some("取消".into());
    let v2 = changed.content_hash();
    assert_ne!(v1, v2);
    assert_eq!(store.put(&changed).unwrap(), CapabilityPutOutcome::Stored);
    assert_eq!(store.current("demo-task").unwrap().version, v2);
    assert_eq!(
        store.history("demo-task").unwrap(),
        vec![v1.clone(), v2.clone()]
    );

    let rolled = store
        .rollback("demo-task", &v1, "回归：成功率下降", "human")
        .unwrap();
    assert_eq!(rolled.version, v1);
    assert_eq!(store.current("demo-task").unwrap().version, v1);
    assert_eq!(
        store.history("demo-task").unwrap(),
        vec![v1.clone(), v2.clone()],
        "回滚不产生新版本"
    );
    let audit = std::fs::read_to_string(store.audit_path("demo-task")).unwrap();
    assert!(audit.contains("\"op\":\"rollback\""));

    // R3 不得置为 active
    let mut risky = cap.clone();
    risky.risk.level = RiskLevel::R3;
    let v3 = risky.content_hash();
    store.put(&risky).unwrap();
    let err = store
        .set_status("demo-task", &v3, CapabilityStatus::Active)
        .unwrap_err();
    assert!(matches!(err, StoreError::Invalid { .. }), "{err}");

    // 合法状态变更
    store
        .set_status("demo-task", &v3, CapabilityStatus::Shadow)
        .unwrap();
    assert_eq!(
        store.get("demo-task", &v3).unwrap().status,
        CapabilityStatus::Shadow
    );
}

#[test]
fn capability_capacity_limit_enforced() {
    let dir = tempdir().unwrap();
    let mut store = CapabilityStore::open(dir.path().join("caps")).unwrap();

    for i in 0..40 {
        let mut cap = base_cap();
        cap.id = format!("cap-{i}");
        cap.intent = vec![format!("intent-{i}")];
        cap.status = if i == 0 {
            CapabilityStatus::Shadow
        } else {
            CapabilityStatus::Active
        };
        store.put(&cap).unwrap();
    }
    assert_eq!(store.capacity_used().unwrap(), 40);

    let mut overflow = base_cap();
    overflow.id = "cap-overflow".into();
    overflow.intent = vec!["intent-overflow".into()];
    overflow.status = CapabilityStatus::Active;
    let err = store.put(&overflow).unwrap_err();
    assert!(matches!(err, StoreError::Capacity(_)), "{err}");

    // draft 不占容量
    let mut draft = overflow.clone();
    draft.status = CapabilityStatus::Draft;
    store.put(&draft).unwrap();
    assert_eq!(store.capacity_used().unwrap(), 40);
}

#[test]
fn capability_gate0_rejects_duplicate_active() {
    let dir = tempdir().unwrap();
    let mut store = CapabilityStore::open(dir.path().join("caps")).unwrap();

    let mut a = base_cap();
    a.id = "cap-a".into();
    a.status = CapabilityStatus::Active;
    store.put(&a).unwrap();

    let mut b = base_cap();
    b.id = "cap-b".into();
    b.status = CapabilityStatus::Active;
    let err = store.put(&b).unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err}");

    // 不同效果则不冲突
    b.effects = vec!["other == 1".into()];
    store.put(&b).unwrap();
}

// ---------- 提案库 ----------

#[test]
fn proposal_lifecycle_and_queue_limit() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("proposals.jsonl");
    {
        let mut store = ProposalStore::open(&path).unwrap();
        let p = valid_proposal("p-1");
        assert_eq!(store.put(&p).unwrap(), ProposalPutOutcome::Stored);
        assert_eq!(store.put(&p).unwrap(), ProposalPutOutcome::Duplicate);
        assert_eq!(store.status("p-1").unwrap(), ProposalStatus::Draft);

        // 非法跳级
        let err = store
            .transition("p-1", ProposalStatus::Applied, None)
            .unwrap_err();
        assert!(matches!(err, StoreError::IllegalTransition(_)), "{err}");

        store
            .transition("p-1", ProposalStatus::Validated, Some("基准通过"))
            .unwrap();
        store
            .transition("p-1", ProposalStatus::Approved, None)
            .unwrap();
        store
            .transition("p-1", ProposalStatus::Applied, None)
            .unwrap();
        assert_eq!(store.open_queue_len(), 0);
        store
            .transition("p-1", ProposalStatus::Promoted, None)
            .unwrap();
        assert!(!ProposalStatus::Promoted.can_transition(ProposalStatus::Rejected));
        assert!(matches!(
            store.transition("p-1", ProposalStatus::Rejected, None),
            Err(StoreError::IllegalTransition(_))
        ));
    }

    // 首版即内容哈希；重开日志回放状态
    let mut store = ProposalStore::open(&path).unwrap();
    assert_eq!(store.status("p-1").unwrap(), ProposalStatus::Promoted);
    assert_eq!(store.transitions("p-1").len(), 4);

    // 待批队列上限 5
    for i in 2..=6 {
        store.put(&valid_proposal(&format!("p-{i}"))).unwrap();
    }
    assert_eq!(store.open_queue_len(), 5);
    let err = store.put(&valid_proposal("p-7")).unwrap_err();
    assert!(matches!(err, StoreError::Capacity(_)), "{err}");
    store
        .transition("p-2", ProposalStatus::Rejected, Some("重复"))
        .unwrap();
    assert_eq!(store.open_queue_len(), 4);
    store.put(&valid_proposal("p-7")).unwrap();
}

// ---------- 基准集 ----------

#[test]
fn benchmark_roundtrip_and_leak_rejected() {
    let dir = tempdir().unwrap();
    let store = BenchmarkStore::open(dir.path().join("bench")).unwrap();

    let set = BenchmarkSet {
        id: "m1-bench".into(),
        version: "1".into(),
        select: vec![bench_item("select-1", 3)],
        holdout: vec![bench_item("holdout-1", 5)],
        canary: CanaryPartition::Fraction(0.1),
    };
    store.save("m1-bench", &set).unwrap();
    let loaded = store.load("m1-bench").unwrap();
    assert_eq!(loaded, set);
    assert!(!loaded.holdout_ready());

    let list = store.list().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "m1-bench");
    assert!(list[0].gate_ready);

    // 泄漏拒绝
    let leaky = BenchmarkSet {
        select: vec![bench_item("same-task", 1)],
        holdout: vec![bench_item("same-task", 1)],
        ..set
    };
    let err = store.save("leaky", &leaky).unwrap_err();
    assert!(matches!(err, StoreError::Invalid { .. }), "{err}");

    // 非法名称拒绝
    assert!(store.save("../escape", &loaded).is_err());
}
