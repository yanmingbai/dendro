//! H.7 确定性上下文编译器（docs/03 v2.11）：按预算确定性组装 + 缓存友好物理拼接 + 防丢闭环。
//!
//! 替代「聊天历史拼接 + LLM 摘要压缩」：编译全程零 LLM、零外部 tokenizer，
//! 相同输入逐字节可复算；每个被丢弃条目都有显式 `DropReason`，不存在静默丢失。
//! 估算口径**宁高勿低**：ASCII `ceil(n/4)`、非 ASCII 每字 2 tokens、每区块固定结构开销 12。

use std::collections::{BTreeMap, BTreeSet};

use crate::finder::CandidateTool;

/// 每区块固定结构开销（标题行、分隔、Markdown 装饰的保守上界）。
pub const BLOCK_OVERHEAD_TOKENS: usize = 12;

/// 保守 token 估算（零依赖）：ASCII 每 4 字符折 1（向上取整），非 ASCII/CJK 每字 2。
pub fn estimate_tokens(text: &str) -> usize {
    let mut ascii = 0usize;
    let mut other = 0usize;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii += 1;
        } else {
            other += 1;
        }
    }
    ascii.div_ceil(4) + other * 2
}

fn block_cost(text: &str) -> usize {
    estimate_tokens(text) + BLOCK_OVERHEAD_TOKENS
}

/// 编译预算（各维度硬上限；`max_input_tokens` 是最终不变量的锚）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextBudget {
    pub max_input_tokens: usize,
    pub max_facts: usize,
    pub max_tools: usize,
    pub max_recent_turns: usize,
}

/// 单轮会话摘要（严禁塞入原始长日志或已拦截的幻觉输出——准入侧由调用方保证，
/// 编译侧只按摘要文本计费）。H.10：随 `SessionState` 持久化，补 serde。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionTurnSummary {
    pub turn_id: String,
    pub intent_short: String,
    pub outcome: String,
    #[serde(default)]
    pub digest_sha256: Option<String>,
}

/// 事实输入投影（不绑死 store 内部结构，调用方从 FactStore 映射而来）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextFactInput {
    pub fact_id: String,
    pub text: String,
    pub verified: bool,
    /// 状态注记；含 `stale` / `suspect`（大小写不敏感）视为不可信，P1 拒入。
    pub status_note: Option<String>,
    /// Hard Pin：优先评估且不占 `max_facts` 名额（仍受 token 预算约束）。
    pub pinned: bool,
    pub depends_on_facts: Vec<String>,
    pub relevance_score: i32,
    pub updated_at_ms: u64,
}

/// H.14 生效规程单条输入（docs/03 v2.24）：由 `apply::policy_projection`
/// 从提案账本确定性投影而来，本结构只是瞬时值，不是新的权威对象。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyRuleInput {
    pub proposal_id: String,
    pub tool: String,
    pub error_code: String,
    pub detail: String,
}

/// 编译请求（各输入清单的顺序不影响输出——全部内部重排）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextCompileRequest {
    pub system_contract: String,
    pub output_schema_hint: String,
    pub core_tool_signatures: Vec<String>,
    pub user_input: String,
    pub facts: Vec<ContextFactInput>,
    pub candidates: Vec<CandidateTool>,
    /// H.14 已批且 `status=active` 的规程规则（装载顺序内部按 proposal_id 升序重排）。
    pub policy_rules: Vec<PolicyRuleInput>,
    /// 约定按时间正序（旧 → 新）提供；装载从最新端开始。
    pub recent_turns: Vec<SessionTurnSummary>,
    pub budget: ContextBudget,
}

/// 丢弃原因（防丢闭环的显式枚举）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DropReason {
    Unverified,
    StaleOrSuspect,
    MissingDependency,
    BudgetExceeded,
    LimitExceeded,
    ZeroRelevance,
}

impl DropReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            DropReason::Unverified => "unverified",
            DropReason::StaleOrSuspect => "stale_or_suspect",
            DropReason::MissingDependency => "missing_dependency",
            DropReason::BudgetExceeded => "budget_exceeded",
            DropReason::LimitExceeded => "limit_exceeded",
            DropReason::ZeroRelevance => "zero_relevance",
        }
    }
}

