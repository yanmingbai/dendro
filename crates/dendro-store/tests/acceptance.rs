//! M1 验收：trace 底座、版本化能力库、提案生命周期、基准集三分割。

use std::time::{Duration, Instant};

use chrono::{NaiveDate, Utc};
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
        depends_on_facts: vec![],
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

// ---------- 事实库（docs/03 E.1） ----------

fn base_fact() -> Fact {
    Fact {
        id: "host.portal.a11y".into(),
        version: String::new(),
        subject: "host:portal".into(),
        predicate: "a11y_available".into(),
        value: json!(true),
        probe: Probe {
            kind: "exec".into(),
            spec: "busctl --user introspect org.a11y.Bus".into(),
            timeout_ms: Some(1000),
            parse: None,
        },
        status: FactStatus::Proposed,
        trust: Trust::Trusted,
        source: FactSource::Probe,
        last_verified: None,
        evidence: FactEvidence {
            output_hash: "a".repeat(64),
            trace_id: Some("trace-1".into()),
        },
        lineage: FactLineage {
            task_id: Some("task-1".into()),
            step_id: Some("s1".into()),
            created_at: NaiveDate::from_ymd_opt(2026, 12, 21).unwrap(),
        },
        notes: None,
    }
}

#[test]
fn fact_noop_refreshes_last_verified_without_new_version() {
    let dir = tempdir().unwrap();
    let mut store = FactStore::open(dir.path().join("facts")).unwrap();
    let fact = base_fact();

    assert_eq!(store.put(&fact).unwrap(), FactPutOutcome::Stored);
    let v1 = store.current(&fact.id).unwrap().version;
    assert_eq!(v1, fact.assertion_hash(), "版本即断言哈希");

    let first = Utc::now();
    let verified = store.verify(&fact.id, first, "probe").unwrap();
    assert_eq!(verified.status, FactStatus::Verified);

    let later = first + chrono::Duration::seconds(60);
    let mut again = fact.clone();
    again.status = FactStatus::Verified;
    again.last_verified = Some(later);
    assert_eq!(store.put(&again).unwrap(), FactPutOutcome::Noop);

    assert_eq!(
        store.history(&fact.id).unwrap(),
        vec![v1.clone()],
        "NOOP 不产生新版本"
    );
    assert_eq!(store.current(&fact.id).unwrap().last_verified, Some(later));
    let audit = std::fs::read_to_string(store.audit_path(&fact.id)).unwrap();
    assert!(audit.contains("\"op\":\"noop\""));
}

#[test]
fn fact_assertion_change_versions_and_blocks_overwrite() {
    let dir = tempdir().unwrap();
    let mut store = FactStore::open(dir.path().join("facts")).unwrap();
    let fact = base_fact();
    assert_eq!(store.put(&fact).unwrap(), FactPutOutcome::Stored);

    let mut changed = fact.clone();
    changed.probe.spec = "busctl --user introspect org.a11y.Bus --json".into();
    assert_eq!(store.put(&changed).unwrap(), FactPutOutcome::Versioned);
    assert_eq!(store.history(&fact.id).unwrap().len(), 2);

    // 新断言不得跳过 propose–probe–commit
    let mut direct = changed.clone();
    direct.status = FactStatus::Verified;
    direct.last_verified = Some(Utc::now());
    let err = store.put(&direct).unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err}");

    // 旧版本禁止覆盖
    let err = store.put(&fact).unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err}");

    // 状态变化必须走迁移接口
    let mut restatus = changed.clone();
    restatus.status = FactStatus::Retired;
    let err = store.put(&restatus).unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err}");
}

