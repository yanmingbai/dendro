//! GWT 工作空间与无状态 LLM 适配器契约（docs/03 H，v2.1）。
//!
//! 把「读结构化上下文 → 产结构化提案」定死为最小数据契约；不接任何真实模型。
//! 适配器无状态、无生效权：输出只是候选，必须进提案流程过门禁（docs/03 C）。

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::common::{object_id_ok, scan_text, Confidence, Violation};

/// 适配器输入：一轮任务的结构化上下文快照。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceSnapshot {
    pub trace_id: String,
    pub current_goal: String,
    #[serde(default)]
    pub active_constraints: Vec<String>,
    /// 只准放已 verified 的 Fact id；调用方负责先核验状态，契约层校验标识格式（docs/03 H.1）。
    #[serde(default)]
    pub grounded_facts: Vec<String>,
    #[serde(default)]
    pub recent_anomalies: Vec<String>,
    pub token_budget: usize,
    pub created_at: DateTime<Utc>,
}

impl WorkspaceSnapshot {
    pub fn validate(&self) -> Vec<Violation> {
        let mut out = Vec::new();
        if self.trace_id.trim().is_empty() {
            out.push(Violation::new("trace_id", "不能为空"));
        }
        scan_text(&self.trace_id, "trace_id", &mut out);
        if self.current_goal.trim().is_empty() {
            out.push(Violation::new("current_goal", "不能为空（docs/03 H.1）"));
        }
        scan_text(&self.current_goal, "current_goal", &mut out);
        for (i, text) in self.active_constraints.iter().enumerate() {
            let field = format!("active_constraints[{i}]");
            scan_text(text, &field, &mut out);
            if text.trim().is_empty() {
                out.push(Violation::new(field, "不能为空"));
            }
        }
        for (i, id) in self.grounded_facts.iter().enumerate() {
            let field = format!("grounded_facts[{i}]");
            scan_text(id, &field, &mut out);
            if !object_id_ok(id) {
                out.push(Violation::new(
                    field,
                    "必须是合法 Fact id（小写字母 / 数字 / - . _）",
                ));
            }
        }
        for (i, text) in self.recent_anomalies.iter().enumerate() {
            let field = format!("recent_anomalies[{i}]");
            scan_text(text, &field, &mut out);
            if text.trim().is_empty() {
                out.push(Violation::new(field, "不能为空"));
            }
        }
        if self.token_budget == 0 {
            out.push(Violation::new("token_budget", "必须 > 0（docs/03 H.1）"));
        }
        out
    }
}

/// 结构化动作描述：可扩展的东西是数据（kind 为动作族标识），不是枚举代码。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuggestedAction {
    pub kind: String,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
}

impl SuggestedAction {
    pub fn validate(&self, field: &str, out: &mut Vec<Violation>) {
        if self.kind.trim().is_empty() {
            out.push(Violation::new(format!("{field}.kind"), "不能为空"));
        }
        scan_text(&self.kind, &format!("{field}.kind"), out);
        if let Some(target) = &self.target {
            scan_text(target, &format!("{field}.target"), out);
        }
        if let Some(detail) = &self.detail {
            scan_text(detail, &format!("{field}.detail"), out);
        }
    }
}

/// 适配器输出：候选提案；无生效权，须进 docs/03 C 流程。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateProposal {
    pub proposal_summary: String,
    #[serde(default)]
    pub premise_ids: Vec<String>,
    #[serde(default)]
    pub missing_slots: Vec<String>,
    pub confidence: Confidence,
    pub suggested_action: SuggestedAction,
}

impl CandidateProposal {
    pub fn validate(&self) -> Vec<Violation> {
        let mut out = Vec::new();
        if self.proposal_summary.trim().is_empty() {
            out.push(Violation::new(
                "proposal_summary",
                "不能为空（docs/03 H.2）",
            ));
        }
        scan_text(&self.proposal_summary, "proposal_summary", &mut out);
        for (i, id) in self.premise_ids.iter().enumerate() {
            let field = format!("premise_ids[{i}]");
            scan_text(id, &field, &mut out);
            if !object_id_ok(id) {
                out.push(Violation::new(field, "必须是合法对象 id"));
            }
        }
        for (i, slot) in self.missing_slots.iter().enumerate() {
            let field = format!("missing_slots[{i}]");
            scan_text(slot, &field, &mut out);
            if slot.trim().is_empty() {
                out.push(Violation::new(field, "不能为空"));
            }
        }
        // 缺失槽位必须显式标低置信度（docs/03 H.2）
        if !self.missing_slots.is_empty() && self.confidence != Confidence::Low {
            out.push(Violation::new(
                "confidence",
                "missing_slots 非空时必须标 low 置信度（docs/03 H.2）",
            ));
        }
        self.suggested_action.validate("suggested_action", &mut out);
        out
    }
}
