//! H.8 最小主循环（docs/03 v2.12）：把已验收组件串成一条可独立执行的完整闭环——
//! 接单与前置直通（H.6，零 token 截胡）→ 确定性上下文编译（H.7）→
//! 受控唤醒无状态算力（H.3 + K1/K3 + 视野闸门）→ 双白名单委派（H.6.1+H.7）→
//! 提案落库（H.5）与 `task.start`/`task.end` 审计收口。
//!
//! 纪律：纯编排零全局状态；离线测试走 mock backend，绝不真实调用云端 API；
//! trace 只复用现有 28 标签（error class 新增 `context.p0_exceeds_budget` 为数据非标签）。

use std::path::Path;
use std::time::Instant;

use chrono::Utc;
use dendro_proto::{
    Blame, Confidence, ErrorData, EventKind, FactStatus, FailureClass, GateEventData, StepActData,
    StepObserveData, StepStatus, TaskEndData, TaskSource, TaskStartData, TaskStatus, UserFeedback,
    WorkspaceSnapshot,
};
use dendro_store::{FactStore, Result, StoreError, ToolRegistry};
use serde_json::{json, Value};

use crate::abort::AbortHandle;
use crate::budget::BudgetLimits;
use crate::compute::ComputeBackend;
use crate::context::{
    CompileError, CompiledContext, ContextBudget, ContextCompileRequest, ContextCompiler,
    ContextFactInput, PolicyRuleInput, SessionTurnSummary,
};
use crate::dispatch::{ToolCallResult, ToolDispatch};
use crate::envelope::{
    guardrail_response, EnvelopeLimits, EnvelopeMeta, EnvelopeStatus, ResponseEnvelope,
};
use crate::finder::{
    dispatch_from_proposal_with_vision, find_candidates, tokenize, try_dispatch_direct,
    DispatchStatus,
};
use crate::friction::sanitize;
use crate::review::{LedgerOutcome, ProposalLedger};
use crate::step::{ReasoningStep, StepVerdict};
use crate::trace_sink::TraceSink;

/// 编译预算的未暴露维度默认值（CLI 只开 max_input_tokens / top_k 两个口）。
const DEFAULT_MAX_FACTS: usize = 64;
const DEFAULT_MAX_RECENT_TURNS: usize = 5;

pub const DEFAULT_SYSTEM_CONTRACT: &str =
    "你是年轮运行时：只引用已核验事实作为前提，只使用本轮视野内的工具；不确定时输出低置信提案等待人工裁决，绝不编造。";
pub const DEFAULT_OUTPUT_SCHEMA_HINT: &str = r#"返回 CandidateProposal JSON：{proposal_summary, premise_ids[], missing_slots[], confidence: low|medium|high, suggested_action: {kind, target, detail}}"#;

/// 运行选项（K1/K3 守卫由此注入；`Default` = 离线安全档）。
#[derive(Clone)]
pub struct RunOptions {
    /// H.7 编译预算锚（P0 装不下 → 硬失败，绝不调 API）。
    pub max_input_tokens: usize,
    /// ToolFinder 候选截断。
    pub top_k: usize,
    /// 只编译上下文并返回 `RunOutcome::Compiled`，不调 backend。
    pub dry_run: bool,
    /// K3 硬上限。
    pub budget: BudgetLimits,
    /// K1 急停句柄。
    pub abort: AbortHandle,
    /// 强制 Hard Pin 的 fact id（仍受资格线与 token 预算约束）。
    pub pinned_facts: Vec<String>,
    /// 近期轮次摘要（最小闭环暂由调用方注入，不做持久化）。
    pub turns: Vec<SessionTurnSummary>,
    pub system_contract: String,
    pub output_schema_hint: String,
    /// H.14：是否把已批生效规程注入编译上下文（`run --no-apply` 置 false 复现旧行为）。
    pub apply_policies: bool,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            max_input_tokens: 4096,
            top_k: 8,
            dry_run: false,
            budget: BudgetLimits::default(),
            abort: AbortHandle::new(),
            pinned_facts: vec![],
            turns: vec![],
            system_contract: DEFAULT_SYSTEM_CONTRACT.into(),
            output_schema_hint: DEFAULT_OUTPUT_SCHEMA_HINT.into(),
            apply_policies: true,
        }
    }
}

