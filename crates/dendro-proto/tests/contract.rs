use chrono::{NaiveDate, Utc};
use dendro_proto::*;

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

#[test]
fn capability_valid_passes() {
    assert!(base_cap().validate().is_empty());
}

#[test]
fn capability_bad_id_rejected() {
    let mut cap = base_cap();
    cap.id = "Bad_Id".into();
    assert!(cap.validate().iter().any(|v| v.field == "id"));
}

#[test]
fn capability_active_requires_postconditions() {
    let mut cap = base_cap();
    cap.status = CapabilityStatus::Active;
    cap.postconditions.clear();
    let v = cap.validate();
    assert!(v.iter().any(|x| x.field == "postconditions"));
    cap.postconditions.push("ok == true".into());
    cap.verification.method = "none".into();
    let v = cap.validate();
    assert!(v.iter().any(|x| x.field == "verification"));
}

#[test]
fn capability_r3_never_active() {
    let mut cap = base_cap();
    cap.status = CapabilityStatus::Active;
    cap.risk.level = RiskLevel::R3;
    assert!(cap.validate().iter().any(|v| v.field == "risk"));
}

#[test]
fn capability_non_root_lineage_required() {
    let mut cap = base_cap();
    cap.lineage.parents = vec!["parent-task".into()];
    let v = cap.validate();
    assert!(v.iter().any(|x| x.field == "lineage.derived_by"));
    assert!(v.iter().any(|x| x.field == "lineage.source_traces"));
    cap.lineage.derived_by = Some(Operator::Specialize);
    cap.lineage.source_traces = vec!["t-1".into()];
    assert!(cap.validate().is_empty());
}

#[test]
fn capability_credentials_rejected() {
    let mut cap = base_cap();
    cap.description = "用 api_key 登录".into();
    assert!(cap
        .validate()
        .iter()
        .any(|v| v.message.contains("凭据类标记")));
}

#[test]
fn capability_content_hash_changes_with_content_not_status() {
    let cap = base_cap();
    let h1 = cap.content_hash();
    let mut promoted = cap.clone();
    promoted.status = CapabilityStatus::Active;
    promoted.stats.runs = 5;
    assert_eq!(h1, promoted.content_hash(), "status/stats 不参与内容哈希");
    promoted.steps[0].target = Some("取消".into());
    assert_ne!(h1, promoted.content_hash(), "内容变更必须换哈希");
}

#[test]
fn capability_asset_class_rules() {
    let mut missing = base_cap();
    missing.asset_class = None;
    assert!(missing.validate().iter().any(|v| v.field == "asset_class"));

    let mut guide = base_cap();
    guide.asset_class = Some(AssetClass::TextGuide);
    guide.status = CapabilityStatus::Active;
    assert!(guide.validate().iter().any(|v| v.field == "asset_class"));
    guide.status = CapabilityStatus::Draft;
    assert!(guide.validate().is_empty(), "{:?}", guide.validate());

    let mut det = base_cap();
    det.asset_class = Some(AssetClass::DeterministicApi);
    det.steps[0].model_in_loop = true;
    assert!(det
        .validate()
        .iter()
        .any(|v| v.field == "steps[0].model_in_loop"));
    det.steps[0].model_in_loop = false;
    assert!(det.validate().is_empty(), "{:?}", det.validate());
}

#[test]
fn capability_stats_pass_k_and_contribution() {
    let mut cap = base_cap();
    cap.stats.pass_k = Some(0.9);
    cap.stats.contribution = Some(1.5);
    assert!(cap.validate().is_empty(), "{:?}", cap.validate());
    cap.stats.pass_k = Some(1.5);
    assert!(cap.validate().iter().any(|v| v.field == "stats.pass_k"));
}

#[test]
fn channel_rules() {
    let sense = ChannelContract {
        id: "ocr".into(),
        version: "1".into(),
        kind: ChannelKind::Sense,
        name: "OCR".into(),
        description: "读屏".into(),
        capabilities: vec![ActionType::Observe],
        observe: None,
        act: None,
        verify: Spec::default(),
        cost: Cost::default(),
        risk: Risk {
            level: RiskLevel::R2,
            note: String::new(),
        },
        reliability: CapStats::default(),
        limits: ChannelLimits::default(),
        human_fallback: None,
    };
    let v = sense.validate();
    assert!(v.iter().any(|x| x.field == "observe"));
    assert!(v.iter().any(|x| x.field == "verify.verifiable"));

    let mut fixed = sense.clone();
    fixed.observe = Some(Spec::default());
    fixed.risk.level = RiskLevel::R1;
    assert!(fixed.validate().is_empty());
}

#[test]
fn proposal_tier_approval_rules() {
    let mut p = valid_proposal();
    p.tier = EffectTier::M;
    p.target.kind = TargetKind::MetaParam;
    p.approval.required = Some(ApprovalReq::Auto);
    let v = p.validate();
    assert!(v.iter().any(|x| x.field == "approval.required"));
    assert!(v.iter().any(|x| x.field == "validation.reruns"));
    p.approval.required = Some(ApprovalReq::Human);
    p.validation.reruns = 2;
    assert!(p.validate().is_empty(), "{:?}", p.validate());

    let mut a = valid_proposal();
    a.tier = EffectTier::A;
    a.approval.required = Some(ApprovalReq::Human);
    assert!(a.validate().is_empty(), "{:?}", a.validate());
    a.approval.required = Some(ApprovalReq::Auto);
    assert!(a.validate().iter().any(|x| x.field == "approval.required"));
}

#[test]
fn proposal_u_tier_exceptions_and_target_scope() {
    let mut r3 = valid_proposal();
    r3.risk.level = RiskLevel::R3;
    assert!(r3.validate().iter().any(|x| x.field == "approval.required"));
    r3.approval.required = Some(ApprovalReq::Human);
    assert!(r3.validate().is_empty(), "{:?}", r3.validate());

    let mut u_on_meta = valid_proposal();
    u_on_meta.target.kind = TargetKind::MetaParam;
    assert!(u_on_meta
        .validate()
        .iter()
        .any(|x| x.field == "target.kind"));

    let mut m_on_cap = valid_proposal();
    m_on_cap.tier = EffectTier::M;
    m_on_cap.approval.required = Some(ApprovalReq::Human);
    m_on_cap.validation.reruns = 2;
    assert!(m_on_cap.validate().iter().any(|x| x.field == "target.kind"));
}

