//! H.14 已批提案应用管道（docs/03 v2.24）：把已批准且准入合格的 `prop-fric-*`
//! 指纹提案投影为运行时**生效规程**，注入上下文编译（「## 生效规程」块）。
//!
//! 纪律：本模块**全程只读**——权威真值始终在 `proposals/proposals.jsonl` 与
//! `trace.jsonl`（批准锚点复用 v2.23 的 [`build_report`] 对账结果），投影不落盘、
//! 不新增存储对象，每次调用即时重算。准入白名单 fail-closed：前缀 ∧
//! `operator=policy_update` ∧ `diff.candidate.suggested_action.kind=policy.precheck.add`
//! ∧ 批准锚点存在，四条件缺一即 `not_eligible`，绝不猜。

use std::collections::BTreeMap;
use std::path::Path;

use dendro_store::Result;
use serde::{Deserialize, Serialize};

use crate::context::{policy_block, PolicyRuleInput, POLICY_BLOCK_HEADER};
use crate::report::{build_report, read_jsonl_values};

/// H.14 准入前缀（docs/03 v2.24）：只有摩擦指纹提案可进入应用管道。
pub const FRIC_PREFIX: &str = "prop-fric-";
/// H.14 准入 operator 白名单值（proto `Operator::PolicyUpdate` 序列化形）。
pub const ELIGIBLE_OPERATOR: &str = "policy_update";
/// H.14 准入动作类型白名单值。
pub const ELIGIBLE_ACTION_KIND: &str = "policy.precheck.add";

/// P4 挂起数字判据（docs/05 P 组拍板）：`verdict=regressed` 且观察期分母
/// ≥ 此值才自动挂起；小样本回归只披露、不挂起。M 层元参数，调整走决策记录。
pub const REGRESSION_MIN_CALLS: usize = 30;

/// 生效规程单条投影（瞬时值，非权威对象）。`status`：
/// `active`（注入）| `suspended`（P4 实测回归挂起）| `withdrawn`（H.5 人工回滚）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivePolicyRule {
    pub proposal_id: String,
    pub tool: String,
    pub error_code: String,
    pub action_kind: String,
    pub detail: String,
    /// 批准锚点（RFC3339，与 v2.23 对账同源）。
    pub approved_at: String,
    pub status: String,
}

/// 被挡在准入外的已批准提案（pid + 不合格原因，供 `policies` CLI 显式披露）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotEligible {
    pub proposal_id: String,
    pub reason: String,
}

/// `policies --root` 的完整投影结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyProjection {
    /// 准入合格的全部规则（含 suspended/withdrawn，status 区分）。
    pub rules: Vec<ActivePolicyRule>,
    /// 已批准但未通过 H.14 准入的 prop-fric 提案。
    pub not_eligible: Vec<NotEligible>,
}

/// 确定性投影：读提案 journal + 复用 v2.23 对账（批准锚点与 verdict 单一来源）。
pub fn active_policy_rules(root: &Path) -> Result<PolicyProjection> {
    let report = build_report(root, usize::MAX)?;
    let journal = read_jsonl_values(&root.join("proposals").join("proposals.jsonl"));

    // H.5 人工回滚信号：journal 里 transition(next=withdrawn) 的提案不再注入。
    let mut withdrawn: Vec<String> = Vec::new();
    for rec in &journal {
        if rec.get("op").and_then(serde_json::Value::as_str) != Some("transition") {
            continue;
        }
        let next = rec.get("next").and_then(serde_json::Value::as_str);
        if next == Some("withdrawn") {
            if let Some(pid) = rec.get("proposal_id").and_then(serde_json::Value::as_str) {
                withdrawn.push(pid.to_string());
            }
        }
    }

    let mut ver_by_pid: BTreeMap<&str, _> = report
        .proposal_verifications
        .iter()
        .map(|v| (v.proposal_id.as_str(), v))
        .collect();

    let mut rules: Vec<ActivePolicyRule> = Vec::new();
    let mut not_eligible: Vec<NotEligible> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for rec in &journal {
        if rec.get("op").and_then(serde_json::Value::as_str) == Some("transition") {
            continue;
        }
        let p = rec.get("proposal").unwrap_or(rec);
        let pid = match p.get("proposal_id").and_then(serde_json::Value::as_str) {
            Some(s) if s.starts_with(FRIC_PREFIX) => s.to_string(),
            _ => continue,
        };
        if !seen.contains(&pid) {
            seen.push(pid.clone());
        } else {
            continue; // journal 追加式：同 id 只投影一次
        }
        let ver = match ver_by_pid.remove(pid.as_str()) {
            Some(v) => v,
            // 无批准锚点（草稿/驳回）→ 根本不进应用管道，不算 not_eligible
            None => continue,
        };
        let operator = p
            .get("operator")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let kind = p
            .pointer("/diff/candidate/suggested_action/kind")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("(缺失)");
        if operator != ELIGIBLE_OPERATOR {
            not_eligible.push(NotEligible {
                proposal_id: pid,
                reason: format!("operator={operator} ≠ {ELIGIBLE_OPERATOR}"),
            });
            continue;
        }
        if kind != ELIGIBLE_ACTION_KIND {
            not_eligible.push(NotEligible {
                proposal_id: pid,
                reason: format!("suggested_action.kind={kind} ≠ {ELIGIBLE_ACTION_KIND}"),
            });
            continue;
        }
        let detail = p
            .pointer("/diff/candidate/suggested_action/detail")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                p.pointer("/evidence/summary")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default();
        let status = if withdrawn.contains(&pid) {
            "withdrawn"
        } else if ver.verdict == "regressed" && ver.after_calls >= REGRESSION_MIN_CALLS {
            "suspended"
        } else {
            "active"
        };
        rules.push(ActivePolicyRule {
            proposal_id: pid,
            tool: ver.tool_name.clone(),
            error_code: ver.error_code.clone(),
            action_kind: kind.to_string(),
            detail,
            approved_at: ver.approved_at.clone(),
            status: status.to_string(),
        });
    }
    rules.sort_by(|a, b| a.proposal_id.cmp(&b.proposal_id));
    not_eligible.sort_by(|a, b| a.proposal_id.cmp(&b.proposal_id));
    Ok(PolicyProjection {
        rules,
        not_eligible,
    })
}

