//! H.13 高频摩擦 → 待人工审批 `Proposal` 草稿派生（docs/03 v2.21）。
//!
//! 纪律：全部确定性、零 LLM 调用；只产出草稿**绝不自动生效**（`approval.required=Human`、
//! `diff.status="pending_review"`）；确定性去重键 `prop-fric-<sha8(tool:code)>` 保证
//! 多次运行幂等（待审/已批/已拒均跳过）；`--dry-run` 零写入（不打开 store、不创建任何文件）。
//! trace 只复用既有标签（经 `ProposalLedger::record_draft` 留痕）。

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use chrono::Utc;
use dendro_proto::{
    Approval, ApprovalReq, Authority, CandidateProposal, Confidence, EffectTier, Evidence,
    ExpectedGain, Operator, Proposal, ProposalBudget, ProposalValidation, Risk, RiskLevel,
    Rollback, Split, SuggestedAction, Target, TargetKind,
};
use dendro_store::Result;

use crate::probe::sha256_hex;
use crate::report::build_report;
use crate::review::{LedgerOutcome, ProposalLedger};

/// 单条拟派生 / 已派生草稿（确定性字段全部来自 H.12 聚合）。
#[derive(Debug, Clone, PartialEq)]
pub struct FrictionDraftInfo {
    pub proposal_id: String,
    pub tool_name: String,
    pub error_code: String,
    pub count: usize,
    /// 占摩擦总数比例（百分数，0–100）。
    pub share_pct: f64,
    pub title: String,
    pub action_detail: String,
    pub evidence_ids: Vec<String>,
    /// 派生前库中已存在同指纹（待审/已批/已拒）；dry-run 时用于标注「已存在」。
    pub already_exists: bool,
}

/// `propose_from_friction` 汇总。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProposeOutcome {
    pub dry_run: bool,
    /// trace 中摩擦事件总数（H.12 KPI 口径）。
    pub friction_total: usize,
    /// 达阈值（count ≥ min_count）且进入 top_n 的组。
    pub drafts: Vec<FrictionDraftInfo>,
    /// 正式运行实际新落库的 proposal_id。
    pub created: Vec<String>,
    /// 库中已有同指纹 → 跳过（含 store 层 Duplicate 兜底）。
    pub skipped_existing: Vec<String>,
    /// 待批队列触顶等容量拒绝（显式报出，不静默）。
    pub capacity_blocked: Vec<String>,
}

/// 确定性去重键：与计数无关，摩擦增长不换 id。
pub fn friction_proposal_id(tool_name: &str, error_code: &str) -> String {
    format!(
        "prop-fric-{}",
        &sha256_hex(&format!("{tool_name}:{error_code}"))[..8]
    )
}

/// 纯确定性模板建议（按 tool × code 三分支，零 LLM）。
fn template_action(tool_name: &str, error_code: &str) -> String {
    if tool_name == "Bash" && error_code.contains("NONZERO_EXIT") {
        "命令前预检：先校验路径/依赖存在性再执行；退出码分类留痕，反复失败的命令沉淀为确定性替代规程（H.13 模板）".to_string()
    } else if tool_name == "Edit" && error_code.contains("TOOL_ERROR") {
        "编辑前精确读原文：编辑区间先重读文件并逐字节校验 old_string，失配即重读后再改，禁止凭记忆盲改（H.13 模板）".to_string()
    } else {
        format!("为 {tool_name} 类失败补充执行前预检与失败分类，把稳定成功路径沉淀为确定性规程（H.13 模板）")
    }
}

/// 只读解析 `<root>/proposals/proposals.jsonl` 提取既有 proposal_id。
/// 不打开 `ProposalStore`（后者会建目录），保证 dry-run 零写入。
fn existing_proposal_ids(root: &Path) -> Vec<String> {
    let path = root.join("proposals").join("proposals.jsonl");
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for line in BufReader::new(file).lines().map_while(|l| l.ok()) {
        let Ok(rec) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        match rec.get("op").and_then(|v| v.as_str()) {
            Some("put") => {
                if let Some(id) = rec
                    .pointer("/proposal/proposal_id")
                    .and_then(|v| v.as_str())
                {
                    ids.push(id.to_string());
                }
            }
            Some("transition") => {
                if let Some(id) = rec.get("proposal_id").and_then(|v| v.as_str()) {
                    ids.push(id.to_string());
                }
            }
            _ => {}
        }
    }
    ids
}