/// 一条被丢弃的条目（layer = facts / tools / turns）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DroppedEntry {
    pub layer: String,
    pub id: String,
    pub reason: DropReason,
}

/// 丢弃汇总：逐条明细 + 按层计数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DroppedReport {
    pub entries: Vec<DroppedEntry>,
    pub counts_by_layer: BTreeMap<String, usize>,
}

impl DroppedReport {
    fn push(&mut self, dropped: &mut BTreeSet<String>, layer: &str, id: &str, reason: DropReason) {
        let key = format!("{layer}:{id}");
        if !dropped.insert(key.clone()) {
            return; // 同一条目只记一次（依赖闭包可能多次触达）
        }
        *self.counts_by_layer.entry(layer.to_string()).or_insert(0) += 1;
        self.entries.push(DroppedEntry {
            layer: layer.to_string(),
            id: id.to_string(),
            reason,
        });
    }
}

/// 编译产物：物理文本 + 白名单 + 防丢审计。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledContext {
    pub prompt_text: String,
    pub estimated_tokens: usize,
    /// 供下游 `ReasoningStep` 做 premise_ids 白名单核验。
    pub included_fact_ids: Vec<String>,
    /// 供 `dispatch_from_proposal` 核验（发现 ≠ 执行的编译侧镜像）。
    pub included_tool_ids: Vec<String>,
    /// H.14：实际注入上下文的规程规则 proposal_id（gate.checked 留痕据此写）。
    pub included_policy_ids: Vec<String>,
    pub included_turn_ids: Vec<String>,
    pub dropped_report: DroppedReport,
}

/// 编译失败：仅 P0 装不下一种硬错误，严禁静默截断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompileError {
    P0ExceedsBudget { required: usize, limit: usize },
}

/// 本轮视野白名单（H.7 → H.3 幻觉闸门 / H.6.1 执行闸门的接线载体；H.10 增补 artifacts 维度）：
/// 只有编译时真实入选的事实与工具、以及会话内注册的产物属于「本轮视野」，越界引用一律 fail-closed。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ContextAllowlist {
    facts: BTreeSet<String>,
    tools: BTreeSet<String>,
    /// H.10：会话内注册的冷产物 id（由 `SessionState::allowed_artifact_ids` 经 `with_artifacts` 注入）。
    pub artifacts: BTreeSet<String>,
}

impl ContextAllowlist {
    pub fn contains_fact(&self, fact_id: &str) -> bool {
        self.facts.contains(fact_id)
    }

    pub fn contains_tool(&self, tool_id: &str) -> bool {
        self.tools.contains(tool_id)
    }

    pub fn contains_artifact(&self, artifact_id: &str) -> bool {
        self.artifacts.contains(artifact_id)
    }

    pub fn facts(&self) -> &BTreeSet<String> {
        &self.facts
    }

    pub fn tools(&self) -> &BTreeSet<String> {
        &self.tools
    }

    /// 链式注入产物白名单（H.10 冷产物指针防线）。
    pub fn with_artifacts(mut self, ids: impl IntoIterator<Item = String>) -> Self {
        self.artifacts.extend(ids);
        self
    }
}

impl CompiledContext {
    /// 由入选白名单生成闸门用的本轮视野（含 `included_*` 的全量拷贝，有序去重；
    /// `artifacts` 默认空，由会话层经 `with_artifacts` 注入——H.10）。
    pub fn allowlist(&self) -> ContextAllowlist {
        ContextAllowlist {
            facts: self.included_fact_ids.iter().cloned().collect(),
            tools: self.included_tool_ids.iter().cloned().collect(),
            artifacts: BTreeSet::new(),
        }
    }
}

impl std::fmt::Display for CompileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CompileError::P0ExceedsBudget { required, limit } => {
                write!(f, "P0（契约头+签名+用户输入）需 {required} tokens，超出预算 {limit}，拒绝静默截断")
            }
        }
    }
}

impl std::error::Error for CompileError {}

