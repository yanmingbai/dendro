//! 探针执行器（docs/03 E.1 探针的运行体）：纯标准库、确定性、永不 panic。
//!
//! 支持的探针 kind 与 spec / parse 约定（docs/03 G 同款「只读或安全动作族」纪律）：
//!
//! | kind | spec | parse | 判定 |
//! |---|---|---|---|
//! | `file_exists` | 路径 | — | 路径存在 → Passed |
//! | `file_contains` | 路径 | 期望子串 | 文件内容包含子串 → Passed |
//! | `cmd_exit_zero` | 命令行（空白分隔，无 shell 展开） | — | 退出码 0 → Passed |
//! | `cmd_stdout_contains` | 命令行 | 期望子串 | 退出码 0 且 stdout 含子串 → Passed |
//! | `env_equals` | 环境变量名 | 期望值 | 变量值等于期望 → Passed |
//!
//! 命令探针必须命中白名单（按程序名精确匹配）；命令不经 shell，杜绝注入。
//! 超时与一切执行失败都返回显式 `ProbeOutcome`，不 panic。

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use dendro_proto::Probe;
use sha2::{Digest, Sha256};

use crate::abort::AbortHandle;

/// 观察摘要的截断长度（trace 只存哈希，摘要仅用于人类可读输出）。
const SUMMARY_MAX_CHARS: usize = 80;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeVerdict {
    Passed,
    Failed { reason: String },
    Error { message: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeOutcome {
    pub verdict: ProbeVerdict,
    pub duration_ms: u64,
    /// 实际观测内容的 sha256（敏感值只存哈希，宪法 A3/A9）。
    pub observed_sha256: String,
    /// 截断 + 去换行的观测摘要。
    pub observed_summary: String,
}

impl ProbeOutcome {
    pub fn passed(&self) -> bool {
        self.verdict == ProbeVerdict::Passed
    }

    /// Failed 的 reason / Error 的 message，统一取值。
    pub fn detail(&self) -> Option<&str> {
        match &self.verdict {
            ProbeVerdict::Passed => None,
            ProbeVerdict::Failed { reason } => Some(reason),
            ProbeVerdict::Error { message } => Some(message),
        }
    }
}

pub struct ProbeRunner {
    whitelist: Vec<String>,
    default_timeout: Duration,
}

impl ProbeRunner {
    pub fn new(whitelist: Vec<String>) -> Self {
        Self {
            whitelist,
            default_timeout: Duration::from_millis(5000),
        }
    }

    pub fn whitelist(&self) -> &[String] {
        &self.whitelist
    }

    /// 执行探针（兼容入口，等价于挂一个永不触发的中止句柄）。
    pub fn run(&self, probe: &Probe) -> ProbeOutcome {
        self.run_with_abort(probe, &AbortHandle::new())
    }

    /// 执行探针；任何异常都以 `ProbeVerdict::Error` 返回。
    /// K1：执行前已中止 → 显式 Error；子进程等待中被中止 → 立即 kill 并 Error（docs/03 I.2）。
    pub fn run_with_abort(&self, probe: &Probe, abort: &AbortHandle) -> ProbeOutcome {
        let t0 = Instant::now();
        if let Err(aborted) = abort.check() {
            return ProbeOutcome {
                verdict: ProbeVerdict::Error {
                    message: format!("探针未执行，{aborted}"),
                },
                duration_ms: t0.elapsed().as_millis() as u64,
                observed_sha256: sha256_hex(""),
                observed_summary: String::new(),
            };
        }
        let (verdict, observed) = match probe.kind.as_str() {
            "file_exists" => self.file_exists(&probe.spec),
            "file_contains" => self.file_contains(&probe.spec, probe.parse.as_deref()),
            "cmd_exit_zero" => self.cmd(probe, false, abort),
            "cmd_stdout_contains" => self.cmd(probe, true, abort),
            "env_equals" => self.env_equals(&probe.spec, probe.parse.as_deref()),
            other => (
                ProbeVerdict::Error {
                    message: format!("不支持的探针 kind: {other}"),
                },
                String::new(),
            ),
        };
        ProbeOutcome {
            verdict,
            duration_ms: t0.elapsed().as_millis() as u64,
            observed_sha256: sha256_hex(&observed),
            observed_summary: summarize(&observed),
        }
    }

    fn file_exists(&self, spec: &str) -> (ProbeVerdict, String) {
        if spec.trim().is_empty() {
            return missing_spec();
        }
        let observed = if Path::new(spec).exists() {
            "exists"
        } else {
            "missing"
        };
        (
            if observed == "exists" {
                ProbeVerdict::Passed
            } else {
                ProbeVerdict::Failed {
                    reason: format!("路径不存在: {spec}"),
                }
            },
            format!("{observed}: {spec}"),
        )
    }

    fn file_contains(&self, spec: &str, parse: Option<&str>) -> (ProbeVerdict, String) {
        if spec.trim().is_empty() {
            return missing_spec();
        }
        let Some(expected) = parse else {
            return missing_parse("期望子串");
        };
        match std::fs::read_to_string(spec) {
            Ok(content) => {
                let hit = content.contains(expected);
                (
                    if hit {
                        ProbeVerdict::Passed
                    } else {
                        ProbeVerdict::Failed {
                            reason: format!("{spec} 不包含期望子串"),
                        }
                    },
                    format!("contains={hit}: {spec}"),
                )
            }
            Err(e) => (
                ProbeVerdict::Failed {
                    reason: format!("读取 {spec} 失败: {e}"),
                },
                format!("unreadable: {spec}"),
            ),
        }
    }

    fn env_equals(&self, spec: &str, parse: Option<&str>) -> (ProbeVerdict, String) {
        if spec.trim().is_empty() {
            return missing_spec();
        }
        let Some(expected) = parse else {
            return missing_parse("期望值");
        };
        match std::env::var(spec) {
            Ok(actual) => {
                let hit = actual == expected;
                (
                    if hit {
                        ProbeVerdict::Passed
                    } else {
                        ProbeVerdict::Failed {
                            reason: format!("环境变量 {spec} 值不等于期望"),
                        }
                    },
                    // 变量值可能敏感：观测串只记等值判定，不记原文
                    format!("equals={hit}: {spec}"),
                )
            }
            Err(_) => (
                ProbeVerdict::Failed {
                    reason: format!("环境变量 {spec} 未设置"),
                },
                format!("unset: {spec}"),
            ),
        }
    }

    fn cmd(
        &self,
        probe: &Probe,
        check_stdout: bool,
        abort: &AbortHandle,
    ) -> (ProbeVerdict, String) {
        let mut parts = probe.spec.split_whitespace();
        let Some(program) = parts.next() else {
            return missing_spec();
        };
        if !self.whitelist.iter().any(|w| w == program) {
            return (
                ProbeVerdict::Error {
                    message: format!("命令 {program} 不在白名单（docs/03 G 安全动作族），拒绝执行"),
                },
                String::new(),
            );
        }
        if check_stdout && probe.parse.is_none() {
            return missing_parse("期望子串");
        }

        // 输出经临时文件收集：避免管道缓冲死锁，且超时后可安全 kill。
        let out_path = std::env::temp_dir().join(format!(
            "dendro-probe-{}-{:?}.out",
            std::process::id(),
            Instant::now()
        ));
        let result = self.cmd_inner(
            program,
            parts.collect(),
            &out_path,
            probe,
            check_stdout,
            abort,
        );
        let _ = std::fs::remove_file(&out_path);
        result
    }

    fn cmd_inner(
        &self,
        program: &str,
        args: Vec<&str>,
        out_path: &Path,
        probe: &Probe,
        check_stdout: bool,
        abort: &AbortHandle,
    ) -> (ProbeVerdict, String) {
        let out_file = match File::create(out_path) {
            Ok(f) => f,
            Err(e) => {
                return (
                    ProbeVerdict::Error {
                        message: format!("创建探针输出文件失败: {e}"),
                    },
                    String::new(),
                )
            }
        };
        let err_file = match File::create(out_path.with_extension("err")) {
            Ok(f) => f,
            Err(e) => {
                return (
                    ProbeVerdict::Error {
                        message: format!("创建探针错误文件失败: {e}"),
                    },
                    String::new(),
                )
            }
        };
        let mut child = match Command::new(program)
            .args(&args)
            .stdout(Stdio::from(out_file))
            .stderr(Stdio::from(err_file))
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                let _ = std::fs::remove_file(out_path.with_extension("err"));
                return (
                    ProbeVerdict::Error {
                        message: format!("启动 {program} 失败: {e}"),
                    },
                    String::new(),
                );
            }
        };

        let timeout = probe
            .timeout_ms
            .map(Duration::from_millis)
            .unwrap_or(self.default_timeout);
        let deadline = Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => {
                    // K1：轮询中检测中止信号，立即 kill + wait（无僵尸残留）
                    if let Err(aborted) = abort.check() {
                        let _ = child.kill();
                        let _ = child.wait();
                        break Err(format!(
                            "探针被中止，子进程已终止（{aborted}）: {}",
                            probe.spec
                        ));
                    }
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        break Err(format!(
                            "命令超时（{} ms），已终止: {}",
                            timeout.as_millis(),
                            probe.spec
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => break Err(format!("等待 {program} 失败: {e}")),
            }
        };
        let _ = std::fs::remove_file(out_path.with_extension("err"));

        let status = match status {
            Ok(s) => s,
            Err(message) => {
                return (ProbeVerdict::Error { message }, String::new());
            }
        };

        let mut stdout = String::new();
        if let Ok(mut f) = File::open(out_path) {
            let _ = f.read_to_string(&mut stdout);
        }

        if !status.success() {
            return (
                ProbeVerdict::Failed {
                    reason: format!(
                        "退出码 {}: {}",
                        status
                            .code()
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| "signal".into()),
                        probe.spec
                    ),
                },
                format!("exit={:?}: {}", status.code(), probe.spec),
            );
        }
        if check_stdout {
            let expected = probe.parse.as_deref().unwrap_or("");
            let hit = stdout.contains(expected);
            return (
                if hit {
                    ProbeVerdict::Passed
                } else {
                    ProbeVerdict::Failed {
                        reason: format!("stdout 不包含期望子串: {}", probe.spec),
                    }
                },
                // stdout 原文不进观测串（可能含敏感值），只记判定与哈希口径
                format!("exit=0, stdout_contains={hit}: {}", probe.spec),
            );
        }
        (ProbeVerdict::Passed, format!("exit=0: {}", probe.spec))
    }
}

fn missing_spec() -> (ProbeVerdict, String) {
    (
        ProbeVerdict::Error {
            message: "probe.spec 为空".into(),
        },
        String::new(),
    )
}

fn missing_parse(what: &str) -> (ProbeVerdict, String) {
    (
        ProbeVerdict::Error {
            message: format!("probe.parse 缺少{what}"),
        },
        String::new(),
    )
}

pub fn sha256_hex(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn summarize(observed: &str) -> String {
    let flat: String = observed
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = flat.trim();
    if trimmed.chars().count() <= SUMMARY_MAX_CHARS {
        trimmed.to_string()
    } else {
        let cut: String = trimmed.chars().take(SUMMARY_MAX_CHARS).collect();
        format!("{cut}…")
    }
}