/// 一次运行的终态（CLI 摘要打印 `path_label()`）。
#[derive(Debug, Clone, PartialEq)]
pub enum RunOutcome {
    /// 前置直通命中：零 token，backend 从未被调用。
    Direct {
        tool_id: String,
        result: ToolCallResult,
        api_calls: u64,
        trace_event_ids: Vec<String>,
    },
    /// `--dry-run`：只产出编译上下文。
    Compiled {
        context: CompiledContext,
        trace_event_ids: Vec<String>,
    },
    /// L4 草案委派工具成功执行（双白名单全过）。
    Executed {
        tool_id: String,
        result: ToolCallResult,
        proposal_summary: String,
        api_calls: u64,
        estimated_tokens: usize,
        /// 后端实回传 tokens（dashscope 口径 = usage.total_tokens）；无调用为 0。
        api_tokens: u64,
        trace_event_ids: Vec<String>,
    },
    /// 非工具类 Accepted 草案落 ProposalLedger 待人工审批（H.5）。
    Proposed {
        proposal_id: String,
        proposal_summary: String,
        api_calls: u64,
        estimated_tokens: usize,
        api_tokens: u64,
        trace_event_ids: Vec<String>,
    },
    /// 执行闸门 fail-closed（越界 / 未登记 / handler 失败）。
    Rejected {
        tool_id: Option<String>,
        reason: String,
        api_calls: u64,
        estimated_tokens: usize,
        api_tokens: u64,
        trace_event_ids: Vec<String>,
    },
    /// 幻觉前提 / 预算 / 中止 / 输出违例等被 ReasoningStep 拦下。
    Blocked {
        verdict: StepVerdict,
        api_calls: u64,
        estimated_tokens: usize,
        api_tokens: u64,
        trace_event_ids: Vec<String>,
    },
}

impl RunOutcome {
    pub fn path_label(&self) -> &'static str {
        match self {
            RunOutcome::Direct { .. } => "direct",
            RunOutcome::Compiled { .. } => "compiled",
            RunOutcome::Executed { .. } => "executed",
            RunOutcome::Proposed { .. } => "proposed",
            RunOutcome::Rejected { .. } => "rejected",
            RunOutcome::Blocked { .. } => "blocked",
        }
    }

    pub fn api_calls(&self) -> u64 {
        match self {
            RunOutcome::Direct { api_calls, .. }
            | RunOutcome::Executed { api_calls, .. }
            | RunOutcome::Proposed { api_calls, .. }
            | RunOutcome::Rejected { api_calls, .. }
            | RunOutcome::Blocked { api_calls, .. } => *api_calls,
            RunOutcome::Compiled { .. } => 0,
        }
    }

    pub fn trace_event_ids(&self) -> &[String] {
        match self {
            RunOutcome::Direct {
                trace_event_ids, ..
            }
            | RunOutcome::Compiled {
                trace_event_ids, ..
            }
            | RunOutcome::Executed {
                trace_event_ids, ..
            }
            | RunOutcome::Proposed {
                trace_event_ids, ..
            }
            | RunOutcome::Rejected {
                trace_event_ids, ..
            }
            | RunOutcome::Blocked {
                trace_event_ids, ..
            } => trace_event_ids,
        }
    }
}

/// 运行级硬错误（存储故障 / P0 编译预算不足）；闸门拦截一律走 `RunOutcome`，不是错误。
#[derive(Debug)]
pub enum RunError {
    Store(StoreError),
    /// H.7：P0（契约头+签名+用户输入）装不下，绝不强行调 API。
    P0ExceedsBudget {
        required: usize,
        limit: usize,
    },
}

impl From<StoreError> for RunError {
    fn from(e: StoreError) -> Self {
        RunError::Store(e)
    }
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunError::Store(e) => write!(f, "存储层故障: {e}"),
            RunError::P0ExceedsBudget { required, limit } => write!(
                f,
                "上下文编译 P0 需 {required} tokens 超出预算 {limit}，未调用任何 API"
            ),
        }
    }
}

impl std::error::Error for RunError {}

