//! L4 算力适配层（docs/03 H.3）：无状态 `ComputeBackend` 接口 + 两个无外网验证后端。
//!
//! 纪律：不绑任何厂商 SDK、不内嵌 HTTP；云端 / 本地模型接入走 CLI 封装 + 子进程边界
//! （`SubprocessJsonBackend`）。后端无状态——连续性全部在 `WorkspaceSnapshot` 与对象库里，
//! 换后端不丢记忆（docs/00 §0 不变量 1）。

use std::fmt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dendro_proto::{CandidateProposal, WorkspaceSnapshot};

use crate::abort::AbortHandle;

/// 后端返回：候选提案 + 实际消耗计量。
#[derive(Debug, Clone, PartialEq)]
pub struct ComputeResponse {
    pub proposal: CandidateProposal,
    pub tokens_used: u64,
    pub duration_ms: u64,
    pub backend: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComputeError {
    /// K1 中止（执行前或执行中）。
    Aborted(String),
    /// 输出不是合法的 `CandidateProposal` 形状（结构 / 反序列化失败）。
    InvalidOutput(String),
    /// 后端自身失败（启动、超时、IO、非法 JSON）。
    BackendError(String),
}

impl fmt::Display for ComputeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ComputeError::Aborted(r) => write!(f, "后端被中止: {r}"),
            ComputeError::InvalidOutput(m) => write!(f, "后端输出非法: {m}"),
            ComputeError::BackendError(m) => write!(f, "后端失败: {m}"),
        }
    }
}

impl std::error::Error for ComputeError {}

/// 无状态算力接口：读结构化上下文（H.1）→ 产结构化候选提案（H.2）。
pub trait ComputeBackend {
    fn name(&self) -> &str;
    fn propose(
        &self,
        snapshot: &WorkspaceSnapshot,
        abort: &AbortHandle,
    ) -> Result<ComputeResponse, ComputeError>;

    /// H.3 协议 v2（docs/03 v2.15）：附带 H.7 编译产物 `prompt_text`（含核心工具签名、
    /// 候选工具段与 tool_call 输出契约所需的全部视野）。**默认实现忽略 prompt 转发
    /// `propose`**——既有后端（MockBackend 及任何旧 impl）零改动、行为不变。
    fn propose_compiled(
        &self,
        snapshot: &WorkspaceSnapshot,
        prompt_text: Option<&str>,
        abort: &AbortHandle,
    ) -> Result<ComputeResponse, ComputeError> {
        let _ = prompt_text;
        self.propose(snapshot, abort)
    }
}

// ---------- MockBackend ----------

/// 验证接口无关性用的确定性后端：固定响应、可配延迟（测 K1 中止）、调用计数（测前置闸门）。
/// 「非法输出」场景由调用方直接构造非法 `CandidateProposal`（validate 在编排器执行）。
pub struct MockBackend {
    name: String,
    response: CandidateProposal,
    tokens_used: u64,
    delay: Duration,
    calls: Arc<AtomicU64>,
}

impl MockBackend {
    pub fn new(name: &str, response: CandidateProposal) -> Self {
        Self {
            name: name.to_string(),
            response,
            tokens_used: 100,
            delay: Duration::ZERO,
            calls: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn with_tokens(mut self, tokens: u64) -> Self {
        self.tokens_used = tokens;
        self
    }

    pub fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    /// 实际被调用次数（前置闸门拦截时必须为 0）。
    pub fn calls(&self) -> u64 {
        self.calls.load(Ordering::SeqCst)
    }
}

impl ComputeBackend for MockBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn propose(
        &self,
        _snapshot: &WorkspaceSnapshot,
        abort: &AbortHandle,
    ) -> Result<ComputeResponse, ComputeError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Err(aborted) = abort.check() {
            return Err(ComputeError::Aborted(aborted.reason));
        }
        let t0 = Instant::now();
        // 延迟分片睡眠，其间检测 K1 中止
        let mut remaining = self.delay;
        while remaining > Duration::ZERO {
            if let Err(aborted) = abort.check() {
                return Err(ComputeError::Aborted(aborted.reason));
            }
            let step = remaining.min(Duration::from_millis(5));
            std::thread::sleep(step);
            remaining = remaining.saturating_sub(step);
        }
        Ok(ComputeResponse {
            proposal: self.response.clone(),
            tokens_used: self.tokens_used,
            duration_ms: t0.elapsed().as_millis() as u64,
            backend: self.name.clone(),
        })
    }
}

// ---------- SubprocessJsonBackend ----------

