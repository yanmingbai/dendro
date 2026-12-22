//! 提案落库与人工审批（docs/03 H.5）：`CandidateProposal` → `ProposalStore` 的
//! 确定性映射 + `Reviewer` 一提案一裁决的不可变闭环。
//!
//! 纪律：仅 `Accepted` 输出允许落库；被拦截输出严禁进提案生命周期。
//! trace 只复用现有标签（`proposal` / `error` / `decision.recorded`），不新造标签。

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use dendro_proto::{
    Approval, ApprovalReq, Authority, CandidateProposal, DecisionEvidence, DecisionOutcome,
    DecisionRecord, DecisionRecordedData, DecisionTarget, EffectMode, EffectTier, EventKind,
    Evidence, ExpectedGain, GateResult, Gates, Operator, Proposal, ProposalBudget,
    ProposalEventData, ProposalStage, ProposalStatus, ProposalValidation, Risk, RiskLevel,
    Rollback, RollbackPoint, Split, Target, TargetKind,
};
use dendro_store::{
    DecisionPutOutcome, DecisionStore, ProposalPutOutcome, ProposalStore, Result, StoreError,
    StoredProposal,
};

use crate::probe::sha256_hex;
use crate::trace_sink::TraceSink;

/// `CandidateProposal` → `Proposal` 的确定性映射（docs/03 H.5 映射表，逐字段口径）。
///
/// `evidence_traces` 为空时回落到 `source_trace_id`，保证 C.2「evidence 不可为空」。
pub fn proposal_from_candidate(
    candidate: &CandidateProposal,
    source_trace_id: &str,
    evidence_traces: &[String],
    created_at: DateTime<Utc>,
) -> Proposal {
    let canonical = serde_json::to_string(candidate).expect("候选序列化不应失败");
    let proposal_id = format!(
        "prop-{}",
        &sha256_hex(&format!("{source_trace_id}|{canonical}"))[..16]
    );
    let mut traces = evidence_traces.to_vec();
    if !traces.iter().any(|t| t == source_trace_id) {
        traces.push(source_trace_id.to_string());
    }
    Proposal {
        proposal_id: proposal_id.clone(),
        created_at,
        author: Authority::Agent,
        operator: map_operator(&candidate.suggested_action.kind),
        target: Target {
            kind: TargetKind::Route,
            id: source_trace_id.to_string(),
            version: None,
        },
        tier: EffectTier::U,
        evidence: Evidence {
            traces,
            summary: candidate.proposal_summary.clone(),
            loss_est: None,
        },
        hypothesis: format!(
            "若执行动作 {}，则摩擦「{}」可缓解（H.5 最小闭环，未经基准验证）",
            candidate.suggested_action.kind, candidate.proposal_summary
        ),
        diff: serde_json::json!({ "candidate": candidate }),
        expected_gain: ExpectedGain {
            time_ms: None,
            tokens: None,
            success_rate: None,
            confidence: candidate.confidence,
            reason: Some("最小闭环阶段：提案未经基准测定，量化收益未核实（H.5）".into()),
        },
        validation: ProposalValidation {
            split: Split {
                select: vec![],
                holdout: vec![format!("pending-{proposal_id}")],
                canary: None,
            },
            runs: 0,
            k: dendro_proto::PolicyConfig::default().pass_k as u32,
            reruns: 0,
            pass: "最小闭环阶段：未执行基准，回放/统计门留待应用阶段（H.5）".into(),
        },
        rollback: Rollback {
            to: format!("proposals.jsonl#{proposal_id}"),
            trigger: "人工复核驳回或应用阶段基准回归".into(),
        },
        risk: Risk {
            level: RiskLevel::R1,
            note: "最小闭环：提案未执行，风险随人工复核（H.5）".into(),
        },
        budget: ProposalBudget::default(),
        approval: Approval {
            required: Some(ApprovalReq::Auto),
            decision: None,
            by: None,
            at: None,
            reason: None,
        },
    }
}

fn map_operator(kind: &str) -> Operator {
    let k = kind.to_ascii_lowercase();
    if k.contains("repair") || k.contains("fix") {
        Operator::Repair
    } else if k.contains("prune") || k.contains("delete") {
        Operator::Prune
    } else if k.contains("merge") {
        Operator::Merge
    } else if k.contains("reroute") || k.contains("route") {
        Operator::Reroute
    } else if k.contains("policy") {
        Operator::PolicyUpdate
    } else {
        Operator::Synthesize
    }
}

/// `ingest-friction` 落库结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LedgerOutcome {
    Stored(String),
    Duplicate(String),
    /// 待批队列触顶（`StoreError::Capacity`），已写 `error` 事件留痕。
    CapacityBlocked(String),
}