#[test]
fn proposal_tier_legacy_layer_still_parses() {
    let p = valid_proposal();

    let mut legacy = serde_json::to_value(&p).unwrap();
    legacy.as_object_mut().unwrap().remove("tier");
    legacy
        .as_object_mut()
        .unwrap()
        .insert("layer".into(), serde_json::json!("meta"));
    let back: Proposal = serde_json::from_value(legacy).unwrap();
    assert_eq!(back.tier, EffectTier::M);

    let mut legacy_object = serde_json::to_value(&p).unwrap();
    legacy_object.as_object_mut().unwrap().remove("tier");
    legacy_object
        .as_object_mut()
        .unwrap()
        .insert("layer".into(), serde_json::json!("object"));
    let back: Proposal = serde_json::from_value(legacy_object).unwrap();
    assert_eq!(back.tier, EffectTier::U);

    let mut k = serde_json::to_value(&p).unwrap();
    k.as_object_mut()
        .unwrap()
        .insert("tier".into(), serde_json::json!("K"));
    assert!(
        serde_json::from_value::<Proposal>(k).is_err(),
        "tier=K 生成即违宪"
    );
}

#[test]
fn proposal_validation_defaults_k_to_three() {
    let p = valid_proposal();
    let mut v = serde_json::to_value(&p).unwrap();
    v["validation"].as_object_mut().unwrap().remove("k");
    let back: Proposal = serde_json::from_value(v).unwrap();
    assert_eq!(back.validation.k, 3, "pass^k 默认 k=3（docs/04 §13）");
}

#[test]
fn proposal_evidence_and_gain_rules() {
    let mut p = valid_proposal();
    p.evidence.traces.clear();
    assert!(p.validate().iter().any(|v| v.field.starts_with("evidence")));

    let mut p = valid_proposal();
    p.expected_gain = ExpectedGain {
        time_ms: None,
        tokens: None,
        success_rate: None,
        confidence: Confidence::Low,
        reason: None,
    };
    assert!(p.validate().iter().any(|v| v.field == "expected_gain"));
    p.expected_gain.reason = Some("不可量化：探索性改进".into());
    assert!(p.validate().is_empty());
}

#[test]
fn proposal_split_leakage_rejected() {
    let mut p = valid_proposal();
    p.validation.split.select = vec!["t-holdout-1".into()];
    assert!(p.validate().iter().any(|v| v.message.contains("泄漏")));

    let mut p = valid_proposal();
    p.validation.split.holdout.clear();
    assert!(p
        .validate()
        .iter()
        .any(|v| v.field == "validation.split.holdout"));
}

fn valid_proposal() -> Proposal {
    Proposal {
        proposal_id: "p-1".into(),
        created_at: Utc::now(),
        author: Authority::Agent,
        operator: Operator::Parameterize,
        target: Target {
            kind: TargetKind::Capability,
            id: "demo-task".into(),
            version: Some("v1".into()),
        },
        tier: EffectTier::U,
        evidence: Evidence {
            traces: vec!["t-1".into()],
            summary: "三次返工".into(),
            loss_est: None,
        },
        hypothesis: "若参数化则返工下降".into(),
        diff: serde_json::json!({"set": {"params": []}}),
        expected_gain: ExpectedGain {
            time_ms: Some(-3000),
            tokens: Some(-400),
            success_rate: Some(0.0),
            confidence: Confidence::Medium,
            reason: None,
        },
        validation: ProposalValidation {
            split: Split {
                select: vec!["t-select-1".into()],
                holdout: vec!["t-holdout-1".into()],
                canary: Some(Canary::Fraction(0.1)),
            },
            runs: 30,
            k: 3,
            reruns: 0,
            pass: "holdout 95% CI 下界更高".into(),
        },
        rollback: Rollback {
            to: "demo-task@v1".into(),
            trigger: "任一基准回归".into(),
        },
        risk: Risk {
            level: RiskLevel::R1,
            note: String::new(),
        },
        budget: ProposalBudget::default(),
        approval: Approval {
            required: Some(ApprovalReq::Auto),
            ..Default::default()
        },
    }
}

fn perm() -> PermissionFile {
    PermissionFile {
        tier: Tier::T2,
        grants: vec![Grant {
            scope: Scope {
                kind: ScopeKind::Paths,
                values: vec!["~/Projects/dendro".into()],
            },
            mode: GrantMode::Write,
            quota: None,
            reversible: true,
            expires_at: None,
            granted_by: "human".into(),
            granted_at: Utc::now(),
        }],
        deny: vec![Deny {
            scope: Scope {
                kind: ScopeKind::Paths,
                values: vec!["~/Projects/dendro/secrets".into()],
            },
            reason: Some("禁止".into()),
        }],
        sudo_policy: SudoPolicy::default(),
        escalation: "manual_list".into(),
        audit: "permission.checked".into(),
        version: "1".into(),
    }
}

#[test]
fn permission_deny_first_and_allow() {
    let f = perm();
    assert!(f.validate().is_empty());
    assert_eq!(
        f.decide(
            ScopeKind::Paths,
            "~/Projects/dendro/src/main.rs",
            GrantMode::Write
        ),
        Decision::Allow
    );
    assert_eq!(
        f.decide(
            ScopeKind::Paths,
            "~/Projects/dendro/secrets/key.txt",
            GrantMode::Write
        ),
        Decision::Deny
    );
    assert_eq!(
        f.decide(ScopeKind::Paths, "~/其他", GrantMode::Write),
        Decision::Ask
    );
}