/// 最小主循环单趟：接收任务 → 直通截胡 → 确定性编译 → 受控唤醒 → 双闸门委派 → 落库收口。
///
/// 目录布局沿用 `<root>/facts`、`<root>/tools.json`（可选）、`<root>/trace.jsonl`、
/// `<root>/proposals/`（H.5）。所有留痕复用现有 28 标签。
pub fn run_once(
    root: &Path,
    input: &str,
    opts: &RunOptions,
    backend: &dyn ComputeBackend,
) -> std::result::Result<RunOutcome, RunError> {
    let subject = format!("run-{}", Utc::now().timestamp_millis());
    run_once_inner(root, input, opts, backend, &subject)
}

fn run_once_inner(
    root: &Path,
    input: &str,
    opts: &RunOptions,
    backend: &dyn ComputeBackend,
    subject: &str,
) -> std::result::Result<RunOutcome, RunError> {
    let t0 = Instant::now();

    // ---- 组件装配 ----------------------------------------------------------
    let mut dispatch = ToolDispatch::with_builtins();
    let registry_path = root.join("tools.json");
    let registry = if registry_path.exists() {
        Some(ToolRegistry::open(&registry_path)?)
    } else {
        None
    };
    if let Some(reg) = &registry {
        dispatch.load_registry_hint(reg);
    }
    let mut sink = TraceSink::open(root.join("trace.jsonl"), "run")?;
    let clean_input = sanitize(input).0;

    let mut ids = Vec::new();
    ids.push(sink.append_task(
        subject,
        subject,
        "task.start",
        EventKind::TaskStart(TaskStartData {
            intent: clean_input.clone(),
            source: TaskSource::User,
            priority: None,
            budget: None,
        }),
    )?);

    // 审计收口：task.end + dropped_report 摘要 + token 消耗
    let finish = |sink: &mut TraceSink,
                  ids: &mut Vec<String>,
                  status: TaskStatus,
                  assessment: String,
                  tokens_est: u64|
     -> Result<()> {
        let id = sink.append_task(
            subject,
            subject,
            "task.end",
            EventKind::TaskEnd(TaskEndData {
                status,
                deliverables: vec![],
                user_feedback: UserFeedback::None,
                self_assessment: Some(assessment),
                duration_ms: t0.elapsed().as_millis() as u64,
                turns: Some(1),
                tokens_est: Some(tokens_est),
            }),
        )?;
        ids.push(id);
        Ok(())
    };

    // ---- 1) 前置直通（零 token 截胡，绝不唤醒 LLM）-------------------------
    if let Some(result) = try_dispatch_direct(input, &mut dispatch) {
        let ok = result.ok;
        let (clean_params, _) = sanitize(&json!({ "input": input }).to_string());
        let act = StepActData {
            step_id: format!("direct-{}", result.tool_id),
            capability: result.tool_id.clone(),
            channel: "dispatch".into(),
            action: result.tool_id.clone(),
            params_redacted: Some(json!(clean_params)),
            state_hash_before: None,
            state_hash_after: Some(result.observed_sha256.clone()),
            status: if ok {
                StepStatus::Ok
            } else {
                StepStatus::Failed
            },
            verify: None,
            duration_ms: result.duration_ms,
            tokens_est: Some(0),
            retry: 0,
        };
        ids.push(sink.append(&result.tool_id, "step.act", EventKind::StepAct(act))?);
        finish(
            &mut sink,
            &mut ids,
            if ok {
                TaskStatus::Done
            } else {
                TaskStatus::Failed
            },
            format!("path=direct tool={} ok={ok} api_calls=0", result.tool_id),
            0,
        )?;
        return Ok(RunOutcome::Direct {
            tool_id: result.tool_id.clone(),
            result,
            api_calls: 0,
            trace_event_ids: ids,
        });
    }

    // ---- 2) 确定性上下文编译（H.7）----------------------------------------
    let fact_inputs = project_facts(root, input, &opts.pinned_facts)?;
    let grounded: Vec<String> = fact_inputs
        .iter()
        .filter(|f| f.verified)
        .map(|f| f.fact_id.clone())
        .collect();
    let candidates = find_candidates(input, &dispatch, registry.as_ref(), opts.top_k);
    let core_tool_signatures: Vec<String> = dispatch
        .specs()
        .into_iter()
        .map(|s| format!("{}: {}", s.tool_id, s.summary))
        .collect();
    // H.14：已批生效规程投影（--no-apply 关闭；投影失败按无规程，绝不打断主循环）。
    // 同时补 P4/H.5 状态迁移留痕（policy.suspended / policy.withdrawn，trace 幂等）。
    let mut policy_rules: Vec<PolicyRuleInput> = Vec::new();
    if opts.apply_policies {
        if let Ok(proj) = crate::apply::active_policy_rules(root) {
            policy_rules = proj
                .rules
                .iter()
                .filter(|r| r.status == "active")
                .map(|r| PolicyRuleInput {
                    proposal_id: r.proposal_id.clone(),
                    tool: r.tool.clone(),
                    error_code: r.error_code.clone(),
                    detail: r.detail.clone(),
                })
                .collect();
            let trace_raw = std::fs::read_to_string(root.join("trace.jsonl")).unwrap_or_default();
            for (gate, pid) in crate::apply::missing_transition_marks(&proj, &trace_raw) {
                ids.push(sink.append(
                    subject,
                    "gate.checked",
                    EventKind::Gate(GateEventData {
                        gate: gate.into(),
                        proposal_id: subject.to_string(),
                        pass: true,
                        detail: Some(json!({ "pid": pid }).to_string()),
                    }),
                )?);
            }
        }
    }
    let req = ContextCompileRequest {
        system_contract: opts.system_contract.clone(),
        output_schema_hint: opts.output_schema_hint.clone(),
        core_tool_signatures,
        user_input: input.to_string(),
        facts: fact_inputs,
        candidates,
        policy_rules,
        recent_turns: opts.turns.clone(),
        budget: ContextBudget {
            max_input_tokens: opts.max_input_tokens,
            max_facts: DEFAULT_MAX_FACTS,
            max_tools: opts.top_k.max(1),
            max_recent_turns: DEFAULT_MAX_RECENT_TURNS,
        },
    };
    let compiled = match ContextCompiler::compile(&req) {
        Ok(c) => c,
        Err(CompileError::P0ExceedsBudget { required, limit }) => {
            // 硬失败留痕后返回 Err：绝不强行调 API
            ids.push(sink.append(
                subject,
                "error",
                EventKind::Error(ErrorData {
                    class: "context.p0_exceeds_budget".into(),
                    message: format!(
                        "上下文编译 P0 需 {required} tokens，超出预算 {limit}（backend 未调用）"
                    ),
                    blame: Blame::Env,
                    failure_class: FailureClass::CommandEnvError,
                    loss_est_ms: 0,
                    loss_est_tokens: 0,
                }),
            )?);
            finish(
                &mut sink,
                &mut ids,
                TaskStatus::Failed,
                format!("path=p0_exceeds_budget required={required} limit={limit} api_calls=0"),
                0,
            )?;
            return Err(RunError::P0ExceedsBudget { required, limit });
        }
    };
    // H.14 注入留痕：每次 run 至多一条 gate.checked（gate=policy.injected），
    // detail 记录本轮实际注入的规则 id 清单；未注入 → 不留痕。
    if !compiled.included_policy_ids.is_empty() {
        ids.push(sink.append(
            subject,
            "gate.checked",
            EventKind::Gate(GateEventData {
                gate: "policy.injected".into(),
                proposal_id: subject.to_string(),
                pass: true,
                detail: Some(json!({ "injected": compiled.included_policy_ids }).to_string()),
            }),
        )?);
    }
    let dropped_summary = format!("dropped={:?}", compiled.dropped_report.counts_by_layer);
    if opts.dry_run {
        finish(
            &mut sink,
            &mut ids,
            TaskStatus::Done,
            format!(
                "path=dry-run estimated_tokens={} {dropped_summary} api_calls=0",
                compiled.estimated_tokens
            ),
            compiled.estimated_tokens as u64,
        )?;
        return Ok(RunOutcome::Compiled {
            context: compiled,
            trace_event_ids: ids,
        });
    }
    let allowlist = compiled.allowlist();

    // ---- 3) 受控唤醒（K1 + K3 + H.3 视野闸门）------------------------------
    let snapshot = WorkspaceSnapshot {
        trace_id: subject.to_string(),
        current_goal: clean_input.clone(),
        active_constraints: vec!["A3 不外发".into(), "A4 不记录凭据".into()],
        grounded_facts: grounded,
        recent_anomalies: vec![],
        token_budget: opts.max_input_tokens,
        created_at: Utc::now(),
    };
    let mut step = ReasoningStep::open(
        root.join("trace.jsonl"),
        opts.abort.clone(),
        crate::budget::BudgetGuard::new(opts.budget),
    )?;
    // H.3 协议 v2：编译产物 prompt_text 随快照一并传后端（真实模型可见工具签名与候选段）
    let report = step.run_with_prompt(
        &snapshot,
        backend,
        Some(&allowlist),
        Some(&compiled.prompt_text),
    )?;
    ids.extend(report.trace_event_ids.iter().cloned());
    let api_calls = report.budget.usage.calls;
    let est = compiled.estimated_tokens;
    let api_tokens = report.budget.usage.tokens;

    if !report.verdict.accepted() {
        let verdict = report.verdict.clone();
        finish(
            &mut sink,
            &mut ids,
            TaskStatus::Failed,
            format!(
                "path=blocked verdict={verdict:?} api_calls={api_calls} estimated_tokens={est} {dropped_summary}"
            ),
            est as u64,
        )?;
        return Ok(RunOutcome::Blocked {
            verdict,
            api_calls,
            estimated_tokens: est,
            api_tokens,
            trace_event_ids: ids,
        });
    }
    let response = report.response.expect("Accepted 必携带响应");
    let proposal = &response.proposal;

    // ---- 4) 双白名单闸门与后置委派（H.6.1 + H.7）---------------------------
    if proposal.suggested_action.kind == "tool_call" {
        let outcome = dispatch_from_proposal_with_vision(
            proposal,
            &mut dispatch,
            Some(&mut sink),
            Some(&allowlist),
        );
        ids.extend(outcome.trace_event_ids.iter().cloned());
        let tokens = est as u64 + response.tokens_used;
        return match outcome.status {
            DispatchStatus::Executed => {
                let result = outcome.result.expect("Executed 必携带结果");
                finish(
                    &mut sink,
                    &mut ids,
                    TaskStatus::Done,
                    format!(
                        "path=executed tool={} api_calls={api_calls} estimated_tokens={est} {dropped_summary}",
                        outcome.tool_id.as_deref().unwrap_or_default()
                    ),
                    tokens,
                )?;
                Ok(RunOutcome::Executed {
                    tool_id: outcome.tool_id.unwrap_or_default(),
                    result,
                    proposal_summary: proposal.proposal_summary.clone(),
                    api_calls,
                    estimated_tokens: est,
                    api_tokens,
                    trace_event_ids: ids,
                })
            }
            DispatchStatus::Rejected => {
                let reason = outcome.reject_reason.clone().unwrap_or_default();
                finish(
                    &mut sink,
                    &mut ids,
                    TaskStatus::Failed,
                    format!(
                        "path=rejected tool={} api_calls={api_calls} estimated_tokens={est} reason={reason}",
                        outcome.tool_id.as_deref().unwrap_or_default()
                    ),
                    tokens,
                )?;
                Ok(RunOutcome::Rejected {
                    tool_id: outcome.tool_id,
                    reason,
                    api_calls,
                    estimated_tokens: est,
                    api_tokens,
                    trace_event_ids: ids,
                })
            }
            _ => {
                // Failed（handler 执行报错）/ NotToolCall（不应到达）：按拒绝收口，留痕已由委派层写入
                let reason = outcome
                    .result
                    .map(|r| r.output)
                    .or(outcome.reject_reason)
                    .unwrap_or_else(|| format!("意外委派状态 {:?}", outcome.status));
                finish(
                    &mut sink,
                    &mut ids,
                    TaskStatus::Failed,
                    format!("path=rejected api_calls={api_calls} reason={reason}"),
                    tokens,
                )?;
                Ok(RunOutcome::Rejected {
                    tool_id: outcome.tool_id,
                    reason,
                    api_calls,
                    estimated_tokens: est,
                    api_tokens,
                    trace_event_ids: ids,
                })
            }
        };
    }

    // ---- 5) 非工具类 Accepted 草案 → ProposalLedger 待人工拍板（H.5）-------
    let mut ledger = ProposalLedger::open(root)?;
    let (proposal_id, status) =
        match ledger.record_accepted(proposal, &snapshot.trace_id, &report.trace_event_ids)? {
            LedgerOutcome::Stored(pid) | LedgerOutcome::Duplicate(pid) => {
                (pid, TaskStatus::Partial)
            }
            LedgerOutcome::CapacityBlocked(msg) => (msg, TaskStatus::Failed),
        };
    finish(
        &mut sink,
        &mut ids,
        status,
        format!(
            "path=proposed proposal_id={proposal_id} api_calls={api_calls} estimated_tokens={est} {dropped_summary}"
        ),
        est as u64 + response.tokens_used,
    )?;
    Ok(RunOutcome::Proposed {
        proposal_id,
        proposal_summary: proposal.proposal_summary.clone(),
        api_calls,
        estimated_tokens: est,
        api_tokens,
        trace_event_ids: ids,
    })
}