fn is_stale_or_suspect(fact: &ContextFactInput) -> bool {
    fact.status_note
        .as_deref()
        .map(|n| n.to_lowercase())
        .is_some_and(|n| n.contains("stale") || n.contains("suspect"))
}

fn fact_block(fact: &ContextFactInput) -> String {
    let mut line = format!("[{}] {}", fact.fact_id, fact.text);
    if let Some(note) = &fact.status_note {
        line.push_str(&format!("（状态: {note}）"));
    }
    if !fact.depends_on_facts.is_empty() {
        let mut deps = fact.depends_on_facts.clone();
        deps.sort();
        line.push_str(&format!("（依赖: {}）", deps.join(",")));
    }
    if fact.pinned {
        line.push_str("（pinned）");
    }
    line
}

fn tool_block(c: &CandidateTool) -> String {
    format!(
        "- {}: {}（executable={}）",
        c.tool_id, c.summary, c.executable
    )
}

fn turn_block(t: &SessionTurnSummary) -> String {
    let mut line = format!(
        "[{}] 意图: {} → 结果: {}",
        t.turn_id, t.intent_short, t.outcome
    );
    if let Some(digest) = &t.digest_sha256 {
        line.push_str(&format!(" | digest: {digest}"));
    }
    line
}

pub const POLICY_BLOCK_HEADER: &str = "## 生效规程（H.14，已批 M 层政策）";

pub fn policy_block(r: &PolicyRuleInput) -> String {
    format!(
        "- [{}] tool={} × {}：{}",
        r.proposal_id, r.tool, r.error_code, r.detail
    )
}

/// 确定性上下文编译器：P0 硬失败 → P1 事实（依赖闭包整组进退）→ P2 工具 → P3 轮次摘要，
/// 裁剪优先级与物理拼接顺序解耦（Static → Semi-Static → Dynamic Tail）。
pub struct ContextCompiler;