#[test]
fn fact_status_transitions_and_audit() {
    let dir = tempdir().unwrap();
    let mut store = FactStore::open(dir.path().join("facts")).unwrap();
    let fact = base_fact();
    store.put(&fact).unwrap();

    let err = store
        .mark_stale(&fact.id, "探针不一致", "probe")
        .unwrap_err();
    assert!(matches!(err, StoreError::IllegalTransition(_)), "{err}");

    assert_eq!(
        store.verify(&fact.id, Utc::now(), "probe").unwrap().status,
        FactStatus::Verified
    );
    assert_eq!(
        store
            .mark_stale(&fact.id, "探针结果不一致", "probe")
            .unwrap()
            .status,
        FactStatus::Stale
    );
    assert_eq!(
        store.verify(&fact.id, Utc::now(), "probe").unwrap().status,
        FactStatus::Verified
    );
    assert_eq!(
        store.retire(&fact.id, "不再使用", "human").unwrap().status,
        FactStatus::Retired
    );
    let err = store.retire(&fact.id, "重复退役", "human").unwrap_err();
    assert!(matches!(err, StoreError::IllegalTransition(_)), "{err}");
    let err = store.verify(&fact.id, Utc::now(), "probe").unwrap_err();
    assert!(matches!(err, StoreError::IllegalTransition(_)), "{err}");

    let audit = std::fs::read_to_string(store.audit_path(&fact.id)).unwrap();
    for op in ["put", "verify", "stale", "retire"] {
        assert!(audit.contains(&format!("\"op\":\"{op}\"")), "审计缺少 {op}");
    }
}

#[test]
fn fact_untrusted_needs_human_confirmation() {
    let dir = tempdir().unwrap();
    let mut store = FactStore::open(dir.path().join("facts")).unwrap();
    let mut fact = base_fact();
    fact.source = FactSource::External;
    fact.trust = Trust::Untrusted;
    store.put(&fact).unwrap();

    let err = store.verify(&fact.id, Utc::now(), "probe").unwrap_err();
    assert!(matches!(err, StoreError::Invalid { .. }), "{err}");

    let confirmed = store.confirm_by_human(&fact.id, "human").unwrap();
    assert_eq!(confirmed.source, FactSource::Human);
    assert_eq!(
        store.verify(&fact.id, Utc::now(), "human").unwrap().status,
        FactStatus::Verified
    );

    let err = store.confirm_by_human(&fact.id, "human").unwrap_err();
    assert!(matches!(err, StoreError::IllegalTransition(_)), "{err}");
}

// ---------- 决策记录（docs/03 E.4） ----------

fn base_decision() -> DecisionRecord {
    DecisionRecord {
        decision_id: "d-2026-12-21-001".into(),
        created_at: Utc::now(),
        proposal_id: "p-1".into(),
        target: DecisionTarget {
            object_type: "capability".into(),
            id: "demo-task".into(),
            version_before: None,
            version_after: None,
        },
        tier: EffectTier::U,
        effect_mode: EffectMode::Auto,
        gates: Gates {
            constitutional: Some(GateResult {
                pass: true,
                detail: None,
            }),
            ..Default::default()
        },
        evidence: DecisionEvidence {
            traces: vec!["trace-1".into()],
            stats_snapshot: None,
        },
        rollback_point: RollbackPoint {
            reference: "capability:demo-task".into(),
            version: "v1".into(),
            how: "能力库回滚当前指针".into(),
        },
        approver: "auto".into(),
        outcome: DecisionOutcome::Rejected,
    }
}

#[test]
fn decision_store_is_append_only_and_idempotent() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("decisions.jsonl");
    let rec = base_decision();
    {
        let mut store = DecisionStore::open(&path).unwrap();
        assert_eq!(store.put(&rec).unwrap(), DecisionPutOutcome::Stored);
        assert_eq!(store.put(&rec).unwrap(), DecisionPutOutcome::Duplicate);
        assert_eq!(store.len(), 1);
        assert_eq!(store.get("d-2026-12-21-001").unwrap().proposal_id, "p-1");

        // applied 必须五门全过 + 变更前后版本
        let mut applied = rec.clone();
        applied.decision_id = "d-2026-12-21-002".into();
        applied.outcome = DecisionOutcome::Applied;
        applied.target.version_before = Some("v1".into());
        applied.target.version_after = Some("v2".into());
        let err = store.put(&applied).unwrap_err();
        assert!(matches!(err, StoreError::Invalid { .. }), "{err}");

        applied.gates = Gates {
            constitutional: Some(GateResult {
                pass: true,
                detail: None,
            }),
            static_check: Some(GateResult {
                pass: true,
                detail: None,
            }),
            replay: Some(GateResult {
                pass: true,
                detail: None,
            }),
            statistics: Some(GateResult {
                pass: true,
                detail: None,
            }),
            risk: Some(GateResult {
                pass: true,
                detail: None,
            }),
        };
        assert_eq!(store.put(&applied).unwrap(), DecisionPutOutcome::Stored);
    }
    let reopened = DecisionStore::open(&path).unwrap();
    assert_eq!(reopened.len(), 2, "append-only 日志重开回放");
    assert_eq!(reopened.all()[1].outcome, DecisionOutcome::Applied);
}