/// FactStore 当前版 → `ContextFactInput` 投影：
/// verified = `FactStatus::Verified`；stale/retired 进 status_note（H.7 资格线自动拒）；
/// relevance = 输入与事实文本的词元重叠数（确定性，无模型参与）；Fact 无依赖字段 → 空闭包。
fn project_facts(root: &Path, input: &str, pinned: &[String]) -> Result<Vec<ContextFactInput>> {
    let store = FactStore::open(root.join("facts"))?;
    let q_tokens: std::collections::HashSet<String> = tokenize(input).into_iter().collect();
    let mut out = Vec::new();
    for id in store.ids()? {
        let f = store.current(&id)?;
        let text = format!("{} {} {}", f.subject, f.predicate, f.value);
        let relevance = tokenize(&text)
            .into_iter()
            .filter(|t| q_tokens.contains(t))
            .count() as i32;
        let status_note = match f.status {
            FactStatus::Stale => Some("stale（探针不一致，等待复验）".to_string()),
            FactStatus::Retired => Some("retired".to_string()),
            _ => f.notes.clone(),
        };
        out.push(ContextFactInput {
            fact_id: id.clone(),
            text,
            verified: f.status == FactStatus::Verified,
            status_note,
            pinned: pinned.contains(&id),
            depends_on_facts: vec![],
            relevance_score: relevance,
            updated_at_ms: f
                .last_verified
                .map(|t| t.timestamp_millis().max(0) as u64)
                .unwrap_or(0),
        });
    }
    Ok(out)
}

