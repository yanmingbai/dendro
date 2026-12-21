//! K1 中止原语（docs/02 K1、docs/03 I.2）：轻量、线程安全的协作式中止。
//!
//! 首个 `abort(reason)` 的原因不可被覆盖；trace 复用 `error` 事件
//! （class=`aborted`），不新造标签。

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use dendro_proto::{Blame, ErrorData, FailureClass};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Aborted {
    pub reason: String,
}

impl fmt::Display for Aborted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "K1 已中止: {}", self.reason)
    }
}

impl std::error::Error for Aborted {}

#[derive(Clone)]
pub struct AbortHandle {
    flag: Arc<AtomicBool>,
    reason: Arc<Mutex<Option<String>>>,
}

impl AbortHandle {
    pub fn new() -> Self {
        Self {
            flag: Arc::new(AtomicBool::new(false)),
            reason: Arc::new(Mutex::new(None)),
        }
    }

    /// 触发中止；首个原因生效，后续调用不覆盖。
    pub fn abort(&self, reason: &str) {
        let mut slot = self.reason.lock().expect("abort reason 锁中毒");
        if slot.is_none() {
            *slot = Some(reason.to_string());
        }
        self.flag.store(true, Ordering::SeqCst);
    }

    pub fn is_aborted(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    pub fn reason(&self) -> Option<String> {
        self.reason.lock().expect("abort reason 锁中毒").clone()
    }

    /// 检查点：已中止 → `Err(Aborted)`。
    pub fn check(&self) -> Result<(), Aborted> {
        if self.is_aborted() {
            Err(Aborted {
                reason: self.reason().unwrap_or_else(|| "未注明原因".into()),
            })
        } else {
            Ok(())
        }
    }

    /// 中止拦截的 trace 摘要（复用 `error` 标签，docs/03 I.2）。
    pub fn aborted_error_data(reason: &str) -> ErrorData {
        ErrorData {
            class: "aborted".into(),
            message: format!("K1 中止: {reason}"),
            blame: Blame::Human,
            failure_class: FailureClass::HumanWait,
            loss_est_ms: 0,
            loss_est_tokens: 0,
        }
    }
}

impl Default for AbortHandle {
    fn default() -> Self {
        Self::new()
    }
}
