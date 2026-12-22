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

use crate::bridge::{project_registry_entry, score_view, view_from_spec, ToolMetadataView};
use crate::context::ContextAllowlist;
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateTool {
    pub tool_id: String,
    pub summary: String,
    pub score: i32,
    pub reasons: Vec<String>,
    pub source: CandidateSource,
    /// H.6.1：可被发现 ≠ 允许执行——仅 `ToolDispatch` 编译期注册的 handler 为 true。
    pub executable: bool,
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

/// 打分式候选发现（H.6 + H.6.1 口径，无 tool_id 分支）：dispatch 表项与 registry 静态条目
/// 共用 `bridge::score_view` 统一核心；同 `tool_id` 只保留 Dispatch（可执行）版本；
/// 排序 = 分数降序 → 同分 executable 优先 → tool_id 升序，截断 top_k。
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
        let view = view_from_spec(spec);
        let (score, reasons) = score_view(&view, &q_tokens, &q_lower);
        if score > 0 {
            candidates.push(candidate_from_view(view, score, reasons));
        }
    }

    if let Some(reg) = registry {
        for entry in reg.list() {
            let view = project_registry_entry(entry);
            // 合并去重（H.6.1）：该 tool_id 已在可执行白名单 → 静态投影不再出现
            if dispatch.spec(&view.tool_id).is_some() {
                continue;
            }
            let (score, reasons) = score_view(&view, &q_tokens, &q_lower);
            if score > 0 {
                candidates.push(candidate_from_view(view, score, reasons));
            }
        }
    }

    candidates.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| b.executable.cmp(&a.executable))
            .then_with(|| a.tool_id.cmp(&b.tool_id))
    });
    candidates.truncate(top_k);
    candidates
}

fn candidate_from_view(view: ToolMetadataView, score: i32, reasons: Vec<String>) -> CandidateTool {
    CandidateTool {
        tool_id: view.tool_id.clone(),
        summary: view.summary,
        score,
        reasons,
        source: if view.executable {
            CandidateSource::Dispatch
        } else {
            CandidateSource::Registry
        },
        executable: view.executable,
    }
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RejectReason {
    pub tool_id: String,
    pub message: String,
}

/// 唯一执行闸门（H.6.1）：只有 `ToolDispatch` 编译期注册的 handler 允许执行。
/// registry 命中只细化拒绝理由（区分「已登记未白名单」与「完全未知」），**不改变 fail-closed 结论**。
pub fn resolve_dispatch_permission(
    tool_id: &str,
    dispatch: &ToolDispatch,
) -> std::result::Result<(), RejectReason> {
    if dispatch.spec(tool_id).is_some() {
        return Ok(());
    }
    let message = if dispatch.in_registry_hint(tool_id) {
        format!(
            "工具 `{tool_id}` 已登记于静态清单 ToolRegistry，但未加入 ToolDispatch 可执行白名单，拒绝执行"
        )
    } else {
        format!("未登记工具 `{tool_id}`，fail-closed 拒绝执行（不编造结果）")
    };
    Err(RejectReason {
        tool_id: tool_id.to_string(),
        message,
    })
}

/// 后置委派（H.6-2）：Accepted 候选 `kind == "tool_call"` 时按 target 执行；
/// 未登记 → fail-closed：显式拒绝、result=None（绝不编造）+ `error`/`friction.detected` 留痕。
pub fn dispatch_from_proposal(
    proposal: &CandidateProposal,
    dispatch: &mut ToolDispatch,
    trace: Option<&mut TraceSink>,
) -> DispatchOutcome {
    dispatch_from_proposal_with_vision(proposal, dispatch, trace, None)
}

/// 带本轮视野（H.7 `CompiledContext::allowlist()`）的后置委派：
/// **未入本轮视野的工具先于 `resolve_dispatch_permission` 被 fail-closed 拒绝并留痕**
/// （class=`tool.out_of_vision`，不写 friction——工具并非缺失，而是越界引用），
/// 即使它已在 `ToolDispatch` 编译期白名单内也不可执行；handler 绝不被调用。
pub fn dispatch_from_proposal_with_vision(
    proposal: &CandidateProposal,
    dispatch: &mut ToolDispatch,
    mut trace: Option<&mut TraceSink>,
    vision: Option<&ContextAllowlist>,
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

    // H.7 视野闸门：未入本轮编译白名单的工具，先于执行权闸门 fail-closed
    if let Some(v) = vision {
        if !v.contains_tool(&target) {
            let reason = format!(
                "工具 `{target}` 未入本轮视野（H.7 编译白名单），fail-closed 拒绝执行（发现 ≠ 执行 ≠ 本轮可见）"
            );
            let mut ids = Vec::new();
            if let Some(sink) = trace.as_mut() {
                if let Ok(id) = record_error(
                    sink,
                    &target,
                    "tool.out_of_vision",
                    &reason,
                    FailureClass::ModelMisunderstanding,
                ) {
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
    }

    if let Err(rej) = resolve_dispatch_permission(&target, dispatch) {
        let mut ids = Vec::new();
        if let Some(sink) = trace.as_mut() {
            if let Ok(id) = record_error(
                sink,
                &target,
                "tool.unknown_target",
                &rej.message,
                FailureClass::MissingTool,
            ) {
                ids.push(id);
            }
            if let Ok(id) = record_friction(sink, &target, &rej.message) {
                ids.push(id);
            }
        }
        return DispatchOutcome {
            status: DispatchStatus::Rejected,
            tool_id: Some(target),
            result: None,
            reject_reason: Some(rej.message),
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