/// 高频摩擦组 → 待审草稿 `Proposal`（H.5 直构变体：id/口径见 H.13）。
fn draft_proposal(d: &FrictionDraftInfo) -> Proposal {
    let candidate = CandidateProposal {
        proposal_summary: d.title.clone(),
        premise_ids: vec![],
        missing_slots: vec![],
        confidence: Confidence::Low,
        suggested_action: SuggestedAction {
            kind: "policy.precheck.add".to_string(),
            target: Some(format!("tool:{}", d.tool_name)),
            detail: Some(d.action_detail.clone()),
        },
    };
    Proposal {
        proposal_id: d.proposal_id.clone(),
        created_at: Utc::now(),
        author: Authority::Agent,
        operator: Operator::PolicyUpdate,
        target: Target {
            kind: TargetKind::Policy,
            id: d.proposal_id.clone(),
            version: None,
        },
        tier: EffectTier::U,
        evidence: Evidence {
            traces: d.evidence_ids.clone(),
            summary: d.title.clone(),
            loss_est: None,
        },
        hypothesis: format!(
            "若为 {} × {} 失败补上「{}」，则该类摩擦占比可下降；采纳后可用回放/基准对照证伪（H.13，未验证）",
            d.tool_name, d.error_code, d.action_detail
        ),
        diff: serde_json::json!({
            "candidate": candidate,
            "status": "pending_review",
            "requires_human_approval": true,
            "auto_apply": false,
            "source": "qoder-friction-audit",
            "tool_name": d.tool_name,
            "error_code": d.error_code,
            "count": d.count,
            "share": d.share_pct / 100.0,
        }),
        expected_gain: ExpectedGain {
            time_ms: None,
            tokens: None,
            success_rate: None,
            confidence: Confidence::Low,
            reason: Some(
                "草稿阶段：未经基准测定，量化收益未核实，不得计为已生效收益（H.13）".to_string(),
            ),
        },
        validation: ProposalValidation {
            split: Split {
                select: vec![],
                holdout: vec![format!("pending-{}", d.proposal_id)],
                canary: None,
            },
            runs: 0,
            k: dendro_proto::PolicyConfig::default().pass_k as u32,
            reruns: 0,
            pass: "草稿阶段：未执行基准，回放/统计门留待人工批准后的应用阶段（H.13）".to_string(),
        },
        rollback: Rollback {
            to: format!("proposals.jsonl#{}", d.proposal_id),
            trigger: "人工复核驳回或应用阶段基准回归".to_string(),
        },
        risk: Risk {
            level: RiskLevel::R1,
            note: "草稿不执行任何动作，风险随人工复核（H.13）".to_string(),
        },
        budget: ProposalBudget::default(),
        approval: Approval {
            required: Some(ApprovalReq::Human),
            decision: None,
            by: None,
            at: None,
            reason: None,
        },
    }
}

/// 派生主入口：H.12 聚合同口径筛组 → 去重 → （非 dry-run）经 `ProposalLedger` 落草稿。
pub fn propose_from_friction(
    root: &Path,
    min_count: usize,
    top_n: usize,
    dry_run: bool,
) -> Result<ProposeOutcome> {
    let report = build_report(root, usize::MAX)?;
    let existing = existing_proposal_ids(root);
    let mut outcome = ProposeOutcome {
        dry_run,
        friction_total: report.kpi.friction_total,
        ..Default::default()
    };
    for item in report
        .top_friction
        .iter()
        .filter(|i| i.count >= min_count && !i.sample_event_ids.is_empty())
        .take(top_n)
    {
        let share_pct = item.share * 100.0;
        let proposal_id = friction_proposal_id(&item.tool_name, &item.error_code);
        let already_exists = existing.iter().any(|id| id == &proposal_id);
        let draft = FrictionDraftInfo {
            title: format!(
                "高频摩擦规程：{} × {}（{} 次 / {:.1}%）",
                item.tool_name, item.error_code, item.count, share_pct
            ),
            action_detail: template_action(&item.tool_name, &item.error_code),
            proposal_id,
            tool_name: item.tool_name.clone(),
            error_code: item.error_code.clone(),
            count: item.count,
            share_pct,
            evidence_ids: item.sample_event_ids.clone(),
            already_exists,
        };
        outcome.drafts.push(draft);
    }

    if dry_run {
        outcome.skipped_existing = outcome
            .drafts
            .iter()
            .filter(|d| d.already_exists)
            .map(|d| d.proposal_id.clone())
            .collect();
        return Ok(outcome);
    }

    let mut ledger = ProposalLedger::open(root)?;
    for draft in &outcome.drafts {
        if draft.already_exists {
            outcome.skipped_existing.push(draft.proposal_id.clone());
            continue;
        }
        match ledger.record_draft(&draft_proposal(draft))? {
            LedgerOutcome::Stored(id) => outcome.created.push(id),
            LedgerOutcome::Duplicate(id) => outcome.skipped_existing.push(id),
            LedgerOutcome::CapacityBlocked(msg) => outcome.capacity_blocked.push(msg),
        }
    }
    Ok(outcome)
}