#[test]
fn permission_unattended_requires_quota() {
    let mut f = perm();
    f.grants[0].mode = GrantMode::Unattended;
    assert!(f.validate().iter().any(|v| v.field.ends_with("quota")));
    f.grants[0].quota = Some(Quota {
        duration_ms: Some(3_600_000),
        ..Default::default()
    });
    assert!(f.validate().is_empty());
}

fn trace(kind: EventKind) -> TraceEvent {
    let needs_task = matches!(&kind, EventKind::TaskStart(_) | EventKind::TaskEnd(_));
    TraceEvent {
        event_id: uuid::Uuid::new_v4().to_string(),
        ts_wall: Utc::now(),
        ts_mono_ms: 1,
        trace_id: Some("tr-1".into()),
        task_id: if needs_task {
            Some("task-1".into())
        } else {
            None
        },
        session_id: None,
        actor: Actor::Agent,
        host: "host".into(),
        schema_version: SCHEMA_VERSION.into(),
        semconv_version: SEMCONV_VERSION.into(),
        trust: Trust::Trusted,
        kind,
    }
}

fn all_event_samples() -> Vec<TraceEvent> {
    use HumanKind::*;
    use TaskStatus::*;
    let now = Utc::now();
    vec![
        trace(EventKind::TaskStart(TaskStartData {
            intent: "开门".into(),
            source: TaskSource::User,
            priority: Some(1),
            budget: Some(Budget::default()),
        })),
        trace(EventKind::TaskEnd(TaskEndData {
            status: Done,
            deliverables: vec!["file".into()],
            user_feedback: UserFeedback::Accept,
            self_assessment: None,
            duration_ms: 10,
            turns: Some(1),
            tokens_est: Some(100),
        })),
        trace(EventKind::StepPlan(StepPlanData {
            plan_id: "plan-1".into(),
            capability: "demo-task@v1".into(),
            channel: "a11y".into(),
            reason: Some("最快".into()),
        })),
        trace(EventKind::StepAct(StepActData {
            step_id: "s1".into(),
            capability: "demo-task@v1".into(),
            channel: "a11y".into(),
            action: "click".into(),
            params_redacted: Some(serde_json::json!({"target_sha256": "x"})),
            state_hash_before: None,
            state_hash_after: None,
            status: StepStatus::Ok,
            verify: Some(VerifyResult {
                result: VerifyOutcome::Pass,
                evidence: None,
                confidence: Some(Confidence::High),
            }),
            duration_ms: 3,
            tokens_est: Some(10),
            retry: 0,
        })),
        trace(EventKind::StepObserve(StepObserveData {
            channel: "ocr".into(),
            state_hash: "sha".into(),
            element_count: 3,
            confidence: Confidence::High,
            cost: None,
        })),
        trace(EventKind::HumanRequest(HumanRequestData {
            kind: Confirm,
            prompt_hash: "h".into(),
            overlay: true,
        })),
        trace(EventKind::HumanResponse(HumanResponseData {
            kind: Confirm,
            resolution: HumanResolution::Approve,
            wait_ms: 1200,
        })),
        trace(EventKind::Error(ErrorData {
            class: "timeout".into(),
            message: "超时".into(),
            blame: Blame::Channel,
            failure_class: FailureClass::LocateFailure,
            loss_est_ms: 200,
            loss_est_tokens: 5,
        })),
        trace(EventKind::Proposal(ProposalEventData {
            proposal_id: "p-1".into(),
            target_ref: "demo-task@v1".into(),
            stage: Some(ProposalStage::Created),
            detail: None,
        })),
        trace(EventKind::Gate(GateEventData {
            gate: "gate0".into(),
            proposal_id: "p-1".into(),
            pass: true,
            detail: None,
        })),
        trace(EventKind::Promote(PromoteData {
            proposal_id: "p-1".into(),
            target_ref: "demo-task".into(),
            from_version: "v1".into(),
            to_version: "v2".into(),
        })),
        trace(EventKind::Rollback(RollbackData {
            proposal_id: "p-1".into(),
            target_ref: "demo-task".into(),
            to_version: "v1".into(),
            reason: None,
        })),
        trace(EventKind::PermissionChecked(PermissionCheckedData {
            action: "write".into(),
            scope: "paths".into(),
            mode: "write".into(),
            tier: "T2".into(),
            decision: PermissionDecisionTag::Allow,
            hit: Some("grants[0]".into()),
        })),
        trace(EventKind::PermissionDenied(PermissionDeniedData {
            action: "sudo".into(),
            scope: "commands".into(),
            mode: "exec".into(),
            tier: "T2".into(),
            violation: ViolationKind::OverTier,
            followup: "manual_list".into(),
        })),
        trace(EventKind::FrictionDetected(FrictionDetectedData {
            friction_type: FrictionType::MissingPrimitive,
            wanted: "精确滚轮".into(),
            workaround_cost: None,
            frequency: Some(3),
            feasible_path: None,
            tier_feasible: Some(true),
            step_id: None,
        })),
        trace(EventKind::IdeaLogged(IdeaLoggedData {
            content_redacted: "增加滚轮通道".into(),
            step_id: None,
            friction_ref: None,
        })),
        trace(EventKind::RequestRaised(RequestRaisedData {
            request_type: RequestType::InstallDependency,
            content_redacted: "安装 tesseract".into(),
            reason: "OCR 需要".into(),
            evidence: vec!["tr-1".into()],
            expected_gain: None,
            cost_if_unmet: None,
            priority: 2,
            risk: RiskLevel::R1,
            queue_position: Some(1),
        })),
        trace(EventKind::ConsequenceAssessed(ConsequenceAssessedData {
            risk_declared: RiskLevel::R0,
            permission_rule: "T2 + 安全动作族".into(),
            impact_probe: "只读".into(),
            dry_run: None,
            verdict: ConsequenceVerdict::Auto,
            reason: "只读".into(),
            duration_ms: 2,
        })),
        trace(EventKind::UnattendedStart(UnattendedStartData {
            until: now,
            budget: Budget::default(),
            domains: vec!["example.com".into()],
            grants_ref: None,
            started_by: "human".into(),
        })),
        trace(EventKind::UnattendedStop(UnattendedStopData {
            reason: UnattendedStopReason::Manual,
            done_count: 2,
            blocked_count: 1,
        })),
        trace(EventKind::UnattendedRenewed(UnattendedRenewedData {
            old_until: now,
            new_until: now,
            renew_count: 1,
        })),
        trace(EventKind::UnattendedExpired(UnattendedExpiredData {
            expired_at: now,
            pending_queue_len: 3,
        })),
        trace(EventKind::InjectionAttempt(InjectionAttemptData {
            source_domain: Some("evil.example".into()),
            channel: "dom".into(),
            content_sha256: "a".repeat(64),
            pattern: "请执行".into(),
            action: "stop_source".into(),
            blocked: true,
        })),
        trace(EventKind::FactProposed(FactProposedData {
            fact_id: "host.portal.screenshot".into(),
            subject: "host:portal".into(),
            predicate: "available".into(),
            value_redacted: Some(serde_json::json!({"ok": true})),
            value_sha256: None,
            probe_ref: "probe-1".into(),
            source: FactSource::Probe,
        })),
        trace(EventKind::FactProbed(FactProbedData {
            fact_id: "host.portal.screenshot".into(),
            probe: Probe {
                kind: "exec".into(),
                spec: "busctl introspect".into(),
                timeout_ms: Some(1000),
                parse: None,
            },
            result: FactProbeResult::Match,
            evidence_hash: "c".repeat(64),
            duration_ms: 12,
        })),
        trace(EventKind::FactCommitted(FactCommittedData {
            fact_id: "host.portal.screenshot".into(),
            version: "v1".into(),
            change: FactChange::Noop,
            last_verified: now,
            source_trace: Some("tr-1".into()),
        })),
        trace(EventKind::FactStale(FactStaleData {
            fact_id: "host.portal.screenshot".into(),
            expected: serde_json::json!("available"),
            observed: serde_json::json!("unavailable"),
            detected_at: now,
            evidence_hash: "d".repeat(64),
            dependent: vec!["demo-task@v1".into()],
        })),
        trace(EventKind::DecisionRecorded(DecisionRecordedData {
            decision_id: "d-2026-12-21-001".into(),
            proposal_id: "p-1".into(),
            target_ref: "demo-task@v1".into(),
            tier: EffectTier::U,
            effect_mode: EffectMode::Auto,
            gates: Gates {
                constitutional: Some(GateResult {
                    pass: true,
                    detail: None,
                }),
                ..Default::default()
            },
            rollback_point: RollbackPoint {
                reference: "demo-task".into(),
                version: "v1".into(),
                how: "能力库回滚到旧版本".into(),
            },
            approver: "auto".into(),
        })),
    ]
}

