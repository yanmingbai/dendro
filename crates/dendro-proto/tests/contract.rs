use chrono::Utc;
use dendro_proto::*;

fn base_cap() -> Capability {
    Capability {
        id: "demo-task".into(),
        version: "v1".into(),
        kind: CapabilityKind::Playbook,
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
fn proposal_meta_requires_human() {
    let mut p = valid_proposal();
    p.layer = Layer::Meta;
    p.approval.required = Some(ApprovalReq::Auto);
    assert!(p.validate().iter().any(|v| v.field == "approval.required"));
    p.approval.required = Some(ApprovalReq::Human);
    assert!(p.validate().is_empty());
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
        layer: Layer::Object,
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
    ]
}

#[test]
fn trace_all_events_roundtrip_and_validate() {
    let events = all_event_samples();
    assert_eq!(events.len(), 23, "覆盖 docs/04 §3 全部事件");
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
    for required in [
        "idea.logged",
        "request.raised",
        "consequence.assessed",
        "friction.detected",
        "unattended.start",
        "unattended.stop",
        "unattended.renewed",
        "unattended.expired",
        "injection.attempt",
    ] {
        assert!(tags.contains(required), "缺少事件 {required}");
    }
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
