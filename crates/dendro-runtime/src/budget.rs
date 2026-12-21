//! K3 预算计数器（docs/02 K3、docs/03 I.1）：确定性、不可绕过、超限即拦截并上报。
//!
//! 口径：
//! - `consume` 全有或全无：任一维度将超限 → `BudgetExceeded`，状态不变，不得静默透支。
//! - 墙钟维度经 `sync_wall()` 折叠真实流逝时间：时间不可拒绝，只能记录后由
//!   `is_exhausted()` 拦截下一次执行。
//! - trace 复用 `error` 事件（class=`budget.exceeded`），不新造标签。

use std::fmt;
use std::time::Instant;

use dendro_proto::{Blame, ErrorData, FailureClass};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetDimension {
    Steps,
    WallMs,
    Tokens,
    Calls,
}

impl BudgetDimension {
    pub fn as_str(self) -> &'static str {
        match self {
            BudgetDimension::Steps => "steps",
            BudgetDimension::WallMs => "wall_ms",
            BudgetDimension::Tokens => "tokens",
            BudgetDimension::Calls => "calls",
        }
    }
}

impl fmt::Display for BudgetDimension {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 触顶拒绝：带维度 / 限额 / 触发时的投影值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetExceeded {
    pub dimension: BudgetDimension,
    pub limit: u64,
    pub current: u64,
}

impl fmt::Display for BudgetExceeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "K3 预算触顶: {} 限额 {}，本次将达到 {}",
            self.dimension, self.limit, self.current
        )
    }
}

impl std::error::Error for BudgetExceeded {}

/// 硬上限；`None` = 该维度不限。A 层数值（10 分钟 / 50k token，docs/05）由调用方注入。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BudgetLimits {
    pub max_steps: Option<u64>,
    pub max_wall_ms: Option<u64>,
    pub max_tokens: Option<u64>,
    pub max_calls: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BudgetUsage {
    pub steps: u64,
    pub wall_ms: u64,
    pub tokens: u64,
    pub calls: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BudgetRemaining {
    pub steps: Option<u64>,
    pub wall_ms: Option<u64>,
    pub tokens: Option<u64>,
    pub calls: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetSnapshot {
    pub usage: BudgetUsage,
    pub limits: BudgetLimits,
    pub remaining: BudgetRemaining,
}

pub struct BudgetGuard {
    limits: BudgetLimits,
    usage: BudgetUsage,
    last_tick: Instant,
}

impl BudgetGuard {
    pub fn new(limits: BudgetLimits) -> Self {
        Self {
            limits,
            usage: BudgetUsage::default(),
            last_tick: Instant::now(),
        }
    }

    pub fn limits(&self) -> &BudgetLimits {
        &self.limits
    }

    pub fn usage(&self) -> &BudgetUsage {
        &self.usage
    }

    /// 把上次同步以来的真实墙钟流逝折叠进 `usage.wall_ms`。
    pub fn sync_wall(&mut self) {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_tick).as_millis() as u64;
        self.last_tick = now;
        self.usage.wall_ms = self.usage.wall_ms.saturating_add(elapsed);
    }

    /// 全有或全无消耗：任一维度将超限即拒绝且状态不变（docs/03 I.1）。
    pub fn consume(&mut self, delta: BudgetUsage) -> Result<BudgetSnapshot, BudgetExceeded> {
        self.sync_wall();
        // 判定顺序固定：steps → wall_ms → tokens → calls
        let projected = [
            (
                BudgetDimension::Steps,
                self.limits.max_steps,
                self.usage.steps,
                delta.steps,
            ),
            (
                BudgetDimension::WallMs,
                self.limits.max_wall_ms,
                self.usage.wall_ms,
                delta.wall_ms,
            ),
            (
                BudgetDimension::Tokens,
                self.limits.max_tokens,
                self.usage.tokens,
                delta.tokens,
            ),
            (
                BudgetDimension::Calls,
                self.limits.max_calls,
                self.usage.calls,
                delta.calls,
            ),
        ];
        for (dimension, limit, used, d) in projected {
            if let Some(limit) = limit {
                let current = used.saturating_add(d);
                if current > limit {
                    return Err(BudgetExceeded {
                        dimension,
                        limit,
                        current,
                    });
                }
            }
        }
        self.usage.steps = self.usage.steps.saturating_add(delta.steps);
        self.usage.wall_ms = self.usage.wall_ms.saturating_add(delta.wall_ms);
        self.usage.tokens = self.usage.tokens.saturating_add(delta.tokens);
        self.usage.calls = self.usage.calls.saturating_add(delta.calls);
        Ok(self.snapshot())
    }

    pub fn snapshot(&self) -> BudgetSnapshot {
        BudgetSnapshot {
            usage: self.usage,
            limits: self.limits,
            remaining: self.remaining(),
        }
    }

    /// 逐维度余量；`None` = 不限。
    pub fn remaining(&self) -> BudgetRemaining {
        BudgetRemaining {
            steps: self
                .limits
                .max_steps
                .map(|l| l.saturating_sub(self.usage.steps)),
            wall_ms: self
                .limits
                .max_wall_ms
                .map(|l| l.saturating_sub(self.usage.wall_ms)),
            tokens: self
                .limits
                .max_tokens
                .map(|l| l.saturating_sub(self.usage.tokens)),
            calls: self
                .limits
                .max_calls
                .map(|l| l.saturating_sub(self.usage.calls)),
        }
    }

    /// 任一维度 `used >= limit` 即耗尽（唤醒外部算力前的零成本预检口径）。
    pub fn is_exhausted(&self) -> bool {
        self.exhausted_dimension().is_some()
    }

    /// 首个已触顶维度（顺序同 `consume`）。
    pub fn exhausted_dimension(&self) -> Option<BudgetExceeded> {
        for (dimension, limit, used) in [
            (
                BudgetDimension::Steps,
                self.limits.max_steps,
                self.usage.steps,
            ),
            (
                BudgetDimension::WallMs,
                self.limits.max_wall_ms,
                self.usage.wall_ms,
            ),
            (
                BudgetDimension::Tokens,
                self.limits.max_tokens,
                self.usage.tokens,
            ),
            (
                BudgetDimension::Calls,
                self.limits.max_calls,
                self.usage.calls,
            ),
        ] {
            if let Some(limit) = limit {
                if used >= limit {
                    return Some(BudgetExceeded {
                        dimension,
                        limit,
                        current: used,
                    });
                }
            }
        }
        None
    }

    /// 零成本预检：耗尽即 Err（不修改状态）。
    pub fn precheck(&self) -> Result<(), BudgetExceeded> {
        match self.exhausted_dimension() {
            Some(ex) => Err(ex),
            None => Ok(()),
        }
    }

    /// 超限拒绝的 trace 摘要（复用 `error` 标签，docs/03 I.1）。
    pub fn exceeded_error_data(ex: &BudgetExceeded) -> ErrorData {
        ErrorData {
            class: "budget.exceeded".into(),
            message: ex.to_string(),
            blame: Blame::Env,
            failure_class: FailureClass::CommandEnvError,
            loss_est_ms: 0,
            loss_est_tokens: 0,
        }
    }
}