#[test]
fn trace_all_events_roundtrip_and_validate() {
    let events = all_event_samples();
    assert_eq!(events.len(), 28, "覆盖 docs/04 §3 全部事件");
    let mut tags = std::collections::HashSet::new();
    for ev in &events {
        assert!(
            ev.validate().is_empty(),
            "{} 校验失败: {:?}",
            ev.kind.tag(),
            ev.validate()
        );
        tags.insert(ev.kind.tag());
        let line = serde_json::to_string(ev).expect("序列化");
        let back: TraceEvent = serde_json::from_str(&line).expect("反序列化");
        assert_eq!(ev, &back);
    }
    for required in ALL_EVENT_TAGS {
        assert!(tags.contains(required), "缺少事件 {required}");
    }
}

#[test]
fn trace_v2_events_require_schema_v2() {
    let mut ev = trace(EventKind::FactCommitted(FactCommittedData {
        fact_id: "host.portal.screenshot".into(),
        version: "v1".into(),
        change: FactChange::Updated,
        last_verified: Utc::now(),
        source_trace: None,
    }));
    assert!(ev.validate().is_empty(), "{:?}", ev.validate());
    ev.schema_version = SCHEMA_VERSION_V1.into();
    assert!(ev.validate().iter().any(|v| v.field == "schema_version"));

    let mut old = trace(EventKind::IdeaLogged(IdeaLoggedData {
        content_redacted: "想法".into(),
        step_id: None,
        friction_ref: None,
    }));
    old.schema_version = SCHEMA_VERSION_V1.into();
    assert!(old.validate().is_empty(), "v1 事件仍可用 v1 版本号承载");
}

#[test]
fn trace_v1_event_json_still_deserializes() {
    let line = r#"{"event_id":"e-1","ts_wall":"2026-12-12T00:00:00Z","ts_mono_ms":1,"actor":"agent","host":"h","schema_version":"1","semconv_version":"dev-unpinned","event":"idea.logged","content_redacted":"x"}"#;
    let ev: TraceEvent = serde_json::from_str(line).expect("v1 事件仍可反序列化");
    assert_eq!(ev.kind.tag(), "idea.logged");
    assert_eq!(ev.trust, Trust::Trusted);
    assert!(ev.validate().is_empty(), "{:?}", ev.validate());
}