impl ContextCompiler {
    /// 编译一次。不变量（docs/03 H.7）：
    /// ① 相同输入两次输出逐字节一致；② `Ok` 时 `estimated_tokens <= budget.max_input_tokens`。
    pub fn compile(
        req: &ContextCompileRequest,
    ) -> std::result::Result<CompiledContext, CompileError> {
        let mut sig_sorted = req.core_tool_signatures.clone();
        sig_sorted.sort();

        // ---- P0：必留，绝不裁剪 ----------------------------------------
        let p0_required = block_cost(&req.system_contract)
            + block_cost(&req.output_schema_hint)
            + block_cost(&sig_sorted.join("\n"))
            + block_cost(&req.user_input);
        let limit = req.budget.max_input_tokens;
        if p0_required > limit {
            return Err(CompileError::P0ExceedsBudget {
                required: p0_required,
                limit,
            });
        }
        let mut used = p0_required;

        // ---- P1：事实（pinned 组优先，依赖闭包整组进退）------------------
        let by_id: BTreeMap<&str, &ContextFactInput> =
            req.facts.iter().map(|f| (f.fact_id.as_str(), f)).collect();
        let mut dropped = DroppedReport {
            entries: Vec::new(),
            counts_by_layer: BTreeMap::new(),
        };
        let mut drop_keys: BTreeSet<String> = BTreeSet::new();

        // 资格预筛：未核验 / stale / suspect → 显式记弃（pinned 不豁免资格线）
        let mut eligible: Vec<&ContextFactInput> = Vec::new();
        for fact in req.facts.iter() {
            if !fact.verified {
                dropped.push(
                    &mut drop_keys,
                    "facts",
                    &fact.fact_id,
                    DropReason::Unverified,
                );
            } else if is_stale_or_suspect(fact) {
                dropped.push(
                    &mut drop_keys,
                    "facts",
                    &fact.fact_id,
                    DropReason::StaleOrSuspect,
                );
            } else {
                eligible.push(fact);
            }
        }
        let eligible_ids: BTreeSet<&str> = eligible.iter().map(|f| f.fact_id.as_str()).collect();

        // 装载序：pinned（relevance/updated/id 同规则）先，普通后
        let order = |a: &ContextFactInput, b: &ContextFactInput| {
            b.relevance_score
                .cmp(&a.relevance_score)
                .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
                .then_with(|| a.fact_id.cmp(&b.fact_id))
        };
        let mut pinned: Vec<&ContextFactInput> =
            eligible.iter().copied().filter(|f| f.pinned).collect();
        let mut normal: Vec<&ContextFactInput> =
            eligible.iter().copied().filter(|f| !f.pinned).collect();
        pinned.sort_by(|a, b| order(a, b));
        normal.sort_by(|a, b| order(a, b));

        let mut included_facts: BTreeSet<String> = BTreeSet::new();
        let mut fact_quota_left = req.budget.max_facts;

        // 依赖闭包：BFS + visited（循环依赖自然折叠为一组，不死循环）
        let closure_of = |start: &ContextFactInput| -> Vec<String> {
            let mut seen: BTreeSet<&str> = BTreeSet::new();
            let mut queue: Vec<&str> = vec![start.fact_id.as_str()];
            let mut members: Vec<String> = Vec::new();
            while let Some(id) = queue.pop() {
                if !seen.insert(id) {
                    continue;
                }
                members.push(id.to_string());
                if let Some(f) = by_id.get(id) {
                    for dep in &f.depends_on_facts {
                        if !seen.contains(dep.as_str()) {
                            queue.push(dep.as_str());
                        }
                    }
                }
            }
            members.sort();
            members
        };

        for (pinned_pass, list) in [(true, &pinned), (false, &normal)] {
            for fact in list.iter() {
                if included_facts.contains(&fact.fact_id)
                    || drop_keys.contains(&format!("facts:{}", fact.fact_id))
                {
                    continue;
                }
                let members = closure_of(fact);
                // 闭包成员必须全部存在且通过资格线，否则整组拒入
                let broken: Vec<&str> = members
                    .iter()
                    .map(|s| s.as_str())
                    .filter(|id| !eligible_ids.contains(id))
                    .collect();
                if !broken.is_empty() {
                    for id in &members {
                        if !broken.contains(&id.as_str()) {
                            dropped.push(
                                &mut drop_keys,
                                "facts",
                                id,
                                DropReason::MissingDependency,
                            );
                        }
                    }
                    continue;
                }
                let cost: usize = members
                    .iter()
                    .filter(|id| !included_facts.contains(*id))
                    .filter_map(|id| by_id.get(id.as_str()))
                    .map(|f| block_cost(&fact_block(f)))
                    .sum();
                let slots = members
                    .iter()
                    .filter(|id| !included_facts.contains(*id))
                    .count();
                if !pinned_pass && slots > fact_quota_left {
                    for id in &members {
                        dropped.push(&mut drop_keys, "facts", id, DropReason::LimitExceeded);
                    }
                    continue;
                }
                if used + cost > limit {
                    for id in &members {
                        dropped.push(&mut drop_keys, "facts", id, DropReason::BudgetExceeded);
                    }
                    continue;
                }
                used += cost;
                if !pinned_pass {
                    fact_quota_left = fact_quota_left.saturating_sub(slots);
                }
                for id in members {
                    included_facts.insert(id);
                }
            }
        }

        // ---- P2：候选工具（可执行优先 → 分数降序 → id 升序）--------------
        let mut cands: Vec<&CandidateTool> = Vec::new();
        for c in req.candidates.iter() {
            if c.score == 0 {
                dropped.push(
                    &mut drop_keys,
                    "tools",
                    &c.tool_id,
                    DropReason::ZeroRelevance,
                );
            } else {
                cands.push(c);
            }
        }
        cands.sort_by(|a, b| {
            b.executable
                .cmp(&a.executable)
                .then_with(|| b.score.cmp(&a.score))
                .then_with(|| a.tool_id.cmp(&b.tool_id))
        });
        let mut included_tools: Vec<String> = Vec::new();
        for c in cands {
            if included_tools.len() >= req.budget.max_tools {
                dropped.push(
                    &mut drop_keys,
                    "tools",
                    &c.tool_id,
                    DropReason::LimitExceeded,
                );
                continue;
            }
            let cost = block_cost(&tool_block(c));
            if used + cost > limit {
                dropped.push(
                    &mut drop_keys,
                    "tools",
                    &c.tool_id,
                    DropReason::BudgetExceeded,
                );
                continue;
            }
            used += cost;
            included_tools.push(c.tool_id.clone());
        }

        // ---- P2.5：H.14 已批规程（Semi-Static，proposal_id 升序整条进退）----
        let mut policies: Vec<&PolicyRuleInput> = req.policy_rules.iter().collect();
        policies.sort_by(|a, b| a.proposal_id.cmp(&b.proposal_id));
        let mut included_policies: Vec<String> = Vec::new();
        for r in policies {
            if included_policies.contains(&r.proposal_id) {
                continue; // 同 proposal_id 只注入一次
            }
            let cost = block_cost(&policy_block(r));
            if used + cost > limit {
                dropped.push(
                    &mut drop_keys,
                    "policies",
                    &r.proposal_id,
                    DropReason::BudgetExceeded,
                );
                continue;
            }
            used += cost;
            included_policies.push(r.proposal_id.clone());
        }

        // ---- P3：轮次摘要（最新 → 最旧装载，展示按时间正序）--------------
        let mut included_turns: BTreeSet<usize> = BTreeSet::new();
        let mut loaded = 0usize;
        for idx in (0..req.recent_turns.len()).rev() {
            let turn = &req.recent_turns[idx];
            if loaded >= req.budget.max_recent_turns {
                dropped.push(
                    &mut drop_keys,
                    "turns",
                    &turn.turn_id,
                    DropReason::LimitExceeded,
                );
                continue;
            }
            let cost = block_cost(&turn_block(turn));
            if used + cost > limit {
                dropped.push(
                    &mut drop_keys,
                    "turns",
                    &turn.turn_id,
                    DropReason::BudgetExceeded,
                );
                continue;
            }
            used += cost;
            loaded += 1;
            included_turns.insert(idx);
        }
        let turn_ids: Vec<String> = included_turns
            .iter()
            .map(|i| req.recent_turns[*i].turn_id.clone())
            .collect();

        // ---- 物理拼接（与裁剪优先级解耦，最大化前缀缓存命中）-------------
        let mut out = String::new();
        out.push_str(&format!("## 系统契约\n{}\n\n", req.system_contract));
        out.push_str(&format!("## 输出结构约束\n{}\n\n", req.output_schema_hint));
        out.push_str("## 核心工具签名\n");
        for sig in &sig_sorted {
            out.push_str(&format!("- {sig}\n"));
        }
        out.push('\n');
        out.push_str("## 已核验事实（id 升序）\n");
        for id in &included_facts {
            if let Some(f) = by_id.get(id.as_str()) {
                out.push_str(&format!("{}\n", fact_block(f)));
            }
        }
        out.push('\n');
        out.push_str("## 候选工具\n");
        for id in &included_tools {
            if let Some(c) = req.candidates.iter().find(|c| &c.tool_id == id) {
                out.push_str(&format!("{}\n", tool_block(c)));
            }
        }
        out.push('\n');
        if !included_policies.is_empty() {
            out.push_str(POLICY_BLOCK_HEADER);
            out.push('\n');
            for id in &included_policies {
                if let Some(r) = req.policy_rules.iter().find(|r| &r.proposal_id == id) {
                    out.push_str(&format!("{}\n", policy_block(r)));
                }
            }
            out.push('\n');
        }
        out.push_str("## 近期轮次摘要（时间正序）\n");
        for i in &included_turns {
            out.push_str(&format!("{}\n", turn_block(&req.recent_turns[*i])));
        }
        out.push('\n');
        out.push_str(&format!("## 本轮用户输入\n{}\n", req.user_input));

        let mut included_fact_ids: Vec<String> = included_facts.into_iter().collect();
        included_fact_ids.sort();

        Ok(CompiledContext {
            prompt_text: out,
            estimated_tokens: used,
            included_fact_ids,
            included_tool_ids: included_tools,
            included_policy_ids: included_policies,
            included_turn_ids: turn_ids,
            dropped_report: dropped,
        })
    }
}
