//! 能力契约（docs/03 A.1 / A.2）。

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::common::{scan_text, Cost, EnvFingerprint, Risk, RiskLevel, Violation};
use crate::proposal::Operator;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CapabilityKind {
    Playbook,
    Skill,
    Tool,
    Adapter,
    Policy,
    Macro,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetClass {
    /// 确定性 API：执行锚定在脚本 / 工具调用，无模型判断。
    DeterministicApi,
    /// 声明式 playbook：步骤固定，模型判断只允许出现在标了 `model_in_loop` 的兜底步骤。
    DeclarativePlaybook,
    /// 文本说明书：只作发现 / 指路 / 人类兜底，不得作为 active 执行体。
    TextGuide,
}

impl AssetClass {
    /// 资产优先级（docs/03 A.2）：确定性 API > 声明式 playbook > 文本说明书。
    pub fn rank(self) -> u8 {
        match self {
            AssetClass::DeterministicApi => 0,
            AssetClass::DeclarativePlaybook => 1,
            AssetClass::TextGuide => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CapabilityStatus {
    Draft,
    Shadow,
    Active,
    Pending,
    Suspect,
    Deprecated,
    Quarantined,
}

impl CapabilityStatus {
    /// 计入库容量（active + shadow；40 为安全上限，主控为容量三件套，见 docs/03 A.2 / E.5）。
    pub fn counts_capacity(self) -> bool {
        matches!(self, CapabilityStatus::Active | CapabilityStatus::Shadow)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Param {
    pub name: String,
    #[serde(rename = "type")]
    pub param_type: String,
    #[serde(default)]
    pub default: Option<serde_json::Value>,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub constraints: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    #[serde(rename = "do")]
    pub action: String,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub retry: Option<u32>,
    #[serde(default)]
    pub verify: Option<String>,
    /// 该步骤是否依赖模型判断；playbook 中只允许出现在兜底路径（docs/03 A.1 / A.2）。
    #[serde(default)]
    pub model_in_loop: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verification {
    pub method: String,
    #[serde(default)]
    pub evidence: Option<String>,
    pub confidence: crate::common::Confidence,
}

impl Verification {
    pub fn is_judgeable(&self) -> bool {
        let m = self.method.to_ascii_lowercase();
        !m.is_empty() && m != "none" && m != "unverifiable"
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fallback {
    pub on: String,
    #[serde(rename = "do")]
    pub action: String,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CapStats {
    #[serde(default)]
    pub runs: u64,
    #[serde(default)]
    pub success: u64,
    #[serde(default)]
    pub avg_ms: u64,
    /// pass^k 观测值（k 由基准集规格给定，默认 3；docs/04 §13）。
    #[serde(default)]
    pub pass_k: Option<f64>,
    /// 贡献分（派生；公式待评估 v2 标定，docs/03 E.5）。
    #[serde(default)]
    pub contribution: Option<f64>,
    #[serde(default)]
    pub last_verified: Option<NaiveDate>,
    #[serde(default)]
    pub failure_modes: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lineage {
    #[serde(default)]
    pub parents: Vec<String>,
    #[serde(default)]
    pub derived_by: Option<Operator>,
    #[serde(default)]
    pub source_traces: Vec<String>,
    #[serde(default)]
    pub created_at: Option<NaiveDate>,
}

impl Lineage {
    pub fn is_root(&self) -> bool {
        self.parents.is_empty() && self.derived_by.is_none() && self.source_traces.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    Locator,
    Step,
    Note,
    FailureMode,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub kind: EntryKind,
    pub text: String,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub last_verified: Option<NaiveDate>,
    #[serde(default = "default_weight")]
    pub weight: f32,
    #[serde(default)]
    pub pinned: bool,
}

fn default_weight() -> f32 {
    1.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Capability {
    pub id: String,
    pub version: String,
    pub kind: CapabilityKind,
    /// 资产形态（docs/03 A.1，v2 必填）；缺省仅用于兼容 v1 存量数据，validate 会判违例。
    #[serde(default)]
    pub asset_class: Option<AssetClass>,
    pub name: String,
    pub description: String,
    pub intent: Vec<String>,
    #[serde(default)]
    pub triggers: Vec<String>,
    #[serde(default)]
    pub params: Vec<Param>,
    #[serde(default)]
    pub preconditions: Vec<String>,
    pub steps: Vec<Step>,
    #[serde(default)]
    pub effects: Vec<String>,
    #[serde(default)]
    pub postconditions: Vec<String>,
    pub verification: Verification,
    pub fallback: Fallback,
    #[serde(default)]
    pub cost: Cost,
    pub risk: Risk,
    pub status: CapabilityStatus,
    #[serde(default)]
    pub stats: CapStats,
    #[serde(default)]
    pub lineage: Lineage,
    #[serde(default)]
    pub env_fingerprint: EnvFingerprint,
    #[serde(default)]
    pub entries: Vec<Entry>,
    /// 前提 Fact id 列表（docs/03 A.1，v2.1，默认空）：Fact 转 stale 时，
    /// 依赖它的 active 能力必须转 suspect（`CapabilityStore::mark_suspect_by_fact`）。
    /// 旧版 JSON 无此字段，靠 serde default 向后兼容。
    #[serde(default)]
    pub depends_on_facts: Vec<String>,
}

impl Capability {
    /// 内容哈希（不含 version / status / stats）：这些字段随生命周期变化，不属于"定义"。
    pub fn content_hash(&self) -> String {
        let mut probe = self.clone();
        probe.version = String::new();
        probe.status = CapabilityStatus::Draft;
        probe.stats = CapStats::default();
        let bytes = serde_json::to_vec(&probe).expect("capability 序列化不应失败");
        let digest = Sha256::digest(bytes);
        format!("{digest:x}")
    }

    /// 用内容哈希填充 version（内容变更自动换版本，A.2）。
    pub fn with_content_version(mut self) -> Self {
        self.version = self.content_hash();
        self
    }

    pub fn validate(&self) -> Vec<Violation> {
        let mut out = Vec::new();
        if !crate::common::kebab_ok(&self.id) {
            out.push(Violation::new("id", "必须为 kebab-case 且非空"));
        }
        if self.version.trim().is_empty() {
            out.push(Violation::new("version", "不能为空"));
        }
        if self.name.trim().is_empty() {
            out.push(Violation::new("name", "不能为空"));
        }
        let desc = self.description.trim();
        if desc.is_empty() || desc.contains('\n') {
            out.push(Violation::new(
                "description",
                "必须是一行非空说明（进技能清单）",
            ));
        }
        if self.intent.is_empty() {
            out.push(Violation::new("intent", "至少一条意图短语"));
        }
        if self.steps.is_empty() {
            out.push(Violation::new("steps", "至少一个步骤"));
        }
        match self.asset_class {
            None => out.push(Violation::new(
                "asset_class",
                "v2 必填：deterministic_api / declarative_playbook / text_guide（docs/03 A.1）",
            )),
            Some(AssetClass::TextGuide) if self.status == CapabilityStatus::Active => {
                out.push(Violation::new(
                    "asset_class",
                    "text_guide 不得作为 active 执行体（docs/03 A.2）",
                ));
            }
            Some(AssetClass::DeterministicApi) => {
                if let Some(i) = self.steps.iter().position(|s| s.model_in_loop) {
                    out.push(Violation::new(
                        format!("steps[{i}].model_in_loop"),
                        "deterministic_api 不得含依赖模型判断的步骤（docs/03 A.2）",
                    ));
                }
            }
            _ => {}
        }
        if let Some(p) = self.stats.pass_k {
            if !(0.0..=1.0).contains(&p) {
                out.push(Violation::new("stats.pass_k", "必须是 [0,1] 内的比率"));
            }
        }
        if let Some(c) = self.stats.contribution {
            if !c.is_finite() {
                out.push(Violation::new("stats.contribution", "必须是有限数值"));
            }
        }
        if self.risk.level == RiskLevel::R3 && self.status == CapabilityStatus::Active {
            out.push(Violation::new("risk", "R3 不得处于 active（宪法 A6）"));
        }
        if self.status == CapabilityStatus::Active {
            if self.postconditions.is_empty() {
                out.push(Violation::new(
                    "postconditions",
                    "active 必须有后置校验（宪法 A10）",
                ));
            }
            if !self.verification.is_judgeable() {
                out.push(Violation::new(
                    "verification",
                    "active 必须有可判定的校验方式（宪法 A10）",
                ));
            }
        }
        if !self.lineage.is_root() {
            if self.lineage.derived_by.is_none() {
                out.push(Violation::new(
                    "lineage.derived_by",
                    "非根能力必须声明派生算子",
                ));
            }
            if self.lineage.source_traces.is_empty() {
                out.push(Violation::new(
                    "lineage.source_traces",
                    "非根能力必须引用来源 trace",
                ));
            }
        }
        scan_text(&self.name, "name", &mut out);
        scan_text(&self.description, "description", &mut out);
        for (i, text) in self.intent.iter().enumerate() {
            scan_text(text, &format!("intent[{i}]"), &mut out);
        }
        for (i, text) in self.triggers.iter().enumerate() {
            scan_text(text, &format!("triggers[{i}]"), &mut out);
        }
        for (i, text) in self.preconditions.iter().enumerate() {
            scan_text(text, &format!("preconditions[{i}]"), &mut out);
        }
        for (i, att) in self.effects.iter().enumerate() {
            scan_text(att, &format!("effects[{i}]"), &mut out);
        }
        for (i, step) in self.steps.iter().enumerate() {
            scan_text(&step.action, &format!("steps[{i}].do"), &mut out);
            if let Some(t) = &step.target {
                scan_text(t, &format!("steps[{i}].target"), &mut out);
            }
        }
        for (i, entry) in self.entries.iter().enumerate() {
            scan_text(&entry.text, &format!("entries[{i}].text"), &mut out);
        }
        for (i, fact_id) in self.depends_on_facts.iter().enumerate() {
            let field = format!("depends_on_facts[{i}]");
            scan_text(fact_id, &field, &mut out);
            if !crate::common::object_id_ok(fact_id) {
                out.push(Violation::new(field, "必须是合法 Fact id（docs/03 A.1）"));
            }
        }
        out
    }
}
