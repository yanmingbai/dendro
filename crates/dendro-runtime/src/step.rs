//! 工作空间编排器（docs/03 H.3）：单步闭环
//! `WorkspaceSnapshot` → K1/K3 前置闸门 → 输入契约校验 → `ComputeBackend` →
//! 预算记账 → 输出硬校验（含幻觉前提拦截）→ trace 留痕。
//!
//! 判据全部确定性，模型输出零信任；trace 只复用现有标签
//! （成功 → `idea.logged`；拦截 / 拒绝 → `error`，class 口径见 docs/03 H.3 第 6 条）。

use std::path::Path;
use std::path::PathBuf;

use dendro_proto::EventKind;
use dendro_proto::{Blame, ErrorData, FailureClass, IdeaLoggedData, WorkspaceSnapshot};
use dendro_store::{Result, TraceStore};

use crate::abort::AbortHandle;
use crate::budget::{BudgetGuard, BudgetSnapshot, BudgetUsage};
use crate::compute::{ComputeBackend, ComputeError, ComputeResponse};
use crate::context::ContextAllowlist;
use crate::trace_sink::TraceSink;

/// 单步裁决。`error_class` 与 docs/03 H.3 的 trace class 口径一一对应。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepVerdict {
    Accepted,
    /// K1：前置或执行中中止。
    Aborted(String),
    /// K3：前置预检耗尽，或调用后记账触顶（不透支）。
    BudgetBlocked(String),
    /// 输入快照契约违例。
    InputInvalid(String),
    /// 后端自身失败（启动 / 超时 / IO / 非法 JSON）。
    BackendFailed(String),
    /// 输出 `CandidateProposal::validate()` 违例（含凭据、缺槽位非低置信）。
    OutputInvalid(String),
    /// 幻觉前提：`premise_ids` 引用了 `grounded_facts` 之外的 id。
    OutputHallucinated(String),
}

impl StepVerdict {
    pub fn accepted(&self) -> bool {
        matches!(self, StepVerdict::Accepted)
    }