/// run 侧便捷入口：只回 `status=active` 的编译器输入；账本缺失或投影出错按
/// 「无生效规程」处理（fail-closed：错误绝不升级为注入或中断主循环）。
pub fn injectable_rules(root: &Path) -> Vec<PolicyRuleInput> {
    match active_policy_rules(root) {
        Ok(proj) => proj
            .rules
            .iter()
            .filter(|r| r.status == "active")
            .map(|r| PolicyRuleInput {
                proposal_id: r.proposal_id.clone(),
                tool: r.tool.clone(),
                error_code: r.error_code.clone(),
                detail: r.detail.clone(),
            })
            .collect(),
        Err(_) => vec![],
    }
}

/// P4/H.5 状态迁移留痕的幂等判定：投影里 `suspended` / `withdrawn` 的规则，
/// 若 trace 原文尚无对应 `gate.checked`（policy.suspended / policy.withdrawn）
/// 事件则需补一条（每次 run 至多一条/规则，已有即跳过——trace 即状态记忆）。
pub fn missing_transition_marks(
    proj: &PolicyProjection,
    trace_raw: &str,
) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    for r in &proj.rules {
        let gate = match r.status.as_str() {
            "suspended" => "policy.suspended",
            "withdrawn" => "policy.withdrawn",
            _ => continue,
        };
        let marked = trace_raw
            .lines()
            .any(|l| l.contains(&format!("\"gate\":\"{gate}\"")) && l.contains(&r.proposal_id));
        if !marked {
            out.push((gate, r.proposal_id.clone()));
        }
    }
    out
}

/// H.15 派生缓存与注入渲染的默认确定性截断行数（docs/03 v2.25，整条进退）。
pub const DEFAULT_MAX_LINES: usize = 40;

/// 投影 → active 规则的编译器输入（与 [`injectable_rules`] 同一转换，不重算投影）。
pub fn active_inputs(proj: &PolicyProjection) -> Vec<PolicyRuleInput> {
    proj.rules
        .iter()
        .filter(|r| r.status == "active")
        .map(|r| PolicyRuleInput {
            proposal_id: r.proposal_id.clone(),
            tool: r.tool.clone(),
            error_code: r.error_code.clone(),
            detail: r.detail.clone(),
        })
        .collect()
}

/// H.15 注入文本渲染：`suspended` / `withdrawn` / `not_eligible` **绝不出现**，
/// 行格式与 ContextCompiler「## 生效规程」块逐字节同口径（复用 [`policy_block`]）。
/// 超过 `max_lines` 整条丢弃尾部并显式末行提示；无 active 规则时返回空串（不伪造规程）。
pub fn injection_text(proj: &PolicyProjection, max_lines: usize) -> String {
    let inputs = active_inputs(proj);
    if inputs.is_empty() {
        return String::new();
    }
    let mut out = format!("{POLICY_BLOCK_HEADER}\n");
    for r in inputs.iter().take(max_lines) {
        out.push_str(&format!("{}\n", policy_block(r)));
    }
    if inputs.len() > max_lines {
        out.push_str(&format!(
            "…另有 {} 条未列出（`policies` 全量）\n",
            inputs.len() - max_lines
        ));
    }
    out
}
