//! H.6 ToolFinder（docs/03 H.6）：基于分数的动态发现 + 零 token 前置直通 + 后置委派。
//!
//! 纪律：所有匹配逻辑读 `ToolSpec` 元数据，**无任何按 tool_id 的特判分支**；
//! 未登记目标一律 fail-closed 显式拒绝并留痕（复用现有 28 标签），绝不编造结果。

use dendro_proto::{
    Blame, CandidateProposal, ErrorData, EventKind, FailureClass, FrictionDetectedData,
    FrictionType, StepActData, StepStatus,
};
use dendro_store::ToolRegistry;
use serde_json::{json, Value};

use crate::dispatch::{ToolCallRequest, ToolCallResult, ToolDispatch};
use crate::friction::sanitize;
use crate::trace_sink::TraceSink;
use dendro_store::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateSource {
    /// 已注册可执行 handler（ToolDispatch 表内）。
    Dispatch,
    /// 仅 G 节静态登记，未注册 handler，只能作候选提示。
    Registry,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CandidateTool {
    pub tool_id: String,
    pub summary: String,
    pub score: i32,
    pub reasons: Vec<String>,
    pub source: CandidateSource,
}

/// 无分词器依赖的确定性切词：ASCII 连续字母数字为词；CJK 连续段产单字 + 相邻二元组。
pub fn tokenize(query: &str) -> Vec<String> {
    let lower = query.to_lowercase();
    let chars: Vec<char> = lower.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c.is_ascii_alphanumeric() {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '.') {
                i += 1;
            }
            out.push(chars[start..i].iter().collect());
        } else if is_cjk(c) {
            let start = i;
            while i < chars.len() && is_cjk(chars[i]) {
                i += 1;
            }
            let run: Vec<char> = chars[start..i].to_vec();
            for w in &run {
                out.push(w.to_string());
            }
            for pair in run.windows(2) {
                out.push(pair.iter().collect());
            }
        } else {
            i += 1;
        }
    }
    out
}

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{4e00}'..='\u{9fff}')
}

/// 打分式候选发现（H.6 口径，无 tool_id 分支）：分数降序、同分 tool_id 升序，截断 top_k。
pub fn find_candidates(
    query: &str,
    dispatch: &ToolDispatch,
    registry: Option<&ToolRegistry>,
    top_k: usize,
) -> Vec<CandidateTool> {
    let q_lower = query.to_lowercase();
    let q_tokens: std::collections::HashSet<String> = tokenize(query).into_iter().collect();
    let mut candidates = Vec::new();

    for spec in dispatch.specs() {
        let mut score = 0i32;
        let mut reasons: Vec<String> = Vec::new();
        let id_lower = spec.tool_id.to_lowercase();

        if q_lower.contains(&id_lower) {
            score += 100;
            reasons.push(format!("query 全含 tool_id `{}`", spec.tool_id));
        }
        let id_hits: Vec<&str> = id_lower
            .split(['.', '-', '_'])
            .filter(|w| w.chars().count() >= 3 && q_tokens.contains(*w))
            .collect();
        if !id_hits.is_empty() {
            score += 40;
            reasons.push(format!("id 词元命中: {}", id_hits.join(",")));
        }
        let tag_exact: Vec<&str> = spec
            .tags
            .iter()
            .map(String::as_str)
            .filter(|t| q_tokens.contains(&t.to_lowercase()))
            .collect();
        if !tag_exact.is_empty() {
            score += 15 * tag_exact.len() as i32;
            reasons.push(format!("tag 精确命中: {}", tag_exact.join(",")));
        }
        let tag_sub: Vec<&str> = spec
            .tags
            .iter()
            .map(String::as_str)
            .filter(|t| {
                !t.is_empty()
                    && !tag_exact.contains(t)
                    && t.chars().count() >= 2
                    && q_lower.contains(&t.to_lowercase())
            })
            .collect();
        if !tag_sub.is_empty() {
            score += 8 * tag_sub.len() as i32;
            reasons.push(format!("tag 子串命中: {}", tag_sub.join(",")));
        }
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let summary_hits = tokenize(&spec.summary)
            .into_iter()
            .filter(|w| q_tokens.contains(w) && w.chars().count() >= 2 && seen.insert(w.clone()))
            .count() as i32;
        if summary_hits > 0 {
            score += (3 * summary_hits).min(12);
            reasons.push(format!("summary 词元重叠 ×{summary_hits}"));
        }
        let mut seen_hint: std::collections::HashSet<String> = std::collections::HashSet::new();
        let hint_hits = tokenize(&spec.input_hint)
            .into_iter()
            .filter(|w| {
                q_tokens.contains(w) && w.chars().count() >= 3 && seen_hint.insert(w.clone())
            })
            .count() as i32;
        if hint_hits > 0 {
            score += (2 * hint_hits).min(4);
            reasons.push(format!("input_hint 词元重叠 ×{hint_hits}"));
        }
        if spec.deterministic {
            score += 5;
            reasons.push("确定性工具（结果可复算）".into());
        }
        if spec.direct_matcher.is_some() {
            score += 3;
            reasons.push("支持零 token 直通".into());
        }
        if score > 0 {
            candidates.push(CandidateTool {
                tool_id: spec.tool_id.clone(),
                summary: spec.summary.clone(),
                score,
                reasons,
                source: CandidateSource::Dispatch,
            });
        }
    }

    if let Some(reg) = registry {
        for entry in reg.list() {
            let mut score = 0i32;
            let mut reasons: Vec<String> = Vec::new();
            let id_lower = entry.id.to_lowercase();
            let id_hits: Vec<&str> = id_lower
                .split(['.', '-', '_'])
                .filter(|w| w.chars().count() >= 3 && q_tokens.contains(*w))
                .collect();
            if !id_hits.is_empty() {
                score += (10 * id_hits.len() as i32).min(20);
                reasons.push(format!("registry id 词元命中: {}", id_hits.join(",")));
            }
            if let Some(purpose) = &entry.purpose {
                let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
                let hits = tokenize(purpose)
                    .into_iter()
                    .filter(|w| {
                        q_tokens.contains(w) && w.chars().count() >= 2 && seen.insert(w.clone())
                    })
                    .count() as i32;
                if hits > 0 {
                    score += (5 * hits).min(15);
                    reasons.push(format!("purpose 词元重叠 ×{hits}"));
                }
            }
            if score > 0 {
                candidates.push(CandidateTool {
                    tool_id: entry.id.clone(),
                    summary: entry
                        .purpose
                        .clone()
                        .unwrap_or_else(|| format!("{} 提供的静态工具", entry.provider)),
                    score,
                    reasons,
                    source: CandidateSource::Registry,
                });
            }
        }
    }

    candidates.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.tool_id.cmp(&b.tool_id))
    });
    candidates.truncate(top_k);
    candidates
}

