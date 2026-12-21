//! 对象契约（docs/03 E.1–E.5，v3）：Fact / SelfModel / ComputeProfile / DecisionRecord / 容量三件套。
//!
//! 写入纪律贯穿全部对象：增量条目 + 稳定 id；禁止整块重写；
//! 探针通过且内容未变 → NOOP 只刷 `last_verified`；派生对象只写 derived 视图，不回写源对象。

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::common::{object_id_ok, scan_text, sha256_hex_ok, Cost, Trust, Violation};
use crate::proposal::EffectTier;

/// `active + shadow` 的安全上限（docs/03 A.2 / E.5）：控方差不控均值，主控为容量三件套。
pub const CAPACITY_SAFETY_CAP: usize = 40;

// ---------- 探针 ----------

/// 探针（docs/03 E.1 / E.3）：只读或限于安全动作族，不得写世界。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Probe {
    pub kind: String,
    pub spec: String,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub parse: Option<String>,
}

impl Probe {
    pub fn validate(&self, field: &str, out: &mut Vec<Violation>) {
        if self.kind.trim().is_empty() {
            out.push(Violation::new(format!("{field}.kind"), "不能为空"));
        }
        if self.spec.trim().is_empty() {
            out.push(Violation::new(format!("{field}.spec"), "不能为空"));
        }
    }
}

// ---------- E.1 Fact ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FactStatus {
    Proposed,
    Verified,
    Stale,
    Retired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FactSource {
    Probe,
    Human,
    External,
}