// ---------- 自我模型（docs/03 E.2） ----------

fn base_self_model() -> SelfModel {
    let now = Utc::now();
    SelfModel {
        id: "self".into(),
        derived_at: now,
        source_window: Window {
            from_ts: now - chrono::Duration::days(1),
            to_ts: now,
            trace_count: 100,
        },
        capabilities: vec![CapabilityStat {
            capability_id: "demo-task".into(),
            version: "v1".into(),
            runs: 40,
            success_rate: 0.9,
            pass_k: Some(0.8),
            avg_cost: None,
            failure_modes: vec!["校验超时".into()],
            insufficient: false,
        }],
        channels: vec![ChannelStat {
            channel_id: "a11y".into(),
            success_rate: 0.95,
            p50_ms: 120,
            insufficient: false,
        }],
        coverage_gaps: vec![CoverageGap {
            intent_cluster: "批量重命名".into(),
            actual_usage_accuracy: Some(0.6),
            sample_n: 12,
            insufficient: false,
        }],
        corruptions: vec![],
    }
}

#[test]
fn self_model_same_window_must_be_reproducible() {
    let dir = tempdir().unwrap();
    let mut store = SelfModelStore::open(dir.path().join("self_models.jsonl")).unwrap();
    let model = base_self_model();
    assert_eq!(store.put(&model).unwrap(), SelfModelPutOutcome::Stored);
    assert_eq!(store.put(&model).unwrap(), SelfModelPutOutcome::Duplicate);

    let mut drifted = model.clone();
    drifted.capabilities[0].success_rate = 0.5;
    let err = store.put(&drifted).unwrap_err();
    assert!(matches!(err, StoreError::Conflict(_)), "{err}");

    // 零样本必须显式标 insufficient
    let mut thin = model.clone();
    thin.source_window.trace_count = 1;
    thin.capabilities[0].runs = 0;
    let err = store.put(&thin).unwrap_err();
    assert!(matches!(err, StoreError::Invalid { .. }), "{err}");
    thin.capabilities[0].insufficient = true;
    assert_eq!(store.put(&thin).unwrap(), SelfModelPutOutcome::Stored);

    assert_eq!(store.latest("self").unwrap().source_window.trace_count, 1);
    assert_eq!(store.len(), 2);
}

// ---------- 算力档位（docs/03 E.3） ----------

fn base_compute_profile() -> ComputeProfile {
    ComputeProfile {
        id: "cloud-strong".into(),
        backend: "openai-compatible".into(),
        model_id: "qoder-strong".into(),
        model_version: "2026-12".into(),
        tier: ComputeTier::Strong,
        context_window: 200_000,
        cost: Some(ComputeCost {
            input_per_1k: Some(0.003),
            output_per_1k: Some(0.015),
            unit: Some("usd".into()),
        }),
        availability: Availability::Available,
        last_verified: Utc::now(),
        probe: Probe {
            kind: "http".into(),
            spec: "GET /v1/models".into(),
            timeout_ms: Some(2000),
            parse: None,
        },
        notes: None,
    }
}