/// 前置直通（H.6-1）：当且仅当**唯一** direct_matcher 命中才执行；零命中/歧义 → None 回落，不拦正常路径。
pub fn try_dispatch_direct(input: &str, dispatch: &mut ToolDispatch) -> Option<ToolCallResult> {
    let hits: Vec<(String, Value)> = dispatch
        .specs()
        .into_iter()
        .filter_map(|spec| {
            let matcher = spec.direct_matcher?;
            matcher(input).map(|args| (spec.tool_id.clone(), args))
        })
        .collect();
    if hits.len() != 1 {
        return None;
    }
    let (tool_id, args) = hits.into_iter().next()?;
    Some(dispatch.call(&ToolCallRequest { tool_id, args }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchStatus {
    /// 候选不是 tool_call 动作：不委派、不留痕。
    NotToolCall,
    /// 已注册工具执行成功（step.act 留痕）。
    Executed,
    /// 已注册但执行失败 / 被 K1/K3 拦下（error 留痕）。
    Failed,
    /// target 缺失或未登记：fail-closed 拒绝（error + friction.detected 留痕）。
    Rejected,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DispatchOutcome {
    pub status: DispatchStatus,
    pub tool_id: Option<String>,
    pub result: Option<ToolCallResult>,
    pub reject_reason: Option<String>,
    pub trace_event_ids: Vec<String>,
}

/// 后置委派（H.6-2）：Accepted 候选 `kind == "tool_call"` 时按 target 执行；
/// 未登记 → fail-closed：显式拒绝、result=None（绝不编造）+ `error`/`friction.detected` 留痕。
pub fn dispatch_from_proposal(
    proposal: &CandidateProposal,
    dispatch: &mut ToolDispatch,
    mut trace: Option<&mut TraceSink>,
) -> DispatchOutcome {
    let action = &proposal.suggested_action;
    if action.kind != "tool_call" {
        return DispatchOutcome {
            status: DispatchStatus::NotToolCall,
            tool_id: None,
            result: None,
            reject_reason: None,
            trace_event_ids: vec![],
        };
    }
    let target = match action
        .target
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        Some(t) => t.to_string(),
        None => {
            let reason = "tool_call 提案缺少 target（工具 id），fail-closed 拒绝执行".to_string();
            let mut ids = Vec::new();
            if let Some(sink) = trace.as_mut() {
                if let Ok(id) = record_error(
                    sink,
                    "tool_call",
                    "tool.unknown_target",
                    &reason,
                    FailureClass::MissingTool,
                ) {
                    ids.push(id);
                }
                if let Ok(id) = record_friction(sink, "(no-target)", &reason) {
                    ids.push(id);
                }
            }
            return DispatchOutcome {
                status: DispatchStatus::Rejected,
                tool_id: None,
                result: None,
                reject_reason: Some(reason),
                trace_event_ids: ids,
            };
        }
    };

    if dispatch.spec(&target).is_none() {
        let reason = format!("未登记工具 `{target}`，fail-closed 拒绝执行（不编造结果）");
        let mut ids = Vec::new();
        if let Some(sink) = trace.as_mut() {
            if let Ok(id) = record_error(
                sink,
                &target,
                "tool.unknown_target",
                &reason,
                FailureClass::MissingTool,
            ) {
                ids.push(id);
            }
            if let Ok(id) = record_friction(sink, &target, &reason) {
                ids.push(id);
            }
        }
        return DispatchOutcome {
            status: DispatchStatus::Rejected,
            tool_id: Some(target),
            result: None,
            reject_reason: Some(reason),
            trace_event_ids: ids,
        };
    }

    // 参数约定（H.6）：detail 可解析为 JSON 对象 → 直接作 args；否则 {"input": detail}，
    // 各 handler 在工具内部归一参数名——本函数不按工具分支。
    let args: Value = match action.detail.as_deref() {
        None => json!({}),
        Some(d) => match serde_json::from_str::<Value>(d) {
            Ok(v) if matches!(v, Value::Object(_)) => v,
            _ => json!({ "input": d }),
        },
    };

    let result = dispatch.call(&ToolCallRequest {
        tool_id: target.clone(),
        args: args.clone(),
    });

    let mut ids = Vec::new();
    if let Some(sink) = trace.as_mut() {
        if result.ok {
            let (clean_params, _) = sanitize(&serde_json::to_string(&args).unwrap_or_default());
            let step = StepActData {
                step_id: format!("dispatch-{target}"),
                capability: target.clone(),
                channel: "dispatch".into(),
                action: target.clone(),
                params_redacted: Some(json!(clean_params)),
                state_hash_before: None,
                state_hash_after: Some(result.observed_sha256.clone()),
                status: StepStatus::Ok,
                verify: None,
                duration_ms: result.duration_ms,
                tokens_est: Some(0),
                retry: 0,
            };
            if let Ok(id) = sink.append(&target, "step.act", EventKind::StepAct(step)) {
                ids.push(id);
            }
        } else {
            let (class, fc) = classify_failure(&result.output);
            if let Ok(id) = record_error(sink, &target, class, &result.output, fc) {
                ids.push(id);
            }
        }
    }

    let status = if result.ok {
        DispatchStatus::Executed
    } else {
        DispatchStatus::Failed
    };
    DispatchOutcome {
        status,
        tool_id: Some(target),
        result: Some(result),
        reject_reason: None,
        trace_event_ids: ids,
    }
}

fn classify_failure(output: &str) -> (&'static str, FailureClass) {
    if output.starts_with("K1 已中止") {
        ("aborted", FailureClass::HumanWait)
    } else if output.starts_with("K3 预算触顶") {
        ("budget.exceeded", FailureClass::CommandEnvError)
    } else {
        ("tool.handler_error", FailureClass::CommandEnvError)
    }
}

fn record_error(
    sink: &mut TraceSink,
    subject: &str,
    class: &str,
    message: &str,
    failure_class: FailureClass,
) -> Result<String> {
    sink.append(
        subject,
        "error",
        EventKind::Error(ErrorData {
            class: class.to_string(),
            message: sanitize(message).0,
            blame: Blame::Step,
            failure_class,
            loss_est_ms: 0,
            loss_est_tokens: 0,
        }),
    )
}

fn record_friction(sink: &mut TraceSink, wanted: &str, reason: &str) -> Result<String> {
    sink.append(
        wanted,
        "friction.detected",
        EventKind::FrictionDetected(FrictionDetectedData {
            friction_type: FrictionType::MissingPrimitive,
            wanted: sanitize(wanted).0,
            workaround_cost: None,
            frequency: None,
            feasible_path: Some(format!(
                "在 dispatch 注册 `{}` 的确定性 handler 后重放（原因: {}）",
                if wanted.is_empty() { "工具" } else { wanted },
                sanitize(reason).0
            )),
            tier_feasible: Some(true),
            step_id: None,
        }),
    )
}