/// 子进程 JSON 后端（最小可用骨架）：stdin 喂 `WorkspaceSnapshot` JSON，
/// stdout 收 `{"proposal": …, "tokens_used": n}` 包装或裸 `CandidateProposal`。
///
/// 不经 shell；程序与参数由调用方显式给定（等价白名单授权）；受 K1 中止与超时管控，
/// 轮询 5 ms、中止 / 超时立即 kill + wait。热插拔任何 CLI 封装的云端或本地模型即用此边界。
pub struct SubprocessJsonBackend {
    name: String,
    program: String,
    args: Vec<String>,
    timeout: Duration,
}

impl SubprocessJsonBackend {
    pub fn new(name: &str, program: &str, args: Vec<String>) -> Self {
        Self {
            name: name.to_string(),
            program: program.to_string(),
            args,
            timeout: Duration::from_secs(30),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl ComputeBackend for SubprocessJsonBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn propose(
        &self,
        snapshot: &WorkspaceSnapshot,
        abort: &AbortHandle,
    ) -> Result<ComputeResponse, ComputeError> {
        self.propose_compiled(snapshot, None, abort)
    }

    /// stdin 协议 v2：统一发送信封 `{"snapshot": …, "prompt_text": …}`（无编译产物时
    /// `prompt_text` 为 null）；脚本侧兼容旧裸快照格式（无 `snapshot` 键即旧协议）。
    fn propose_compiled(
        &self,
        snapshot: &WorkspaceSnapshot,
        prompt_text: Option<&str>,
        abort: &AbortHandle,
    ) -> Result<ComputeResponse, ComputeError> {
        if let Err(aborted) = abort.check() {
            return Err(ComputeError::Aborted(aborted.reason));
        }
        let t0 = Instant::now();
        let envelope = serde_json::json!({
            "snapshot": snapshot,
            "prompt_text": prompt_text,
        });
        let input = serde_json::to_vec(&envelope)
            .map_err(|e| ComputeError::BackendError(format!("快照序列化失败: {e}")))?;

        let out_path = std::env::temp_dir().join(format!(
            "dendro-compute-{}-{:?}.out",
            std::process::id(),
            Instant::now()
        ));
        let result = self.run_child(&input, &out_path, abort);
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(out_path.with_extension("err"));
        let stdout = result?;

        // 解析：包装对象 {proposal, tokens_used} 或裸 CandidateProposal
        let value: serde_json::Value = serde_json::from_str(&stdout).map_err(|e| {
            ComputeError::BackendError(format!("输出不是合法 JSON: {e}（前 80 字符已截断丢弃）"))
        })?;
        let (proposal_value, tokens_used) = match value.get("proposal") {
            Some(p) => {
                let tokens = value
                    .get("tokens_used")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                (p.clone(), tokens)
            }
            None => (value, 0),
        };
        let proposal: CandidateProposal = serde_json::from_value(proposal_value)
            .map_err(|e| ComputeError::InvalidOutput(format!("CandidateProposal 形状非法: {e}")))?;

        Ok(ComputeResponse {
            proposal,
            tokens_used,
            duration_ms: t0.elapsed().as_millis() as u64,
            backend: self.name.clone(),
        })
    }
}

impl SubprocessJsonBackend {
    fn run_child(
        &self,
        input: &[u8],
        out_path: &Path,
        abort: &AbortHandle,
    ) -> Result<String, ComputeError> {
        use std::io::Write;

        let out_file = std::fs::File::create(out_path)
            .map_err(|e| ComputeError::BackendError(format!("创建输出文件失败: {e}")))?;
        let err_file = std::fs::File::create(out_path.with_extension("err"))
            .map_err(|e| ComputeError::BackendError(format!("创建错误文件失败: {e}")))?;
        let mut child = Command::new(&self.program)
            .args(&self.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::from(out_file))
            .stderr(Stdio::from(err_file))
            .spawn()
            .map_err(|e| ComputeError::BackendError(format!("启动 {} 失败: {e}", self.program)))?;

        // 喂入快照；写失败通常意味着子进程已退出，交给状态检查处理
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(input);
            let _ = stdin.flush();
        }

        let deadline = Instant::now() + self.timeout;
        loop {
            if let Err(aborted) = abort.check() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ComputeError::Aborted(format!(
                    "{}（子进程已终止）",
                    aborted.reason
                )));
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        return Err(ComputeError::BackendError(format!(
                            "{} 退出码 {:?}",
                            self.program,
                            status.code()
                        )));
                    }
                    break;
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(ComputeError::BackendError(format!(
                            "{} 超时（{} s），已终止",
                            self.program,
                            self.timeout.as_secs()
                        )));
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => {
                    return Err(ComputeError::BackendError(format!(
                        "等待 {} 失败: {e}",
                        self.program
                    )))
                }
            }
        }
        std::fs::read_to_string(out_path)
            .map_err(|e| ComputeError::BackendError(format!("读取输出失败: {e}")))
    }
}