/// Accepted 候选 → `ProposalStore` 的薄接线层（自带 trace 留痕）。
pub struct ProposalLedger {
    store: ProposalStore,
    sink: TraceSink,
    proposals_path: PathBuf,
}

impl ProposalLedger {
    /// 布局：`<root>/proposals/proposals.jsonl` + 复用 `<root>/trace.jsonl`。
    pub fn open(root: &Path) -> Result<Self> {
        let proposals_path = root.join("proposals").join("proposals.jsonl");
        Ok(Self {
            store: ProposalStore::open(&proposals_path)?,
            sink: TraceSink::open(root.join("trace.jsonl"), "proposal-ledger")?,
            proposals_path,
        })
    }

    pub fn store(&self) -> &ProposalStore {
        &self.store
    }

    pub fn proposals_path(&self) -> &Path {
        &self.proposals_path
    }

    /// 落库一条 Accepted 候选；容量拒绝留 `error`（class=`proposal.capacity`）后返回，
    /// 其余存储错误原样上抛。
    pub fn record_accepted(
        &mut self,
        candidate: &CandidateProposal,
        source_trace_id: &str,
        evidence_traces: &[String],
    ) -> Result<LedgerOutcome> {
        let proposal =
            proposal_from_candidate(candidate, source_trace_id, evidence_traces, Utc::now());
        self.record(&proposal, source_trace_id)
    }

    /// H.13 直构提案（如摩擦草稿）的落库入口：跳过 `proposal_from_candidate` 映射，
    /// 留痕与容量纪律与 `record_accepted` 完全一致。
    pub fn record_draft(&mut self, proposal: &Proposal) -> Result<LedgerOutcome> {
        let subject = proposal.proposal_id.clone();
        self.record(proposal, &subject)
    }

    fn record(&mut self, proposal: &Proposal, error_subject: &str) -> Result<LedgerOutcome> {
        let target_ref = format!("{}:{}", kind_str(proposal.target.kind), proposal.target.id);
        match self.store.put(proposal) {
            Ok(ProposalPutOutcome::Stored) => {
                self.sink.append(
                    &proposal.proposal_id,
                    "proposal",
                    EventKind::Proposal(ProposalEventData {
                        proposal_id: proposal.proposal_id.clone(),
                        target_ref,
                        stage: Some(ProposalStage::Created),
                        detail: Some(proposal.evidence.summary.clone()),
                    }),
                )?;
                Ok(LedgerOutcome::Stored(proposal.proposal_id.clone()))
            }
            Ok(ProposalPutOutcome::Duplicate) => {
                Ok(LedgerOutcome::Duplicate(proposal.proposal_id.clone()))
            }
            Err(StoreError::Capacity(msg)) => {
                self.sink.append(
                    error_subject,
                    "error",
                    EventKind::Error(dendro_proto::ErrorData {
                        class: "proposal.capacity".into(),
                        message: format!("提案 {target_ref} 落库被拒: {msg}"),
                        blame: dendro_proto::Blame::Step,
                        failure_class: dendro_proto::FailureClass::CommandEnvError,
                        loss_est_ms: 0,
                        loss_est_tokens: 0,
                    }),
                )?;
                Ok(LedgerOutcome::CapacityBlocked(msg))
            }
            Err(e) => Err(e),
        }
    }
}

fn kind_str(kind: TargetKind) -> &'static str {
    match kind {
        TargetKind::Capability => "capability",
        TargetKind::Channel => "channel",
        TargetKind::Fact => "fact",
        TargetKind::SelfModel => "self_model",
        TargetKind::ComputeProfile => "compute_profile",
        TargetKind::Policy => "policy",
        TargetKind::Metric => "metric",
        TargetKind::Route => "route",
        TargetKind::Operator => "operator",
        TargetKind::MetaParam => "meta_param",
    }
}

/// 待审条目（review 列表与交互展示用）。
#[derive(Debug, Clone)]
pub struct PendingItem {
    pub proposal_id: String,
    pub status: ProposalStatus,
    pub version: String,
    pub summary: String,
    pub premise_ids: Vec<String>,
    pub missing_slots: Vec<String>,
    pub confidence: String,
    pub action_kind: String,
    pub action_target: Option<String>,
    pub action_detail: Option<String>,
}

/// 人工审批器：一提案一裁决，裁决不可变（docs/03 H.5）。
pub struct Reviewer {
    proposals: ProposalStore,
    decisions: DecisionStore,
    sink: TraceSink,
    proposals_path: PathBuf,
}