    pub fn error_class(&self) -> Option<&'static str> {
        match self {
            StepVerdict::Accepted => None,
            StepVerdict::Aborted(_) => Some("aborted"),
            StepVerdict::BudgetBlocked(_) => Some("budget.exceeded"),
            StepVerdict::InputInvalid(_) => Some("contract.invalid"),
            StepVerdict::BackendFailed(_) => Some("backend.error"),
            StepVerdict::OutputInvalid(_) => Some("output.invalid"),
            StepVerdict::OutputHallucinated(_) => Some("output.hallucinated_premise"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct StepReport {
    pub verdict: StepVerdict,
    /// 仅 Accepted 时携带（被拒绝的输出不入报告，防止下游误用）。
    pub response: Option<ComputeResponse>,
    pub trace_event_ids: Vec<String>,
    pub budget: BudgetSnapshot,
}

pub struct ReasoningStep {
    sink: TraceSink,
    budget: BudgetGuard,
    abort: AbortHandle,
}

impl ReasoningStep {
    pub fn open(
        trace_path: impl Into<PathBuf>,
        abort: AbortHandle,
        budget: BudgetGuard,
    ) -> Result<Self> {
        Ok(Self {
            sink: TraceSink::open(trace_path, "reasoning-step")?,
            budget,
            abort,
        })
    }

    pub fn trace(&self) -> &TraceStore {
        self.sink.trace()
    }

    pub fn trace_path(&self) -> &Path {
        self.sink.path()
    }

    pub fn budget(&self) -> &BudgetGuard {
        &self.budget
    }

    pub fn abort(&self) -> &AbortHandle {
        &self.abort
    }

    /// 单步闭环；`Err` 仅表示存储层故障，闸门拦截 / 输出拒绝都走 `StepReport.verdict`。
    pub fn run(
        &mut self,
        snapshot: &WorkspaceSnapshot,
        backend: &dyn ComputeBackend,
    ) -> Result<StepReport> {
        self.run_with_vision(snapshot, backend, None)
    }

    /// 带本轮视野（H.7 `CompiledContext::allowlist()`）的单步闭环：
    /// 幻觉闸门在 `grounded_facts` 之外**再收紧一层**——未入本轮视野的前提同样拒为
    /// `OutputHallucinated`（偷渡前提 = 快照里有、但本轮编译未入选，docs/03 H.3+H.7）。
    pub fn run_with_vision(
        &mut self,
        snapshot: &WorkspaceSnapshot,
        backend: &dyn ComputeBackend,
        vision: Option<&ContextAllowlist>,
    ) -> Result<StepReport> {
        self.run_with_prompt(snapshot, backend, vision, None)
    }

    /// H.3 协议 v2：额外携带 H.7 编译产物 `prompt_text` 传给后端
    /// （`propose_compiled`；旧后端经默认实现忽略之，行为不变）。
    pub fn run_with_prompt(
        &mut self,
        snapshot: &WorkspaceSnapshot,
        backend: &dyn ComputeBackend,
        vision: Option<&ContextAllowlist>,
        prompt_text: Option<&str>,
    ) -> Result<StepReport> {
        let subject = snapshot.trace_id.clone();
        let mut trace_event_ids = Vec::new();

        // 1) K1 前置闸门：绝不触发后端调用
        if let Err(aborted) = self.abort.check() {
            let id = self.record_error(
                &subject,
                "aborted",
                &format!("K1 中止（后端未调用）: {}", aborted.reason),
                Blame::Human,
                FailureClass::HumanWait,
            )?;
            trace_event_ids.push(id);
            return Ok(self.report(StepVerdict::Aborted(aborted.reason), None, trace_event_ids));
        }

        // 1') K3 零成本预检
        if let Err(ex) = self.budget.precheck() {
            let id = self.record_error(
                &subject,
                "budget.exceeded",
                &format!("{ex}（后端未调用）"),
                Blame::Env,
                FailureClass::CommandEnvError,
            )?;
            trace_event_ids.push(id);
            return Ok(self.report(
                StepVerdict::BudgetBlocked(ex.to_string()),
                None,
                trace_event_ids,
            ));
        }

        // 2) 输入契约校验
        let violations = snapshot.validate();
        if !violations.is_empty() {
            let detail = join_violations(&violations);
            let id = self.record_error(
                &subject,
                "contract.invalid",
                &format!("快照契约违例: {detail}"),
                Blame::Step,
                FailureClass::ModelMisunderstanding,
            )?;
            trace_event_ids.push(id);
            return Ok(self.report(StepVerdict::InputInvalid(detail), None, trace_event_ids));
        }

        // 3) 算力调用
        let response = match backend.propose_compiled(snapshot, prompt_text, &self.abort) {
            Ok(r) => r,
            Err(ComputeError::Aborted(reason)) => {
                let id = self.record_error(
                    &subject,
                    "aborted",
                    &format!("K1 中止（执行中，后端 {}）: {reason}", backend.name()),
                    Blame::Human,
                    FailureClass::HumanWait,
                )?;
                trace_event_ids.push(id);
                return Ok(self.report(StepVerdict::Aborted(reason), None, trace_event_ids));
            }
            Err(ComputeError::BackendError(message)) => {
                let id = self.record_error(
                    &subject,
                    "backend.error",
                    &format!("后端 {}: {message}", backend.name()),
                    Blame::Env,
                    FailureClass::CommandEnvError,
                )?;
                trace_event_ids.push(id);
                return Ok(self.report(StepVerdict::BackendFailed(message), None, trace_event_ids));
            }
            Err(ComputeError::InvalidOutput(message)) => {
                let id = self.record_error(
                    &subject,
                    "output.invalid",
                    &format!("后端 {}: {message}", backend.name()),
                    Blame::Step,
                    FailureClass::ModelMisunderstanding,
                )?;
                trace_event_ids.push(id);
                return Ok(self.report(StepVerdict::OutputInvalid(message), None, trace_event_ids));
            }
        };

        // 4) K3 记账：按实际消耗，全有或全无；触顶 → 拒绝且不透支
        if let Err(ex) = self.budget.consume(BudgetUsage {
            steps: 1,
            calls: 1,
            tokens: response.tokens_used,
            wall_ms: response.duration_ms,
        }) {
            let id = self.record_error(
                &subject,
                "budget.exceeded",
                &format!(
                    "{ex}；后端 {} 实际消耗 tokens={} duration_ms={}（拒绝记账，不透支）",
                    response.backend, response.tokens_used, response.duration_ms
                ),
                Blame::Env,
                FailureClass::CommandEnvError,
            )?;
            trace_event_ids.push(id);
            return Ok(self.report(
                StepVerdict::BudgetBlocked(ex.to_string()),
                None,
                trace_event_ids,
            ));
        }

        // 5) 输出硬校验（不信模型）
        let violations = response.proposal.validate();
        if !violations.is_empty() {
            let detail = join_violations(&violations);
            let id = self.record_error(
                &subject,
                "output.invalid",
                &format!("后端 {} 输出契约违例: {detail}", response.backend),
                Blame::Step,
                FailureClass::ModelMisunderstanding,
            )?;
            trace_event_ids.push(id);
            return Ok(self.report(StepVerdict::OutputInvalid(detail), None, trace_event_ids));
        }
        let out_of_grounded: Vec<&String> = response
            .proposal
            .premise_ids
            .iter()
            .filter(|p| !snapshot.grounded_facts.contains(p))
            .collect();
        let out_of_vision: Vec<&String> = match vision {
            Some(v) => response
                .proposal
                .premise_ids
                .iter()
                .filter(|p| !v.contains_fact(p))
                .collect(),
            None => vec![],
        };
        if !out_of_grounded.is_empty() || !out_of_vision.is_empty() {
            let detail = match (out_of_grounded.is_empty(), out_of_vision.is_empty()) {
                (false, true) => format!(
                    "premise_ids 引用了 grounded_facts 之外的前提: {out_of_grounded:?}（幻觉前提拦截，docs/03 H.3）"
                ),
                (true, false) => format!(
                    "premise_ids 引用了未入本轮视野的前提: {out_of_vision:?}（H.7 编译白名单拦截，docs/03 H.3+H.7）"
                ),
                _ => format!(
                    "premise_ids 引用了 grounded_facts 之外的前提: {out_of_grounded:?}；且未入本轮视野: {out_of_vision:?}（幻觉前提拦截，docs/03 H.3+H.7）"
                ),
            };
            let id = self.record_error(
                &subject,
                "output.hallucinated_premise",
                &format!("后端 {} {detail}", response.backend),
                Blame::Step,
                FailureClass::ModelMisunderstanding,
            )?;
            trace_event_ids.push(id);
            return Ok(self.report(
                StepVerdict::OutputHallucinated(detail),
                None,
                trace_event_ids,
            ));
        }

        // 6) 成功留痕：idea.logged（只带计量与摘要，不落原始敏感文本）
        let id = self.sink.append(
            &subject,
            "idea.logged",
            EventKind::IdeaLogged(IdeaLoggedData {
                content_redacted: format!(
                    "backend={} tokens_used={} duration_ms={} verdict=accepted | {}",
                    response.backend,
                    response.tokens_used,
                    response.duration_ms,
                    response.proposal.proposal_summary
                ),
                step_id: Some(subject.clone()),
                friction_ref: None,
            }),
        )?;
        trace_event_ids.push(id);
        Ok(self.report(StepVerdict::Accepted, Some(response), trace_event_ids))
    }

    fn report(
        &self,
        verdict: StepVerdict,
        response: Option<ComputeResponse>,
        trace_event_ids: Vec<String>,
    ) -> StepReport {
        StepReport {
            verdict,
            response,
            trace_event_ids,
            budget: self.budget.snapshot(),
        }
    }

    fn record_error(
        &mut self,
        subject: &str,
        class: &str,
        message: &str,
        blame: Blame,
        failure_class: FailureClass,
    ) -> Result<String> {
        self.sink.append(
            subject,
            "error",
            EventKind::Error(ErrorData {
                class: class.to_string(),
                message: message.to_string(),
                blame,
                failure_class,
                loss_est_ms: 0,
                loss_est_tokens: 0,
            }),
        )
    }
}

fn join_violations(violations: &[dendro_proto::Violation]) -> String {
    violations
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("; ")
}