#[test]
fn compute_profile_probe_refresh_and_audit() {
    let dir = tempdir().unwrap();
    let mut store = ComputeProfileStore::open(dir.path().join("compute")).unwrap();
    let profile = base_compute_profile();
    assert_eq!(
        store.put(&profile).unwrap(),
        ComputeProfilePutOutcome::Stored
    );
    assert_eq!(
        store.put(&profile).unwrap(),
        ComputeProfilePutOutcome::Duplicate
    );
    assert!(store.get("cloud-strong").unwrap().can_propose_meta());

    let at = profile.last_verified + chrono::Duration::seconds(120);
    let refreshed = store
        .refresh("cloud-strong", at, Availability::Degraded, "probe")
        .unwrap();
    assert_eq!(refreshed.availability, Availability::Degraded);
    assert_eq!(refreshed.last_verified, at);
    assert_eq!(
        store.get("cloud-strong").unwrap().availability,
        Availability::Degraded
    );

    let mut weak = profile.clone();
    weak.id = "local-weak".into();
    weak.tier = ComputeTier::Weak;
    store.put(&weak).unwrap();
    assert!(!store.get("local-weak").unwrap().can_propose_meta());
    assert_eq!(
        store.ids().unwrap(),
        vec!["cloud-strong".to_string(), "local-weak".to_string()]
    );

    let audit = std::fs::read_to_string(store.audit_path()).unwrap();
    assert!(audit.contains("\"op\":\"probe\""));
}

// ---------- 容量三件套（docs/03 E.5） ----------

#[test]
fn capacity_trio_retire_candidates() {
    let dir = tempdir().unwrap();
    let mut store = CapabilityStore::open(dir.path().join("caps")).unwrap();

    let mut weak = base_cap();
    weak.id = "cap-weak".into();
    weak.intent = vec!["弱贡献".into()];
    weak.status = CapabilityStatus::Active;
    weak.stats.runs = 40;
    weak.stats.contribution = Some(0.1);
    store.put(&weak).unwrap();

    let mut strong = base_cap();
    strong.id = "cap-strong".into();
    strong.intent = vec!["强贡献".into()];
    strong.status = CapabilityStatus::Active;
    strong.stats.runs = 40;
    strong.stats.contribution = Some(0.9);
    store.put(&strong).unwrap();

    let trio = CapacityTrio::contract_default();
    assert!(
        store.retire_candidates(&trio).unwrap().is_empty(),
        "τ 未标定不得退役"
    );

    let mut calibrated = trio.clone();
    calibrated.tau = Some(0.5);
    assert_eq!(
        store.retire_candidates(&calibrated).unwrap(),
        vec!["cap-weak".to_string()]
    );

    let mut thin = weak.clone();
    thin.id = "cap-thin".into();
    thin.intent = vec!["样本不足".into()];
    thin.stats.runs = 10;
    store.put(&thin).unwrap();
    assert_eq!(
        store.retire_candidates(&calibrated).unwrap(),
        vec!["cap-weak".to_string()],
        "样本不足 N_min 不退役"
    );
}

// ---------- 元参数配置注入（docs/03 F，v2.1） ----------

#[test]
fn policy_injection_enforces_limits_and_rejects_invalid() {
    let dir = tempdir().unwrap();

    // 非法配置（0 值）拒绝打开
    let bad = PolicyConfig {
        capability_active_limit: 0,
        ..PolicyConfig::default()
    };
    assert!(matches!(
        CapabilityStore::with_policy(dir.path().join("caps"), bad),
        Err(StoreError::Invalid { .. })
    ));
    let bad2 = PolicyConfig {
        pass_k: 0,
        ..PolicyConfig::default()
    };
    assert!(matches!(
        ProposalStore::with_policy(dir.path().join("proposals.jsonl"), bad2),
        Err(StoreError::Invalid { .. })
    ));

    // 注入的能力上限取代编译期 40
    let small = PolicyConfig {
        capability_active_limit: 2,
        ..PolicyConfig::default()
    };
    let mut caps = CapabilityStore::with_policy(dir.path().join("caps"), small).unwrap();
    assert_eq!(caps.policy().capability_active_limit, 2);
    for i in 0..2 {
        let mut cap = base_cap();
        cap.id = format!("cap-p{i}");
        cap.intent = vec![format!("意图 {i}")];
        cap.status = CapabilityStatus::Active;
        assert_eq!(caps.put(&cap).unwrap(), CapabilityPutOutcome::Stored);
    }
    let mut over = base_cap();
    over.id = "cap-over".into();
    over.intent = vec!["超容量意图".into()];
    over.status = CapabilityStatus::Active;
    let err = caps.put(&over).unwrap_err();
    assert!(matches!(err, StoreError::Capacity(_)), "{err}");

    // 注入的待批队列上限取代编译期 5
    let strict = PolicyConfig {
        proposal_pending_limit: 1,
        ..PolicyConfig::default()
    };
    let mut proposals =
        ProposalStore::with_policy(dir.path().join("strict.jsonl"), strict).unwrap();
    assert_eq!(
        proposals.put(&valid_proposal("p-1")).unwrap(),
        ProposalPutOutcome::Stored
    );
    let err = proposals.put(&valid_proposal("p-2")).unwrap_err();
    assert!(matches!(err, StoreError::Capacity(_)), "{err}");

    // open() 兼容入口 = 默认配置
    let compat = CapabilityStore::open(dir.path().join("compat")).unwrap();
    assert_eq!(compat.policy(), &PolicyConfig::default());
    assert_eq!(
        PolicyConfig::default().capability_active_limit,
        CAPACITY_LIMIT
    );
}