/// CLI 便捷入口：与 `run_once` 同参，root 不存在时自动创建。
pub fn run_once_cli(
    root: &Path,
    input: &str,
    opts: &RunOptions,
    backend: &dyn ComputeBackend,
) -> std::result::Result<RunOutcome, RunError> {
    std::fs::create_dir_all(root).map_err(|e| RunError::Store(StoreError::Io(e)))?;
    run_once(root, input, opts, backend)
}

// ---------------------------------------------------------------------------
// H.9 信封出口：RunOutcome / RunError → 五态 ResponseEnvelope（docs/03 H.8+H.9）
// ---------------------------------------------------------------------------

/// 信封出口的主循环单趟：内部走 `run_once` 同一编排，产出统一 `ResponseEnvelope`——
/// 五态精确映射（补齐 `blocked` 生产方），**所有路径**返回前过 `guardrail_response`
/// 三护栏（摘要硬截断 / >inline_threshold_chars 强制落盘到 `<root>/artifacts` / toc 提取），
/// 落盘产物以 `step.observe`（channel=`artifact`，state_hash=sha256）留痕审计。
pub fn run_once_envelope(
    root: &Path,
    input: &str,
    opts: &RunOptions,
    backend: &dyn ComputeBackend,
) -> std::result::Result<ResponseEnvelope, RunError> {
    let t0 = Instant::now();
    std::fs::create_dir_all(root).map_err(|e| RunError::Store(StoreError::Io(e)))?;
    let artifact_dir = root.join("artifacts");
    let subject = format!("run-{}", Utc::now().timestamp_millis());
    let result = run_once_inner(root, input, opts, backend, &subject);

    let limits = EnvelopeLimits {
        max_duration_ms: opts.budget.max_wall_ms.unwrap_or(30_000),
        max_tokens: opts.budget.max_tokens.unwrap_or(4096),
        ..EnvelopeLimits::default()
    };
    let mut env = outcome_to_envelope(&subject, result, root);
    env.meta.duration_ms = t0.elapsed().as_millis() as u64;

    // 三护栏：所有路径统一过闸；护栏自身 IO 故障 → error 信封（可重试）
    match guardrail_response(&mut env, &limits, &artifact_dir) {
        Ok(true) => {
            record_artifact_audit(root, &subject, &env);
        }
        Ok(false) => {}
        Err(e) => {
            env.status = EnvelopeStatus::Error;
            env.summary = format!("护栏落盘失败: {e}");
            env.meta.error_code = Some("GUARDRAIL_IO".into());
            env.meta.retryable = true;
        }
    }
    Ok(env)
}