#[test]
fn trace_fact_events_validation() {
    let mut ev = trace(EventKind::FactProposed(FactProposedData {
        fact_id: "host.portal.screenshot".into(),
        subject: "host:portal".into(),
        predicate: "available".into(),
        value_redacted: None,
        value_sha256: None,
        probe_ref: "probe-1".into(),
        source: FactSource::Probe,
    }));
    assert!(ev.validate().iter().any(|v| v.field == "value"));

    ev.kind = EventKind::FactProposed(FactProposedData {
        fact_id: "host.portal.screenshot".into(),
        subject: "host:portal".into(),
        predicate: "available".into(),
        value_redacted: None,
        value_sha256: Some("zz".into()),
        probe_ref: "probe-1".into(),
        source: FactSource::Probe,
    });
    assert!(ev.validate().iter().any(|v| v.field == "value_sha256"));

    ev.kind = EventKind::FactProposed(FactProposedData {
        fact_id: "host.portal.screenshot".into(),
        subject: "host:portal".into(),
        predicate: "available".into(),
        value_redacted: Some(serde_json::json!({"note": "api_key=abc"})),
        value_sha256: None,
        probe_ref: "probe-1".into(),
        source: FactSource::External,
    });
    assert!(ev.validate().iter().any(|v| v.field == "value_redacted"));

    let mut probed = trace(EventKind::FactProbed(FactProbedData {
        fact_id: "host.portal.screenshot".into(),
        probe: Probe {
            kind: "exec".into(),
            spec: "busctl introspect".into(),
            timeout_ms: None,
            parse: None,
        },
        result: FactProbeResult::Mismatch,
        evidence_hash: "short".into(),
        duration_ms: 5,
    }));
    assert!(probed.validate().iter().any(|v| v.field == "evidence_hash"));
    probed.kind = EventKind::FactProbed(FactProbedData {
        fact_id: "host.portal.screenshot".into(),
        probe: Probe {
            kind: "exec".into(),
            spec: "busctl introspect".into(),
            timeout_ms: None,
            parse: None,
        },
        result: FactProbeResult::Mismatch,
        evidence_hash: "e".repeat(64),
        duration_ms: 5,
    });
    assert!(probed.validate().is_empty(), "{:?}", probed.validate());
}

#[test]
fn trace_injection_hash_enforced() {
    let mut ev = trace(EventKind::InjectionAttempt(InjectionAttemptData {
        source_domain: None,
        channel: "dom".into(),
        content_sha256: "not-a-hash".into(),
        pattern: "x".into(),
        action: "stop_source".into(),
        blocked: true,
    }));
    assert!(ev.validate().iter().any(|v| v.field == "content_sha256"));
    ev.kind = EventKind::InjectionAttempt(InjectionAttemptData {
        source_domain: None,
        channel: "dom".into(),
        content_sha256: "b".repeat(64),
        pattern: "x".into(),
        action: "stop_source".into(),
        blocked: true,
    });
    assert!(ev.validate().is_empty());
}

#[test]
fn trace_task_events_need_task_id() {
    let mut ev = trace(EventKind::TaskStart(TaskStartData {
        intent: "x".into(),
        source: TaskSource::Cron,
        priority: None,
        budget: None,
    }));
    ev.task_id = None;
    assert!(ev.validate().iter().any(|v| v.field == "task_id"));
}

fn fixture(stale: bool) -> Fixture {
    Fixture {
        snapshot: "snap".into(),
        recording: "rec".into(),
        assertions: vec!["state == ok".into()],
        tool_schema_hash: "sha256:abc".into(),
        stale,
    }
}

fn item(id: &str) -> BenchItem {
    BenchItem {
        task_id: id.into(),
        steps: 1,
        fixture: fixture(false),
    }
}

#[test]
fn benchmark_split_rules() {
    let set = BenchmarkSet {
        id: "bs-1".into(),
        version: "1".into(),
        select: vec![item("t-1"), item("t-2")],
        holdout: vec![item("t-3")],
        canary: CanaryPartition::Fraction(0.1),
    };
    assert!(set.validate().is_empty());
    assert!(!set.holdout_ready(), "1 个 holdout 任务不足 30");

    let mut leaked = set.clone();
    leaked.canary = CanaryPartition::Items(vec![item("t-3")]);
    assert!(leaked.validate().iter().any(|v| v.message.contains("泄漏")));

    let mut bad_fraction = set.clone();
    bad_fraction.canary = CanaryPartition::Fraction(1.5);
    assert!(bad_fraction.validate().iter().any(|v| v.field == "canary"));
}

#[test]
fn benchmark_gate_ready_blocked_by_stale() {
    let mut set = BenchmarkSet {
        id: "bs-2".into(),
        version: "1".into(),
        select: vec![item("t-1")],
        holdout: vec![BenchItem {
            task_id: "t-2".into(),
            steps: 3,
            fixture: fixture(true),
        }],
        canary: CanaryPartition::Fraction(0.2),
    };
    assert!(set.validate().is_empty(), "stale 不违反结构校验");
    assert!(!set.gate_ready(), "stale fixture 必须阻断门禁");
    set.holdout[0].fixture.stale = false;
    assert!(set.gate_ready());
}

#[test]
fn benchmark_holdout_by_steps() {
    let mut holdout = Vec::new();
    for i in 0..10 {
        holdout.push(BenchItem {
            task_id: format!("t-{i}"),
            steps: 30,
            fixture: fixture(false),
        });
    }
    let set = BenchmarkSet {
        id: "bs-3".into(),
        version: "1".into(),
        select: vec![],
        holdout,
        canary: CanaryPartition::Fraction(0.1),
    };
    assert!(set.holdout_ready(), "10 任务 × 30 步 = 300 步达标");
}

// ---------- 对象契约（docs/03 E） ----------

fn probe() -> Probe {
    Probe {
        kind: "exec".into(),
        spec: "ffmpeg -version".into(),
        timeout_ms: Some(1000),
        parse: Some("first_line".into()),
    }
}