#[test]
fn fsync_on_write_persists_and_reopens() {
    let dir = tempdir().unwrap();
    let policy = PolicyConfig {
        fsync_on_write: true,
        ..PolicyConfig::default()
    };
    {
        let mut caps =
            CapabilityStore::with_policy(dir.path().join("caps"), policy.clone()).unwrap();
        let mut cap = base_cap();
        cap.status = CapabilityStatus::Active;
        caps.put(&cap).unwrap();
        let mut proposals =
            ProposalStore::with_policy(dir.path().join("proposals.jsonl"), policy.clone()).unwrap();
        proposals.put(&valid_proposal("p-fsync")).unwrap();
    }
    // 重开后数据完整
    let caps = CapabilityStore::with_policy(dir.path().join("caps"), policy.clone()).unwrap();
    assert_eq!(
        caps.current("demo-task").unwrap().status,
        CapabilityStatus::Active
    );
    let proposals = ProposalStore::with_policy(dir.path().join("proposals.jsonl"), policy).unwrap();
    assert_eq!(proposals.proposal_ids(), vec!["p-fsync".to_string()]);
}

// ---------- 静态工具登记（docs/03 G，v2.1） ----------

fn tool(id: &str) -> ToolEntry {
    ToolEntry {
        id: id.into(),
        provider: "cli".into(),
        path: format!("/usr/bin/{id}"),
        version: Some("1.0.0".into()),
        installed_via: Some("apt".into()),
        installed_at: Some(NaiveDate::from_ymd_opt(2026, 12, 21).unwrap()),
        purpose: Some(format!("{id} 工具")),
        last_seen: Some(Utc::now()),
        evidence_cmd: Some(format!("{id} --version")),
    }
}

#[test]
fn tool_registry_register_dedupe_update_and_reopen() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("tools.json");
    let mut reg = ToolRegistry::open(&path).unwrap();
    assert!(reg.is_empty());

    let t = tool("sqlite3");
    assert_eq!(reg.register(&t).unwrap(), ToolPutOutcome::Stored);
    assert_eq!(
        reg.register(&t).unwrap(),
        ToolPutOutcome::Duplicate,
        "同内容幂等"
    );
    let mut bumped = t.clone();
    bumped.version = Some("3.46.1".into());
    assert_eq!(reg.register(&bumped).unwrap(), ToolPutOutcome::Updated);
    assert_eq!(
        reg.get("sqlite3").unwrap().version.as_deref(),
        Some("3.46.1")
    );
    assert_eq!(reg.len(), 1);

    // 非法条目拒绝注册
    let mut bad = tool("Bad ID");
    bad.id = "Bad ID".into();
    let err = reg.register(&bad).unwrap_err();
    assert!(matches!(err, StoreError::Invalid { .. }), "{err}");

    // 重开回放
    let reopened = ToolRegistry::open(&path).unwrap();
    assert_eq!(reopened.ids(), vec!["sqlite3".to_string()]);
    assert_eq!(reopened.get("sqlite3").unwrap(), &bumped);
}