/// 探针输出哈希 + trace id；敏感值只存哈希（docs/03 E.1）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactEvidence {
    pub output_hash: String,
    #[serde(default)]
    pub trace_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactLineage {
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub step_id: Option<String>,
    pub created_at: NaiveDate,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fact {
    pub id: String,
    pub version: String,
    pub subject: String,
    pub predicate: String,
    pub value: serde_json::Value,
    pub probe: Probe,
    pub status: FactStatus,
    pub trust: Trust,
    pub source: FactSource,
    /// verified 时必填；NOOP 只刷此字段。
    #[serde(default)]
    pub last_verified: Option<DateTime<Utc>>,
    pub evidence: FactEvidence,
    pub lineage: FactLineage,
    #[serde(default)]
    pub notes: Option<String>,
}

impl Fact {
    /// 断言 + 探针的内容哈希：断言或探针变更必须换版本（docs/03 E.1）。
    ///
    /// 不含 `version` / `status` / `last_verified` / `evidence`，因此探针重跑不会产生新版本。
    pub fn assertion_hash(&self) -> String {
        use sha2::{Digest, Sha256};
        let value = serde_json::to_vec(&self.value).expect("fact value 序列化不应失败");
        let probe = serde_json::to_vec(&self.probe).expect("probe 序列化不应失败");
        let mut hasher = Sha256::new();
        hasher.update(self.subject.as_bytes());
        hasher.update([0u8]);
        hasher.update(self.predicate.as_bytes());
        hasher.update([0u8]);
        hasher.update(&value);
        hasher.update([0u8]);
        hasher.update(&probe);
        format!("{:x}", hasher.finalize())
    }

    /// NOOP：探针通过且内容未变，只刷 `last_verified`（docs/03 E.1）。
    pub fn refresh_verified(&mut self, at: DateTime<Utc>) {
        self.last_verified = Some(at);
    }

    /// 探针结果与断言不一致 → `stale`：依赖它的能力 / 计划不得再把它当前提依据。
    pub fn mark_stale(&mut self) {
        self.status = FactStatus::Stale;
    }

    pub fn validate(&self) -> Vec<Violation> {
        let mut out = Vec::new();
        if !object_id_ok(&self.id) {
            out.push(Violation::new(
                "id",
                "必须是非空稳定标识（小写字母 / 数字 / - . _）",
            ));
        }
        if self.version.trim().is_empty() {
            out.push(Violation::new("version", "不能为空"));
        }
        if self.subject.trim().is_empty() {
            out.push(Violation::new("subject", "不能为空"));
        }
        if self.predicate.trim().is_empty() {
            out.push(Violation::new("predicate", "不能为空"));
        }
        if self.value.is_null() {
            out.push(Violation::new("value", "断言值不能为空"));
        }
        self.probe.validate("probe", &mut out);
        if !sha256_hex_ok(&self.evidence.output_hash) {
            out.push(Violation::new(
                "evidence.output_hash",
                "必须是 64 位十六进制哈希（敏感值只存哈希）",
            ));
        }
        if self.status == FactStatus::Verified && self.last_verified.is_none() {
            out.push(Violation::new(
                "last_verified",
                "verified 必须记录最近一次探针通过时间（E.1）",
            ));
        }
        if self.source == FactSource::External && self.trust != Trust::Untrusted {
            out.push(Violation::new(
                "trust",
                "外部来源一律 untrusted（宪法 A11）",
            ));
        }
        if self.trust == Trust::Untrusted
            && self.status == FactStatus::Verified
            && self.source != FactSource::Human
        {
            out.push(Violation::new(
                "trust",
                "untrusted 来源不得直接写入断言，须经人工确认转写（宪法 A11）",
            ));
        }
        let value_text = self.value.to_string();
        scan_text(&value_text, "value", &mut out);
        if let Some(notes) = &self.notes {
            scan_text(notes, "notes", &mut out);
        }
        out
    }
}

// ---------- E.2 SelfModel ----------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    pub from_ts: DateTime<Utc>,
    pub to_ts: DateTime<Utc>,
    pub trace_count: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapabilityStat {
    pub capability_id: String,
    pub version: String,
    pub runs: u64,
    pub success_rate: f64,
    #[serde(default)]
    pub pass_k: Option<f64>,
    #[serde(default)]
    pub avg_cost: Option<Cost>,
    #[serde(default)]
    pub failure_modes: Vec<String>,
    /// 样本不足必须显式标注（E.2）。
    #[serde(default)]
    pub insufficient: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChannelStat {
    pub channel_id: String,
    pub success_rate: f64,
    pub p50_ms: u64,
    #[serde(default)]
    pub insufficient: bool,
}

/// 覆盖缺口：口径 = 实际使用精度，不是检索命中数（E.2）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoverageGap {
    pub intent_cluster: String,
    #[serde(default)]
    pub actual_usage_accuracy: Option<f64>,
    pub sample_n: u64,
    #[serde(default)]
    pub insufficient: bool,
}

/// 腐化：口径 = 契约与结果不一致（E.2）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Corruption {
    pub capability_id: String,
    pub mismatch: String,
    #[serde(default)]
    pub evidence_trace_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SelfModel {
    pub id: String,
    pub derived_at: DateTime<Utc>,
    pub source_window: Window,
    pub capabilities: Vec<CapabilityStat>,
    pub channels: Vec<ChannelStat>,
    pub coverage_gaps: Vec<CoverageGap>,
    pub corruptions: Vec<Corruption>,
}

fn ratio_ok(v: f64) -> bool {
    v.is_finite() && (0.0..=1.0).contains(&v)
}

impl SelfModel {
    pub fn validate(&self) -> Vec<Violation> {
        let mut out = Vec::new();
        if !object_id_ok(&self.id) {
            out.push(Violation::new("id", "必须是非空稳定标识"));
        }
        if self.source_window.from_ts > self.source_window.to_ts {
            out.push(Violation::new("source_window", "from_ts 不得晚于 to_ts"));
        }
        for (i, stat) in self.capabilities.iter().enumerate() {
            let field = format!("capabilities[{i}]");
            if stat.capability_id.trim().is_empty() || stat.version.trim().is_empty() {
                out.push(Violation::new(
                    format!("{field}.capability_id"),
                    "必须带能力 id 与版本",
                ));
            }
            if !ratio_ok(stat.success_rate) {
                out.push(Violation::new(
                    format!("{field}.success_rate"),
                    "必须是 [0,1] 内的比率",
                ));
            }
            if let Some(p) = stat.pass_k {
                if !ratio_ok(p) {
                    out.push(Violation::new(
                        format!("{field}.pass_k"),
                        "必须是 [0,1] 内的比率",
                    ));
                }
            }
            if stat.runs == 0 && !stat.insufficient {
                out.push(Violation::new(
                    format!("{field}.insufficient"),
                    "零样本必须显式标 insufficient（E.2）",
                ));
            }
            for mode in &stat.failure_modes {
                scan_text(mode, &format!("{field}.failure_modes"), &mut out);
            }
        }
        for (i, stat) in self.channels.iter().enumerate() {
            if !ratio_ok(stat.success_rate) {
                out.push(Violation::new(
                    format!("channels[{i}].success_rate"),
                    "必须是 [0,1] 内的比率",
                ));
            }
        }
        for (i, gap) in self.coverage_gaps.iter().enumerate() {
            let field = format!("coverage_gaps[{i}]");
            if gap.intent_cluster.trim().is_empty() {
                out.push(Violation::new(
                    format!("{field}.intent_cluster"),
                    "不能为空",
                ));
            }
            if let Some(acc) = gap.actual_usage_accuracy {
                if !ratio_ok(acc) {
                    out.push(Violation::new(
                        format!("{field}.actual_usage_accuracy"),
                        "必须是 [0,1] 内的比率",
                    ));
                }
            }
            if gap.sample_n == 0 && !gap.insufficient {
                out.push(Violation::new(
                    format!("{field}.insufficient"),
                    "零样本必须显式标 insufficient（E.2）",
                ));
            }
            scan_text(
                &gap.intent_cluster,
                &format!("{field}.intent_cluster"),
                &mut out,
            );
        }
        for (i, corruption) in self.corruptions.iter().enumerate() {
            let field = format!("corruptions[{i}]");
            if corruption.mismatch.trim().is_empty() {
                out.push(Violation::new(
                    format!("{field}.mismatch"),
                    "必须写明契约与结果的不一致",
                ));
            }
            if corruption.evidence_trace_ids.is_empty() {
                out.push(Violation::new(
                    format!("{field}.evidence_trace_ids"),
                    "必须引用证据 trace",
                ));
            }
            scan_text(&corruption.mismatch, &format!("{field}.mismatch"), &mut out);
        }
        out
    }
}

// ---------- E.3 ComputeProfile ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ComputeTier {
    Strong,
    Standard,
    Weak,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Availability {
    Available,
    Degraded,
    Unavailable,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ComputeCost {
    #[serde(default)]
    pub input_per_1k: Option<f64>,
    #[serde(default)]
    pub output_per_1k: Option<f64>,
    #[serde(default)]
    pub unit: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComputeProfile {
    pub id: String,
    pub backend: String,
    pub model_id: String,
    pub model_version: String,
    pub tier: ComputeTier,
    pub context_window: u64,
    #[serde(default)]
    pub cost: Option<ComputeCost>,
    pub availability: Availability,
    pub last_verified: DateTime<Utc>,
    pub probe: Probe,
    #[serde(default)]
    pub notes: Option<String>,
}

impl ComputeProfile {
    /// 只有 strong 档位可发起 M 层提案（docs/02 §3、docs/03 E.3）。
    pub fn can_propose_meta(&self) -> bool {
        self.tier == ComputeTier::Strong
    }

    pub fn validate(&self) -> Vec<Violation> {
        let mut out = Vec::new();
        if !object_id_ok(&self.id) {
            out.push(Violation::new("id", "必须是非空稳定标识"));
        }
        for (field, value) in [
            ("backend", &self.backend),
            ("model_id", &self.model_id),
            ("model_version", &self.model_version),
        ] {
            if value.trim().is_empty() {
                out.push(Violation::new(field, "不能为空"));
            }
        }
        if self.context_window == 0 {
            out.push(Violation::new("context_window", "必须 > 0"));
        }
        if let Some(cost) = &self.cost {
            for (field, value) in [
                ("cost.input_per_1k", cost.input_per_1k),
                ("cost.output_per_1k", cost.output_per_1k),
            ] {
                if let Some(v) = value {
                    if !v.is_finite() || v < 0.0 {
                        out.push(Violation::new(field, "必须是非负有限数值"));
                    }
                }
            }
        }
        self.probe.validate("probe", &mut out);
        if let Some(notes) = &self.notes {
            scan_text(notes, "notes", &mut out);
        }
        out
    }
}

// ---------- E.4 DecisionRecord ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectMode {
    HumanApproved,
    HumanConfirmed,
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionOutcome {
    Applied,
    Rejected,
    RolledBack,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateResult {
    pub pass: bool,
    #[serde(default)]
    pub detail: Option<String>,
}

/// 五道门：违宪（第一道）/ 静态 / 回放 / 统计 / 风险（docs/03 E.4）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gates {
    #[serde(default)]
    pub constitutional: Option<GateResult>,
    #[serde(default)]
    pub static_check: Option<GateResult>,
    #[serde(default)]
    pub replay: Option<GateResult>,
    #[serde(default)]
    pub statistics: Option<GateResult>,
    #[serde(default)]
    pub risk: Option<GateResult>,
}

impl Gates {
    pub fn entries(&self) -> [(&'static str, Option<&GateResult>); 5] {
        [
            ("constitutional", self.constitutional.as_ref()),
            ("static_check", self.static_check.as_ref()),
            ("replay", self.replay.as_ref()),
            ("statistics", self.statistics.as_ref()),
            ("risk", self.risk.as_ref()),
        ]
    }

    pub fn all_recorded(&self) -> bool {
        self.entries().iter().all(|(_, r)| r.is_some())
    }

    pub fn all_passed(&self) -> bool {
        self.entries()
            .iter()
            .all(|(_, r)| r.is_some_and(|g| g.pass))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionTarget {
    pub object_type: String,
    pub id: String,
    #[serde(default)]
    pub version_before: Option<String>,
    #[serde(default)]
    pub version_after: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DecisionEvidence {
    #[serde(default)]
    pub traces: Vec<String>,
    #[serde(default)]
    pub stats_snapshot: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackPoint {
    #[serde(rename = "ref")]
    pub reference: String,
    pub version: String,
    pub how: String,
}

/// 决策记录：append-only、永久保留、可经 `decision_id` 回溯（docs/03 E.4）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionRecord {
    pub decision_id: String,
    pub created_at: DateTime<Utc>,
    pub proposal_id: String,
    pub target: DecisionTarget,
    pub tier: EffectTier,
    pub effect_mode: EffectMode,
    pub gates: Gates,
    pub evidence: DecisionEvidence,
    pub rollback_point: RollbackPoint,
    pub approver: String,
    pub outcome: DecisionOutcome,
}

impl DecisionRecord {
    pub fn validate(&self) -> Vec<Violation> {
        let mut out = Vec::new();
        if !object_id_ok(&self.decision_id) {
            out.push(Violation::new("decision_id", "必须是非空稳定标识"));
        }
        if self.proposal_id.trim().is_empty() {
            out.push(Violation::new("proposal_id", "不能为空"));
        }
        if self.target.object_type.trim().is_empty() || self.target.id.trim().is_empty() {
            out.push(Violation::new("target", "必须写明对象类型与 id"));
        }
        if self.approver.trim().is_empty() {
            out.push(Violation::new(
                "approver",
                "必须记录批准者（人类 / auto / human_confirm）",
            ));
        }
        if self.rollback_point.reference.trim().is_empty()
            || self.rollback_point.version.trim().is_empty()
            || self.rollback_point.how.trim().is_empty()
        {
            out.push(Violation::new(
                "rollback_point",
                "每次变更必须有回滚点 ref / version / how（宪法 A2）",
            ));
        }
        if self.evidence.traces.is_empty() && self.evidence.stats_snapshot.is_none() {
            out.push(Violation::new(
                "evidence",
                "必须带 trace id 或统计快照（E.4）",
            ));
        }
        // 生效方式必须与档位一致（docs/02 §3、docs/03 E.4）
        match (self.tier, self.effect_mode) {
            (EffectTier::A, EffectMode::HumanApproved) => {}
            (EffectTier::A, _) => out.push(Violation::new(
                "effect_mode",
                "A 层仅人类批准生效（docs/02 §2）",
            )),
            (EffectTier::M, EffectMode::HumanConfirmed | EffectMode::Auto) => {}
            (EffectTier::M, _) => out.push(Violation::new(
                "effect_mode",
                "M 层为逐提案人类确认，或已获批的 24 小时可撤销自动生效（docs/02 §3）",
            )),
            (EffectTier::U, _) => {}
        }
        if self.gates.constitutional.is_none() {
            out.push(Violation::new(
                "gates.constitutional",
                "违宪检查是第一道门，必须留结果（C.2）",
            ));
        }
        if self.outcome == DecisionOutcome::Applied {
            if !self.gates.all_recorded() {
                out.push(Violation::new(
                    "gates",
                    "applied 必须记录全部五道门结果（E.4）",
                ));
            } else if !self.gates.all_passed() {
                out.push(Violation::new(
                    "gates",
                    "有门未通过不得记为 applied（宪法 A10）",
                ));
            }
            if self.target.version_before.is_none() || self.target.version_after.is_none() {
                out.push(Violation::new(
                    "target",
                    "applied 必须记录变更前后版本（E.4）",
                ));
            }
        }
        out
    }
}

// ---------- E.5 容量三件套 ----------

/// 容量三件套：N_min + τ + 贡献分（docs/03 E.5、docs/04 §13）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapacityTrio {
    /// N_min 的任务口径（初值沿用 holdout 下限 ≥30）。
    pub n_min_tasks: u32,
    /// N_min 的步骤口径（≥300，与任务口径取或）。
    pub n_min_steps: u32,
    /// τ 退役阈值：待评估 v2 标定，未标定必须留空（不写未核实数字）。
    #[serde(default)]
    pub tau: Option<f64>,
    /// 贡献分公式：待评估 v2 定。
    #[serde(default)]
    pub contribution_formula: Option<String>,
}

impl CapacityTrio {
    /// 契约初值：N_min 沿用 holdout 样本下限；τ 与公式未标定，留空。
    pub fn contract_default() -> Self {
        Self {
            n_min_tasks: 30,
            n_min_steps: 300,
            tau: None,
            contribution_formula: None,
        }
    }

    pub fn validate(&self) -> Vec<Violation> {
        let mut out = Vec::new();
        if self.n_min_tasks == 0 || self.n_min_steps == 0 {
            out.push(Violation::new("n_min", "任务与步骤口径都必须 > 0（E.5）"));
        }
        if let Some(tau) = self.tau {
            if !tau.is_finite() {
                out.push(Violation::new("tau", "必须是有限数值"));
            }
        }
        if let Some(formula) = &self.contribution_formula {
            if formula.trim().is_empty() {
                out.push(Violation::new(
                    "contribution_formula",
                    "给出公式时不能为空字符串",
                ));
            }
        }
        out
    }

    /// 样本是否达到 N_min（任务数或步骤数满足其一）。
    pub fn has_min_evidence(&self, tasks: u64, steps: u64) -> bool {
        tasks >= u64::from(self.n_min_tasks) || steps >= u64::from(self.n_min_steps)
    }

    /// 退役判定：贡献分 < τ 且样本 ≥ N_min；τ 未标定时一律不退役。
    pub fn should_retire(&self, contribution: Option<f64>, tasks: u64, steps: u64) -> bool {
        match (self.tau, contribution) {
            (Some(tau), Some(score)) => score < tau && self.has_min_evidence(tasks, steps),
            _ => false,
        }
    }

    /// `active + shadow` 是否仍在安全上限内。
    pub fn within_safety_cap(&self, active_plus_shadow: usize) -> bool {
        active_plus_shadow <= CAPACITY_SAFETY_CAP
    }
}