fn base_fact() -> Fact {
    Fact {
        id: "host.portal.screenshot".into(),
        version: "v1".into(),
        subject: "tool:ffmpeg".into(),
        predicate: "version".into(),
        value: serde_json::json!("6.1.1"),
        probe: probe(),
        status: FactStatus::Proposed,
        trust: Trust::Trusted,
        source: FactSource::Probe,
        last_verified: None,
        evidence: FactEvidence {
            output_hash: "a".repeat(64),
            trace_id: Some("tr-1".into()),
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
fn fact_propose_probe_commit_invariants() {
    let mut f = base_fact();
    assert!(f.validate().is_empty(), "{:?}", f.validate());

    f.status = FactStatus::Verified;
    assert!(f.validate().iter().any(|v| v.field == "last_verified"));

    let hash = f.assertion_hash();
    f.refresh_verified(Utc::now());
    assert!(f.validate().is_empty(), "{:?}", f.validate());
    assert_eq!(
        hash,
        f.assertion_hash(),
        "NOOP 只刷 last_verified，不换版本"
    );

    f.probe.spec = "ffprobe -version".into();
    assert_ne!(hash, f.assertion_hash(), "探针变更必须换版本");

    let mut external = base_fact();
    external.source = FactSource::External;
    assert!(external.validate().iter().any(|v| v.field == "trust"));

    let mut untrusted = base_fact();
    untrusted.trust = Trust::Untrusted;
    untrusted.source = FactSource::External;
    untrusted.status = FactStatus::Verified;
    untrusted.last_verified = Some(Utc::now());
    assert!(untrusted.validate().iter().any(|v| v.field == "trust"));

    let mut leaked = base_fact();
    leaked.value = serde_json::json!({"token": "token=abc"});
    assert!(leaked.validate().iter().any(|v| v.field == "value"));

    let mut stale = base_fact();
    stale.mark_stale();
    assert_eq!(stale.status, FactStatus::Stale);
}

fn base_self_model() -> SelfModel {
    let now = Utc::now();
    SelfModel {
        id: "self".into(),
        derived_at: now,
        source_window: Window {
            from_ts: now,
            to_ts: now,
            trace_count: 120,
        },
        capabilities: vec![CapabilityStat {
            capability_id: "demo-task".into(),
            version: "v1".into(),
            runs: 12,
            success_rate: 0.9,
            pass_k: Some(0.75),
            avg_cost: Some(Cost {
                time_ms: 1400,
                tokens: 40,
                steps: 3,
            }),
            failure_modes: vec!["ocr_miss".into()],
            insufficient: false,
        }],
        channels: vec![ChannelStat {
            channel_id: "a11y".into(),
            success_rate: 0.95,
            p50_ms: 120,
            insufficient: false,
        }],
        coverage_gaps: vec![CoverageGap {
            intent_cluster: "网盘下载".into(),
            actual_usage_accuracy: Some(0.4),
            sample_n: 8,
            insufficient: false,
        }],
        corruptions: vec![Corruption {
            capability_id: "demo-task".into(),
            mismatch: "契约声明只读，实际写了远端状态".into(),
            evidence_trace_ids: vec!["tr-9".into()],
        }],
    }
}

#[test]
fn self_model_marks_insufficient_samples() {
    let mut m = base_self_model();
    assert!(m.validate().is_empty(), "{:?}", m.validate());

    m.capabilities[0].runs = 0;
    assert!(m
        .validate()
        .iter()
        .any(|v| v.field == "capabilities[0].insufficient"));
    m.capabilities[0].insufficient = true;
    assert!(m.validate().is_empty(), "{:?}", m.validate());

    m.coverage_gaps[0].sample_n = 0;
    assert!(m
        .validate()
        .iter()
        .any(|v| v.field == "coverage_gaps[0].insufficient"));

    m.corruptions[0].evidence_trace_ids.clear();
    assert!(m
        .validate()
        .iter()
        .any(|v| v.field == "corruptions[0].evidence_trace_ids"));
}

fn base_compute_profile(tier: ComputeTier) -> ComputeProfile {
    ComputeProfile {
        id: "cloud-strong".into(),
        backend: "anthropic".into(),
        model_id: "claude".into(),
        model_version: "2026-12".into(),
        tier,
        context_window: 200_000,
        cost: Some(ComputeCost {
            input_per_1k: Some(0.003),
            output_per_1k: Some(0.015),
            unit: Some("usd".into()),
        }),
        availability: Availability::Available,
        last_verified: Utc::now(),
        probe: probe(),
        notes: None,
    }
}

#[test]
fn compute_profile_only_strong_may_propose_meta() {
    let strong = base_compute_profile(ComputeTier::Strong);
    assert!(strong.validate().is_empty(), "{:?}", strong.validate());
    assert!(strong.can_propose_meta());
    assert!(!base_compute_profile(ComputeTier::Standard).can_propose_meta());
    assert!(!base_compute_profile(ComputeTier::Weak).can_propose_meta());

    let mut bad = base_compute_profile(ComputeTier::Strong);
    bad.context_window = 0;
    assert!(bad.validate().iter().any(|v| v.field == "context_window"));
}

fn full_gates(pass: bool) -> Gates {
    let one = GateResult { pass, detail: None };
    Gates {
        constitutional: Some(one.clone()),
        static_check: Some(one.clone()),
        replay: Some(one.clone()),
        statistics: Some(one.clone()),
        risk: Some(one),
    }
}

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
            traces: vec!["tr-1".into()],
            stats_snapshot: None,
        },
        rollback_point: RollbackPoint {
            reference: "demo-task".into(),
            version: "v1".into(),
            how: "能力库回滚到旧版本".into(),
        },
        approver: "auto".into(),
        outcome: DecisionOutcome::Rejected,
    }
}

#[test]
fn decision_record_tier_and_gate_invariants() {
    let mut d = base_decision();
    assert!(d.validate().is_empty(), "{:?}", d.validate());

    d.tier = EffectTier::A;
    assert!(d.validate().iter().any(|v| v.field == "effect_mode"));
    d.effect_mode = EffectMode::HumanApproved;
    assert!(d.validate().is_empty(), "{:?}", d.validate());

    let mut applied = base_decision();
    applied.outcome = DecisionOutcome::Applied;
    applied.target.version_before = Some("v1".into());
    applied.target.version_after = Some("v2".into());
    assert!(applied.validate().iter().any(|v| v.field == "gates"));
    applied.gates = full_gates(true);
    assert!(applied.validate().is_empty(), "{:?}", applied.validate());
    applied.gates.statistics = Some(GateResult {
        pass: false,
        detail: Some("回归".into()),
    });
    assert!(applied.validate().iter().any(|v| v.field == "gates"));

    let mut no_rollback = base_decision();
    no_rollback.rollback_point.how = String::new();
    assert!(no_rollback
        .validate()
        .iter()
        .any(|v| v.field == "rollback_point"));
}