/// 落盘产物审计（复用既有 `step.observe` 标签）：channel=`artifact`、
/// state_hash=sha256、element_count=字符数。
fn record_artifact_audit(root: &Path, subject: &str, env: &ResponseEnvelope) {
    let Some(a) = env.artifacts.last() else {
        return;
    };
    if let Ok(mut sink) = TraceSink::open(root.join("trace.jsonl"), "run-envelope") {
        let _ = sink.append(
            subject,
            "step.observe",
            EventKind::StepObserve(StepObserveData {
                channel: "artifact".into(),
                state_hash: a.sha256.clone(),
                element_count: a.char_count.min(u32::MAX as usize) as u32,
                confidence: Confidence::High,
                cost: None,
            }),
        );
    }
}

/// 五态精确映射（docs/03 H.8）：Direct/Executed/Proposed/Compiled → `ok`；
/// Blocked/Rejected/P0ExceedsBudget → `blocked`（闸门类别入 `data.gate`）；Store → `error`。
fn outcome_to_envelope(
    request_id: &str,
    result: std::result::Result<RunOutcome, RunError>,
    root: &Path,
) -> ResponseEnvelope {
    let mut env = match result {
        Ok(RunOutcome::Direct {
            tool_id,
            result,
            api_calls,
            ..
        }) => {
            let mut e = ResponseEnvelope::new(
                request_id,
                EnvelopeStatus::Ok,
                &format!("direct {} ok={}", tool_id, result.ok),
            );
            e.data = json!({
                "path": "direct",
                "tool_id": tool_id,
                "api_calls": api_calls,
                "result": tool_result_json(&result),
            });
            e.meta.side_effects = true;
            e
        }
        Ok(RunOutcome::Compiled { context, .. }) => {
            let mut e = ResponseEnvelope::new(
                request_id,
                EnvelopeStatus::Ok,
                &format!("dry-run 编译完成（{} tokens）", context.estimated_tokens),
            );
            e.data = json!({
                "path": "compiled",
                "estimated_tokens": context.estimated_tokens,
                "included_fact_ids": context.included_fact_ids,
                "included_tool_ids": context.included_tool_ids,
                "dropped_report": {
                    "entries": context.dropped_report.entries.iter().map(|d| json!({
                        "layer": d.layer, "id": d.id, "reason": d.reason.as_str(),
                    })).collect::<Vec<_>>(),
                    "counts_by_layer": context.dropped_report.counts_by_layer,
                },
                "prompt_text": context.prompt_text,
            });
            e.meta.cost_tokens = context.estimated_tokens as u64;
            e
        }
        Ok(RunOutcome::Executed {
            tool_id,
            result,
            proposal_summary,
            api_calls,
            estimated_tokens,
            api_tokens,
            ..
        }) => {
            let mut e = ResponseEnvelope::new(
                request_id,
                EnvelopeStatus::Ok,
                &format!("executed {tool_id} ok={}", result.ok),
            );
            e.data = json!({
                "path": "executed",
                "tool_id": tool_id,
                "api_calls": api_calls,
                "estimated_tokens": estimated_tokens,
                "api_tokens": api_tokens,
                "proposal_summary": proposal_summary,
                "result": tool_result_json(&result),
            });
            e.meta.side_effects = true;
            e.meta.cost_tokens = cost_tokens(estimated_tokens, api_tokens);
            e
        }
        Ok(RunOutcome::Proposed {
            proposal_id,
            proposal_summary,
            api_calls,
            estimated_tokens,
            api_tokens,
            ..
        }) => {
            let mut e = ResponseEnvelope::new(
                request_id,
                EnvelopeStatus::Ok,
                &format!("proposed {proposal_id}（待人工审批）"),
            );
            e.data = json!({
                "path": "proposed",
                "proposal_id": proposal_id,
                "proposal_summary": proposal_summary,
                "api_calls": api_calls,
                "estimated_tokens": estimated_tokens,
                "api_tokens": api_tokens,
                "review_hint": format!("dendro-runtime review --root {}", root.display()),
            });
            // 未执行任何副作用：仅落库待审（H.5）
            e.meta.side_effects = false;
            e.meta.cost_tokens = cost_tokens(estimated_tokens, api_tokens);
            e
        }
        Ok(RunOutcome::Rejected {
            tool_id,
            reason,
            api_calls,
            estimated_tokens,
            api_tokens,
            ..
        }) => {
            let mut e = ResponseEnvelope::new(request_id, EnvelopeStatus::Blocked, &reason);
            e.data = json!({
                "path": "rejected",
                "gate": if reason.contains("未入本轮视野") {
                    "h7.out_of_vision"
                } else {
                    "h6.1.unknown_target"
                },
                "tool_id": tool_id,
                "reason": reason,
                "api_calls": api_calls,
                "estimated_tokens": estimated_tokens,
                "api_tokens": api_tokens,
            });
            e.meta.cost_tokens = cost_tokens(estimated_tokens, api_tokens);
            e
        }
        Ok(RunOutcome::Blocked {
            verdict,
            api_calls,
            estimated_tokens,
            api_tokens,
            ..
        }) => {
            let summary = format!("{verdict:?}");
            let mut e = ResponseEnvelope::new(request_id, EnvelopeStatus::Blocked, &summary);
            e.data = json!({
                "path": "blocked",
                "gate": gate_of(&verdict),
                "verdict": summary,
                "api_calls": api_calls,
                "estimated_tokens": estimated_tokens,
                "api_tokens": api_tokens,
            });
            e.meta.cost_tokens = cost_tokens(estimated_tokens, api_tokens);
            e
        }
        Err(RunError::P0ExceedsBudget { required, limit }) => {
            let mut e = ResponseEnvelope::new(
                request_id,
                EnvelopeStatus::Blocked,
                &format!("P0 编译预算不足: required={required} limit={limit}（未调用任何 API）"),
            );
            e.data = json!({
                "path": "blocked",
                "gate": "h7.p0_budget",
                "required": required,
                "limit": limit,
                "api_calls": 0,
            });
            e
        }
        Err(RunError::Store(e)) => {
            let mut env = ResponseEnvelope::new(
                request_id,
                EnvelopeStatus::Error,
                &format!("存储/IO 故障: {e}"),
            );
            env.data = json!({ "path": "error", "gate": "store" });
            env.meta.error_code = Some("STORE_ERROR".into());
            env.meta.retryable = true;
            env
        }
    };
    env.meta = EnvelopeMeta {
        side_effects: env.meta.side_effects,
        cost_tokens: env.meta.cost_tokens,
        error_code: env.meta.error_code.take(),
        retryable: env.meta.retryable,
        duration_ms: 0, // 由 run_once_envelope 统一填
    };
    env
}