impl Reviewer {
    /// 布局：`<root>/proposals/proposals.jsonl`、`<root>/decisions/decisions.jsonl`、
    /// 复用 `<root>/trace.jsonl`。
    pub fn open(root: &Path) -> Result<Self> {
        let proposals_path = root.join("proposals").join("proposals.jsonl");
        Ok(Self {
            proposals: ProposalStore::open(&proposals_path)?,
            decisions: DecisionStore::open(root.join("decisions").join("decisions.jsonl"))?,
            sink: TraceSink::open(root.join("trace.jsonl"), "review")?,
            proposals_path,
        })
    }

    pub fn proposals(&self) -> &ProposalStore {
        &self.proposals
    }

    pub fn decisions(&self) -> &DecisionStore {
        &self.decisions
    }

    /// 该提案是否已有不可变裁决（含人工与 `--auto-decision`）。
    pub fn is_decided(&self, proposal_id: &str) -> bool {
        self.decisions
            .all()
            .iter()
            .any(|r| r.proposal_id == proposal_id)
    }

    /// 待审 = 状态开放（draft/validated/approved）且尚无裁决记录。
    pub fn pending(&self) -> Vec<PendingItem> {
        let mut out = Vec::new();
        for id in self.proposals.proposal_ids() {
            let Ok(latest) = self.proposals.latest(&id) else {
                continue;
            };
            if !latest.status.is_open() || self.is_decided(&id) {
                continue;
            }
            out.push(display_item(latest));
        }
        out
    }

    /// 裁决一条提案：状态迁移 + `DecisionRecord` + trace 留痕。
    ///
    /// 已有裁决或状态已闭合 → `StoreError::Conflict`（严禁覆盖既决记录）。
    pub fn decide(
        &mut self,
        proposal_id: &str,
        approve: bool,
        reason: Option<&str>,
        reviewer: &str,
    ) -> Result<DecisionRecord> {
        let latest = self.proposals.latest(proposal_id)?.clone();
        if !latest.status.is_open() {
            return Err(StoreError::Conflict(format!(
                "提案 {proposal_id} 状态已闭合（{:?}），不得再裁决",
                latest.status
            )));
        }
        if self.is_decided(proposal_id) {
            return Err(StoreError::Conflict(format!(
                "提案 {proposal_id} 已有不可变裁决记录，一提案一裁决（docs/03 H.5）"
            )));
        }
        let reviewer = {
            let r = reviewer.trim();
            if r.is_empty() {
                "human".to_string()
            } else {
                r.to_string()
            }
        };
        let reason_text = reason.map(str::trim).filter(|r| !r.is_empty());
        let version_before = status_str(latest.status).to_string();
        let target_ref = format!(
            "{}:{}",
            kind_str(latest.proposal.target.kind),
            latest.proposal.target.id
        );

        // 状态迁移先行：proposals 库 journal 追加，原 put 记录不可变
        if approve {
            if latest.status == ProposalStatus::Draft {
                self.proposals
                    .transition(proposal_id, ProposalStatus::Validated, reason_text)?;
            }
            if self.proposals.status(proposal_id)? != ProposalStatus::Approved {
                self.proposals
                    .transition(proposal_id, ProposalStatus::Approved, reason_text)?;
            }
        } else {
            self.proposals
                .transition(proposal_id, ProposalStatus::Rejected, reason_text)?;
        }
        let version_after = status_str(self.proposals.status(proposal_id)?).to_string();

        // 留痕第一步：proposal 事件（stage=approved/rejected），其 id 进 evidence.traces
        let proposal_event_id = self.sink.append(
            proposal_id,
            "proposal",
            EventKind::Proposal(ProposalEventData {
                proposal_id: proposal_id.to_string(),
                target_ref: target_ref.clone(),
                stage: Some(if approve {
                    ProposalStage::Approved
                } else {
                    ProposalStage::Rejected
                }),
                detail: reason_text.map(str::to_string),
            }),
        )?;

        let now = Utc::now();
        let record = DecisionRecord {
            decision_id: format!("dec-{}", &sha256_hex(proposal_id)[..16]),
            created_at: now,
            proposal_id: proposal_id.to_string(),
            target: DecisionTarget {
                object_type: "proposal".into(),
                id: proposal_id.to_string(),
                version_before: Some(version_before),
                version_after: Some(version_after),
            },
            tier: latest.proposal.tier,
            effect_mode: EffectMode::HumanApproved,
            gates: if approve {
                approve_gates(&reviewer, &latest.version, reason_text)
            } else {
                reject_gates(&reviewer, reason_text)
            },
            evidence: DecisionEvidence {
                traces: vec![proposal_event_id.clone()],
                stats_snapshot: None,
            },
            rollback_point: RollbackPoint {
                reference: self.proposals_path.display().to_string(),
                version: latest.version.clone(),
                how: if approve {
                    "append-only 提案库：本记录对应 draft→approved 状态推进（非能力晋升）；\
                     纠正方式是新提案取代，回滚点为提案内容哈希"
                        .into()
                } else {
                    "驳回提案保留在库供统计（docs/03 C.2）；复活须新提案，回滚点为提案内容哈希"
                        .into()
                },
            },
            approver: reviewer.clone(),
            outcome: if approve {
                DecisionOutcome::Applied
            } else {
                DecisionOutcome::Rejected
            },
        };

        match self.decisions.put(&record)? {
            DecisionPutOutcome::Duplicate => {
                return Err(StoreError::Conflict(format!(
                    "裁决记录 {} 已存在（decision_id 冲突，拒绝覆盖）",
                    record.decision_id
                )));
            }
            DecisionPutOutcome::Stored => {}
        }

        self.sink.append(
            proposal_id,
            "decision.recorded",
            EventKind::DecisionRecorded(DecisionRecordedData {
                decision_id: record.decision_id.clone(),
                proposal_id: record.proposal_id.clone(),
                target_ref,
                tier: record.tier,
                effect_mode: record.effect_mode,
                gates: record.gates.clone(),
                rollback_point: record.rollback_point.clone(),
                approver: record.approver.clone(),
            }),
        )?;
        Ok(record)
    }
}