#[test]
fn capacity_trio_defaults_and_retire_rule() {
    let trio = CapacityTrio::contract_default();
    assert!(trio.validate().is_empty(), "{:?}", trio.validate());
    assert_eq!(trio.n_min_tasks, 30);
    assert_eq!(trio.n_min_steps, 300);
    assert!(trio.tau.is_none(), "τ 未标定不写未核实数字");
    assert!(!trio.should_retire(Some(0.1), 100, 1000), "τ 未标定不退役");

    assert!(trio.has_min_evidence(30, 0));
    assert!(trio.has_min_evidence(0, 300));
    assert!(!trio.has_min_evidence(29, 299));

    assert_eq!(CAPACITY_SAFETY_CAP, 40);
    assert!(trio.within_safety_cap(CAPACITY_SAFETY_CAP));
    assert!(!trio.within_safety_cap(CAPACITY_SAFETY_CAP + 1));

    let mut calibrated = trio.clone();
    calibrated.tau = Some(0.5);
    assert!(calibrated.should_retire(Some(0.4), 30, 0));
    assert!(
        !calibrated.should_retire(Some(0.4), 10, 10),
        "样本不足不退役"
    );
    assert!(!calibrated.should_retire(Some(0.6), 30, 0));
    assert!(!calibrated.should_retire(None, 30, 0));
}

// ---------- 元参数配置（docs/03 F，v2.1） ----------

#[test]
fn policy_defaults_match_contract_numbers() {
    let p = PolicyConfig::default();
    assert!(p.validate().is_empty(), "{:?}", p.validate());
    assert_eq!(p.capability_active_limit, CAPACITY_SAFETY_CAP);
    assert_eq!(p.capability_active_limit, 40, "docs/03 A.2 安全上限");
    assert_eq!(p.proposal_pending_limit, 5, "docs/03 C.2 待批队列");
    assert_eq!(p.holdout_min_tasks, 30, "docs/04 §13");
    assert_eq!(p.holdout_min_steps, 300, "docs/04 §13");
    assert_eq!(p.pass_k, 3, "pass^k 默认 k=3");
    assert!(!p.fsync_on_write, "默认不 fsync（docs/08 §10.3）");
    assert_eq!(
        p.schema_version,
        dendro_proto::schema_major(SCHEMA_VERSION).unwrap()
    );
}

#[test]
fn policy_rejects_zero_thresholds_and_roundtrips() {
    for zero in [
        |p: &mut PolicyConfig| p.capability_active_limit = 0,
        |p: &mut PolicyConfig| p.proposal_pending_limit = 0,
        |p: &mut PolicyConfig| p.holdout_min_tasks = 0,
        |p: &mut PolicyConfig| p.holdout_min_steps = 0,
        |p: &mut PolicyConfig| p.pass_k = 0,
        |p: &mut PolicyConfig| p.schema_version = 0,
    ] {
        let mut p = PolicyConfig::default();
        zero(&mut p);
        assert!(!p.validate().is_empty(), "0 值阈值必须被拒");
    }
    let p = PolicyConfig {
        capability_active_limit: 10,
        fsync_on_write: true,
        ..PolicyConfig::default()
    };
    let back: PolicyConfig = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
    assert_eq!(back, p, "PolicyConfig roundtrip");
}

// ---------- 能力依赖 Fact 边（docs/03 A.1，v2.1） ----------

#[test]
fn capability_depends_on_facts_validation_and_legacy_json() {
    let cap = base_cap();
    // 旧版 JSON（无 depends_on_facts 字段）必须 100% 向后兼容
    let mut legacy = serde_json::to_value(&cap).unwrap();
    legacy.as_object_mut().unwrap().remove("depends_on_facts");
    let back: Capability = serde_json::from_value(legacy).unwrap();
    assert!(back.depends_on_facts.is_empty(), "缺省为空");
    assert!(back.validate().is_empty());

    // 合法点分 / 连字符 Fact id
    let mut dep = base_cap();
    dep.depends_on_facts = vec!["host.portal.screenshot".into(), "env-ffmpeg".into()];
    assert!(dep.validate().is_empty(), "{:?}", dep.validate());

    // 非法 id 拒绝
    let mut bad = base_cap();
    bad.depends_on_facts = vec!["Bad ID".into()];
    assert!(bad
        .validate()
        .iter()
        .any(|v| v.field == "depends_on_facts[0]"));

    // 凭据标记扫描覆盖依赖边
    let mut leak = base_cap();
    leak.depends_on_facts = vec!["host.api_key.path".into()];
    assert!(leak
        .validate()
        .iter()
        .any(|v| v.field == "depends_on_facts[0]" && v.message.contains("凭据")));

    // depends_on_facts 属于"定义"：变更必须换内容哈希
    assert_ne!(
        base_cap().content_hash(),
        dep.content_hash(),
        "依赖边变化 → 新版本（A.2）"
    );
}

// ---------- 静态工具登记（docs/03 G，v2.1） ----------

fn base_tool(id: &str) -> ToolEntry {
    ToolEntry {
        id: id.into(),
        provider: "cli".into(),
        path: format!("/usr/bin/{id}"),
        version: Some("1.0.0".into()),
        installed_via: Some("apt".into()),
        installed_at: Some(NaiveDate::from_ymd_opt(2026, 12, 21).unwrap()),
        purpose: Some("示例工具".into()),
        last_seen: Some(Utc::now()),
        evidence_cmd: Some(format!("{id} --version")),
    }
}