#[test]
fn static_tools_do_not_consume_capability_capacity() {
    let dir = tempdir().unwrap();

    // 宿主实测 41 条在册 CLI（docs/00 §11）全部静态登记
    let mut reg = ToolRegistry::open(dir.path().join("tools.json")).unwrap();
    for i in 0..41 {
        let id = format!("cli-tool-{i:02}");
        assert_eq!(reg.register(&tool(&id)).unwrap(), ToolPutOutcome::Stored);
    }
    assert_eq!(reg.len(), 41);

    // 能力库容量未被占用：默认策略（上限 40）下新进化能力照常入库
    let mut caps = CapabilityStore::open(dir.path().join("caps")).unwrap();
    assert_eq!(caps.capacity_used().unwrap(), 0);
    let mut cap = base_cap();
    cap.status = CapabilityStatus::Active;
    assert_eq!(caps.put(&cap).unwrap(), CapabilityPutOutcome::Stored);

    // 可进化能力超过 capability_active_limit 仍被正确拒绝（用注入上限 2 验证同一代码路径）
    let small = PolicyConfig {
        capability_active_limit: 2,
        ..PolicyConfig::default()
    };
    let mut tiny = CapabilityStore::with_policy(dir.path().join("tiny"), small).unwrap();
    for i in 0..2 {
        let mut c = base_cap();
        c.id = format!("evo-{i}");
        c.intent = vec![format!("进化意图 {i}")];
        c.status = CapabilityStatus::Active;
        tiny.put(&c).unwrap();
    }
    let mut over = base_cap();
    over.id = "evo-over".into();
    over.intent = vec!["第三条进化意图".into()];
    over.status = CapabilityStatus::Active;
    let err = tiny.put(&over).unwrap_err();
    assert!(matches!(err, StoreError::Capacity(_)), "{err}");
}

// ---------- 事实 stale → 能力 suspect 传播（docs/03 A.2，v2.1） ----------

#[test]
fn fact_stale_propagates_to_dependent_capabilities() {
    let dir = tempdir().unwrap();
    let mut facts = FactStore::open(dir.path().join("facts")).unwrap();
    let mut caps = CapabilityStore::open(dir.path().join("caps")).unwrap();

    let fact = base_fact();
    facts.put(&fact).unwrap();
    facts.verify(&fact.id, Utc::now(), "probe").unwrap();

    // 依赖该事实的 active 能力
    let mut dependent = base_cap();
    dependent.id = "cap-dependent".into();
    dependent.intent = vec!["依赖 portal a11y".into()];
    dependent.status = CapabilityStatus::Active;
    dependent.depends_on_facts = vec![fact.id.clone()];
    caps.put(&dependent).unwrap();

    // 不依赖该事实的 active 能力
    let mut independent = base_cap();
    independent.id = "cap-independent".into();
    independent.intent = vec!["不依赖任何事实".into()];
    independent.status = CapabilityStatus::Active;
    caps.put(&independent).unwrap();

    // 探针结果与断言不一致 → stale → 传播
    facts
        .mark_stale(&fact.id, "探针结果不一致", "probe")
        .unwrap();
    let affected = caps
        .mark_suspect_by_fact(&fact.id, "事实 host.portal.a11y 转 stale")
        .unwrap();
    assert_eq!(affected, vec!["cap-dependent".to_string()]);

    assert_eq!(
        caps.current("cap-dependent").unwrap().status,
        CapabilityStatus::Suspect,
        "依赖能力转 suspect"
    );
    assert_eq!(
        caps.current("cap-independent").unwrap().status,
        CapabilityStatus::Active,
        "无依赖能力不受影响"
    );

    // 审计留痕：原因 + fact 来源可溯源
    let audit = std::fs::read_to_string(caps.audit_path("cap-dependent")).unwrap();
    assert!(audit.contains("\"op\":\"suspect\""), "{audit}");
    assert!(audit.contains("转 stale"), "{audit}");
    assert!(
        audit.contains(&format!("\"by\":\"fact:{}\"", fact.id)),
        "{audit}"
    );

    // suspect 不再占容量；重复传播幂等（已非 active）
    assert_eq!(caps.capacity_used().unwrap(), 1);
    assert!(caps
        .mark_suspect_by_fact(&fact.id, "再次传播")
        .unwrap()
        .is_empty());

    // 未知事实 id：无影响、不报错
    assert!(caps
        .mark_suspect_by_fact("no.such.fact", "无关")
        .unwrap()
        .is_empty());
}