fn status_str(status: ProposalStatus) -> &'static str {
    match status {
        ProposalStatus::Draft => "draft",
        ProposalStatus::Validated => "validated",
        ProposalStatus::Approved => "approved",
        ProposalStatus::Applied => "applied",
        ProposalStatus::Promoted => "promoted",
        ProposalStatus::RolledBack => "rolled_back",
        ProposalStatus::Rejected => "rejected",
    }
}

/// 批准口径见 docs/03 H.5：违宪/静态门真实执行；回放/统计/风险属应用阶段，
/// 本决策仅推进提案状态，pass=true 并在 detail 显式登记边界。
fn approve_gates(reviewer: &str, version: &str, reason: Option<&str>) -> Gates {
    let stage_note =
        "最小闭环阶段：本决策仅推进提案状态（draft→approved），基准门禁留待应用阶段（H.5）";
    Gates {
        constitutional: Some(GateResult {
            pass: true,
            detail: Some(format!("人工复核无违宪点（reviewer={reviewer}）")),
        }),
        static_check: Some(GateResult {
            pass: true,
            detail: Some(format!(
                "ProposalStore 入库时 Proposal::validate 已通过（content_hash={}）",
                &version[..12.min(version.len())]
            )),
        }),
        replay: Some(GateResult {
            pass: true,
            detail: Some(stage_note.into()),
        }),
        statistics: Some(GateResult {
            pass: true,
            detail: Some(stage_note.into()),
        }),
        risk: Some(GateResult {
            pass: true,
            detail: Some(match reason {
                Some(r) => format!("人工批准，复核意见：{r}｜{stage_note}"),
                None => format!("人工批准（R1，低风险随复核）｜{stage_note}"),
            }),
        }),
    }
}

/// 驳回口径：仅违宪门必录；风险门记驳回理由（未通过裁决）。
fn reject_gates(reviewer: &str, reason: Option<&str>) -> Gates {
    Gates {
        constitutional: Some(GateResult {
            pass: true,
            detail: Some(format!(
                "人工复核未触及宪章条款；驳回是复核判断（reviewer={reviewer}）"
            )),
        }),
        static_check: None,
        replay: None,
        statistics: None,
        risk: Some(GateResult {
            pass: false,
            detail: Some(
                reason
                    .unwrap_or("复核者未给出理由，按证据不足驳回")
                    .to_string(),
            ),
        }),
    }
}

fn display_item(latest: &StoredProposal) -> PendingItem {
    let p = &latest.proposal;
    let candidate = p.diff.get("candidate");
    let str_vec = |key: &str| -> Vec<String> {
        candidate
            .and_then(|c| c.get(key))
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|s| s.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let action = candidate.and_then(|c| c.get("suggested_action"));
    let opt_str = |key: &str| -> Option<String> {
        action
            .and_then(|a| a.get(key))
            .and_then(|v| v.as_str())
            .map(str::to_string)
    };
    PendingItem {
        proposal_id: p.proposal_id.clone(),
        status: latest.status,
        version: latest.version.clone(),
        summary: p.evidence.summary.clone(),
        premise_ids: str_vec("premise_ids"),
        missing_slots: str_vec("missing_slots"),
        confidence: serde_json::to_string(&p.expected_gain.confidence)
            .unwrap_or_default()
            .trim_matches('"')
            .to_string(),
        action_kind: opt_str("kind").unwrap_or_default(),
        action_target: opt_str("target"),
        action_detail: opt_str("detail"),
    }
}
