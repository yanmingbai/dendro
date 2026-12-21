//! H.6.1 静态清单 → ToolFinder 的安全桥接（docs/03 v2.9）：只读元数据投影 + 统一打分核心。
//!
//! 解耦铁律：**可被发现 ≠ 允许执行**。registry 条目只投影为候选提示
//! （`executable=false`，无 handler、无 direct_matcher），严禁拼接为
//! `sh -c` 或无白名单子进程调用；晋升可执行的唯一路径是代码注册编译期 handler。

use std::collections::HashSet;

use dendro_proto::ToolEntry;

use crate::dispatch::ToolSpec;
use crate::finder::tokenize;

/// 统一打分视图：dispatch 表项与 registry 静态条目共用同一套元数据打分口径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolMetadataView {
    pub tool_id: String,
    pub summary: String,
    pub tags: Vec<String>,
    pub input_hint: String,
    pub deterministic: bool,
    pub has_direct_matcher: bool,
    /// 仅 ToolDispatch 编译期注册的 handler 为 true；registry 投影恒 false。
    pub executable: bool,
}

/// G 节静态条目 → 只读投影：evidence_cmd/path 只作展示元数据，绝不用于执行。
pub fn project_registry_entry(entry: &ToolEntry) -> ToolMetadataView {
    let mut tags: Vec<String> = entry
        .id
        .to_lowercase()
        .split(['.', '-', '_'])
        .filter(|w| w.chars().count() >= 2)
        .map(str::to_string)
        .collect();
    let provider = entry.provider.to_lowercase();
    if !tags.contains(&provider) {
        tags.push(provider);
    }
    ToolMetadataView {
        tool_id: entry.id.clone(),
        summary: entry.purpose.clone().unwrap_or_else(|| {
            format!(
                "{} 提供的静态工具（仅登记，未注册 handler）",
                entry.provider
            )
        }),
        tags,
        input_hint: entry
            .evidence_cmd
            .clone()
            .unwrap_or_else(|| entry.path.clone()),
        deterministic: false,
        has_direct_matcher: false,
        executable: false,
    }
}

/// H.6 `ToolSpec` → 同一视图（编译期注册机制不动，仅换投影口径）。
pub fn view_from_spec(spec: &ToolSpec) -> ToolMetadataView {
    ToolMetadataView {
        tool_id: spec.tool_id.clone(),
        summary: spec.summary.clone(),
        tags: spec.tags.clone(),
        input_hint: spec.input_hint.clone(),
        deterministic: spec.deterministic,
        has_direct_matcher: spec.direct_matcher.is_some(),
        executable: true,
    }
}

/// 统一打分核心（H.6 口径，零 tool_id 特判）：返回 (score, reasons)。
///
/// v2.10 修正：**零相关 = 零分**。`deterministic`(+5) 与 `direct_matcher`(+3) 只是
/// 已命中（id / tag / summary / hint 任一）之后的 tie-breaker 加权，不作为白拿基础分；
/// id/tag/summary/hint 全未命中的候选必得 0 分被过滤，不得凭属性挤掉弱命中的静态条目。
pub fn score_view(
    view: &ToolMetadataView,
    q_tokens: &HashSet<String>,
    q_lower: &str,
) -> (i32, Vec<String>) {
    let mut score = 0i32;
    let mut reasons: Vec<String> = Vec::new();
    let id_lower = view.tool_id.to_lowercase();

    if q_lower.contains(&id_lower) {
        score += 100;
        reasons.push(format!("query 全含 tool_id `{}`", view.tool_id));
    }
    let id_hits: Vec<&str> = id_lower
        .split(['.', '-', '_'])
        .filter(|w| w.chars().count() >= 3 && q_tokens.contains(*w))
        .collect();
    if !id_hits.is_empty() {
        score += 40;
        reasons.push(format!("id 词元命中: {}", id_hits.join(",")));
    }
    let tag_exact: Vec<String> = view
        .tags
        .iter()
        .map(|t| t.to_lowercase())
        .filter(|t| q_tokens.contains(t))
        .collect();
    if !tag_exact.is_empty() {
        score += 15 * tag_exact.len() as i32;
        reasons.push(format!("tag 精确命中: {}", tag_exact.join(",")));
    }
    let tag_sub: Vec<&str> = view
        .tags
        .iter()
        .map(String::as_str)
        .filter(|t| {
            !t.is_empty()
                && !tag_exact.iter().any(|e| e == &t.to_lowercase())
                && t.chars().count() >= 2
                && q_lower.contains(&t.to_lowercase())
        })
        .collect();
    if !tag_sub.is_empty() {
        score += 8 * tag_sub.len() as i32;
        reasons.push(format!("tag 子串命中: {}", tag_sub.join(",")));
    }
    let mut seen: HashSet<String> = HashSet::new();
    let summary_hits = tokenize(&view.summary)
        .into_iter()
        .filter(|w| q_tokens.contains(w) && w.chars().count() >= 2 && seen.insert(w.clone()))
        .count() as i32;
    if summary_hits > 0 {
        score += (3 * summary_hits).min(12);
        reasons.push(format!("summary 词元重叠 ×{summary_hits}"));
    }
    let mut seen_hint: HashSet<String> = HashSet::new();
    let hint_hits = tokenize(&view.input_hint)
        .into_iter()
        .filter(|w| q_tokens.contains(w) && w.chars().count() >= 3 && seen_hint.insert(w.clone()))
        .count() as i32;
    if hint_hits > 0 {
        score += (2 * hint_hits).min(4);
        reasons.push(format!("input_hint 词元重叠 ×{hint_hits}"));
    }
    if score == 0 {
        return (0, Vec::new());
    }
    if view.deterministic {
        score += 5;
        reasons.push("确定性工具（结果可复算）".into());
    }
    if view.has_direct_matcher {
        score += 3;
        reasons.push("支持零 token 直通".into());
    }
    if !view.executable {
        reasons.push("仅静态登记：可被发现，不可执行（未注册可执行 handler）".into());
    }
    (score, reasons)
}