/// cost_tokens 口径（docs/03 v2.15）：后端实回传为 **total_tokens**（输入+输出总和，
/// dashscope 适配器实测口径），与编译估算相加会重复计输入——**实耗优先**：
/// api_tokens > 0 时取实耗，否则取编译估算（Direct/Compiled/dry-run 场景）。
fn cost_tokens(estimated_tokens: usize, api_tokens: u64) -> u64 {
    if api_tokens > 0 {
        api_tokens
    } else {
        estimated_tokens as u64
    }
}

/// StepVerdict → 闸门类别（blocked 信封的 data.gate）。
fn gate_of(verdict: &StepVerdict) -> &'static str {
    match verdict {
        StepVerdict::OutputHallucinated(_) => "h3.hallucinated_premise",
        StepVerdict::Aborted(_) => "k1.abort",
        StepVerdict::BudgetBlocked(_) => "k3.budget",
        StepVerdict::InputInvalid(_) => "h3.input_invalid",
        StepVerdict::OutputInvalid(_) => "h3.output_invalid",
        StepVerdict::BackendFailed(_) => "backend.error",
        StepVerdict::Accepted => "none",
    }
}

fn tool_result_json(r: &ToolCallResult) -> Value {
    json!({
        "ok": r.ok,
        "output": r.output,
        "duration_ms": r.duration_ms,
        "observed_sha256": r.observed_sha256,
    })
}