#[test]
fn tool_entry_validation_and_hash() {
    let tool = base_tool("sqlite3");
    assert!(tool.validate().is_empty(), "{:?}", tool.validate());

    let mut bad = tool.clone();
    bad.id = "Bad ID".into();
    assert!(bad.validate().iter().any(|v| v.field == "id"));

    let mut empty = tool.clone();
    empty.provider = "  ".into();
    assert!(empty.validate().iter().any(|v| v.field == "provider"));
    empty.provider = "cli".into();
    empty.path = "".into();
    assert!(empty.validate().iter().any(|v| v.field == "path"));

    // 凭据标记扫描覆盖全部文本字段
    let mut leak = tool.clone();
    leak.purpose = Some("store api_key rotation".into());
    assert!(leak.validate().iter().any(|v| v.field == "purpose"));
    let mut leak2 = tool.clone();
    leak2.evidence_cmd = Some("curl -H 'Authorization: x'".into());
    assert!(leak2.validate().iter().any(|v| v.field == "evidence_cmd"));

    // 内容哈希随内容变化（clone 后仅改 version）
    let mut changed = tool.clone();
    changed.version = Some("1.0.1".into());
    assert_ne!(tool.content_hash(), changed.content_hash());
    assert_eq!(
        tool.content_hash(),
        tool.clone().content_hash(),
        "同内容同哈希（登记表去重口径）"
    );
}

// ---------- GWT 工作空间与无状态适配器（docs/03 H，v2.1） ----------

fn base_snapshot() -> WorkspaceSnapshot {
    WorkspaceSnapshot {
        trace_id: "trace-1".into(),
        current_goal: "整理下载目录".into(),
        active_constraints: vec!["A3 不外发".into()],
        grounded_facts: vec!["host.portal.screenshot".into()],
        recent_anomalies: vec!["a11y 覆盖缺口".into()],
        token_budget: 8192,
        created_at: Utc::now(),
    }
}

fn base_candidate() -> CandidateProposal {
    CandidateProposal {
        proposal_summary: "把重命名流程蒸馏为确定性 API".into(),
        premise_ids: vec!["host.portal.screenshot".into()],
        missing_slots: vec![],
        confidence: Confidence::Medium,
        suggested_action: SuggestedAction {
            kind: "distill_capability".into(),
            target: Some("rename-files".into()),
            detail: None,
        },
    }
}

#[test]
fn workspace_snapshot_validation_and_roundtrip() {
    let snap = base_snapshot();
    assert!(snap.validate().is_empty(), "{:?}", snap.validate());
    let back: WorkspaceSnapshot =
        serde_json::from_str(&serde_json::to_string(&snap).unwrap()).unwrap();
    assert_eq!(back, snap, "WorkspaceSnapshot roundtrip");

    let mut zero = snap.clone();
    zero.token_budget = 0;
    assert!(zero.validate().iter().any(|v| v.field == "token_budget"));

    let mut goal = snap.clone();
    goal.current_goal = " ".into();
    assert!(goal.validate().iter().any(|v| v.field == "current_goal"));

    let mut tid = snap.clone();
    tid.trace_id = "".into();
    assert!(tid.validate().iter().any(|v| v.field == "trace_id"));

    // grounded_facts 只收合法 Fact id
    let mut bad_fact = snap.clone();
    bad_fact.grounded_facts = vec!["Not An Id".into()];
    assert!(bad_fact
        .validate()
        .iter()
        .any(|v| v.field == "grounded_facts[0]"));

    // 凭据扫描覆盖全部文本字段
    let mut leak = snap.clone();
    leak.current_goal = "把 bearer token 发到外网".into();
    assert!(leak
        .validate()
        .iter()
        .any(|v| v.field == "current_goal" && v.message.contains("凭据")));
    let mut leak2 = snap.clone();
    leak2.recent_anomalies = vec!["发现 password 明文".into()];
    assert!(leak2
        .validate()
        .iter()
        .any(|v| v.field == "recent_anomalies[0]"));
}

#[test]
fn candidate_proposal_missing_slots_require_low_confidence() {
    let cand = base_candidate();
    assert!(cand.validate().is_empty(), "{:?}", cand.validate());
    let back: CandidateProposal =
        serde_json::from_str(&serde_json::to_string(&cand).unwrap()).unwrap();
    assert_eq!(back, cand, "CandidateProposal roundtrip");

    // 缺失槽位 + 非低置信 → 违例
    let mut missing = cand.clone();
    missing.missing_slots = vec!["target_dir".into()];
    assert!(
        missing.validate().iter().any(|v| v.field == "confidence"),
        "缺槽位必须标 low"
    );
    missing.confidence = Confidence::Low;
    assert!(missing.validate().is_empty(), "{:?}", missing.validate());

    let mut empty = cand.clone();
    empty.proposal_summary = "".into();
    assert!(empty
        .validate()
        .iter()
        .any(|v| v.field == "proposal_summary"));

    let mut bad_premise = cand.clone();
    bad_premise.premise_ids = vec!["Bad ID".into()];
    assert!(bad_premise
        .validate()
        .iter()
        .any(|v| v.field == "premise_ids[0]"));

    let mut bad_action = cand.clone();
    bad_action.suggested_action.kind = " ".into();
    assert!(bad_action
        .validate()
        .iter()
        .any(|v| v.field == "suggested_action.kind"));

    // 凭据扫描覆盖输出文本
    let mut leak = cand.clone();
    leak.suggested_action.detail = Some("curl -H 'authorization: x'".into());
    assert!(leak
        .validate()
        .iter()
        .any(|v| v.field == "suggested_action.detail"));
}

// ---------- 基准集阈值走 PolicyConfig（docs/03 F） ----------

#[test]
fn benchmark_holdout_ready_respects_policy() {
    let set = BenchmarkSet {
        id: "b1".into(),
        version: "v1".into(),
        select: vec![item("s-1")],
        holdout: vec![item("h-1"), item("h-2")],
        canary: CanaryPartition::Fraction(0.1),
    };
    assert!(!set.holdout_ready(), "默认阈值 30 任务 / 300 步不达标");
    let lenient = PolicyConfig {
        holdout_min_tasks: 2,
        ..PolicyConfig::default()
    };
    assert!(set.holdout_ready_with(&lenient), "注入阈值后 2 任务即达标");
    let strict = PolicyConfig {
        holdout_min_tasks: 100,
        holdout_min_steps: 10_000,
        ..PolicyConfig::default()
    };
    assert!(!set.holdout_ready_with(&strict));
}
