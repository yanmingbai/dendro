//! J 三层热度（Hot / Warm / Cold）确定性升降级（docs/03 v2.10，J.2/J.3 落地）。
//!
//! 定位：**运行时投影层**。本模块只做纯确定性计算——输入能力清单 + 窗口统计，
//! 产出 `TierTransition` 迁移序列并可写 `TraceStore` 留痕审计（复用既有 `gate.checked`
//! 标签，不扩 28 事件表）；**不回写 `dendro-store`、不改 A.2 容量不变量、不删除任何历史**。
//! 纪律：零 LLM、零副作用（除显式传入的 `TraceSink`）、全 `BTreeMap`/显式排序，同输入必同输出。

use std::collections::BTreeMap;

use dendro_proto::{EventKind, GateEventData};
use serde_json::json;

use crate::trace_sink::TraceSink;
use dendro_store::Result;

/// 热度层级（J.1）。字段命名遵从 J.4① 决议：运行时类型用 `CapabilityTier`，
/// 与 C.1/E.4 的生效权档位 `tier`（A/M/U）不共名、不混用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CapabilityTier {
    Hot,
    Warm,
    Cold,
}

impl CapabilityTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            CapabilityTier::Hot => "hot",
            CapabilityTier::Warm => "warm",
            CapabilityTier::Cold => "cold",
        }
    }
}

/// J.2 确定性升降级参数（v2.10 拍板默认值；M 层元参数，调整须走 DecisionRecord）。
#[derive(Debug, Clone, PartialEq)]
pub struct TierPolicy {
    /// hot 硬上限（J.1：40，禁止静默超额）。
    pub hot_cap: usize,
    /// warm 软上限（J.1：200–500 取上沿 500；超额时归档最冷，不截断不删除）。
    pub warm_soft_cap: usize,
    /// 晋升最小真实调用次数（J.2.2：>= 5）。
    pub promote_min_calls: u64,
    /// 晋升成功率门槛（J.2.2「达标」的量化默认值，v2.10 登记为 0.9）。
    pub promote_min_success_rate: f64,
    /// Hot→Warm 降级：连续零调用窗口数（J.2.3：1）。
    pub demote_zero_call_windows: u64,
    /// Warm→Cold 归档：连续零调用窗口数（J.2.4：3）。
    pub archive_zero_call_windows: u64,
}

impl Default for TierPolicy {
    fn default() -> Self {
        Self {
            hot_cap: 40,
            warm_soft_cap: 500,
            promote_min_calls: 5,
            promote_min_success_rate: 0.9,
            demote_zero_call_windows: 1,
            archive_zero_call_windows: 3,
        }
    }
}

/// 参与分层的能力条目（由调用方从 `CapabilityStore` + 热度账本投影而来）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityHeat {
    pub capability_id: String,
    /// `None` = 新入库、尚无热度归属（J.2.1：默认进 warm 观察期）。
    pub current: Option<CapabilityTier>,
    /// 最近一次真实调用的毫秒时间戳（LRU 键；0 = 从未调用）。
    pub last_call_ts_ms: u64,
}

/// 单能力在最近统计窗口内的确定性统计（口径由调用方保证，本模块只消费）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WindowStat {
    pub calls: u64,
    pub successes: u64,
    /// 连续零调用窗口数（跨窗口由调用方维护累计）。
    pub zero_call_windows: u64,
    /// 存在未解决的 corruption / fact.stale（J.2.2 晋升否决项、J.2.3 可靠性信号）。
    pub open_corruption: bool,
    /// 已被新版本替代指向（J.2.4 归档触发）。
    pub superseded_by: Option<String>,
    /// 显式回滚恢复或新摩擦明确引用（J.2.5：仅触发 cold→warm，不直跳 hot）。
    pub revival_requested: bool,
}

/// 迁移触发指标（随迁移留痕，供审计复算，J.3）。
#[derive(Debug, Clone, PartialEq)]
pub struct TierMetrics {
    pub calls: u64,
    /// 窗口内成功率；calls=0 时为 None（不脑补比例）。
    pub success_rate: Option<f64>,
    pub zero_call_windows: u64,
    /// 本条迁移落定后的 hot / warm 计数。
    pub hot_after: usize,
    pub warm_after: usize,
}

/// 一条热度迁移：`from_tier=None` 表示新入库准入。
#[derive(Debug, Clone, PartialEq)]
pub struct TierTransition {
    pub capability_id: String,
    pub from_tier: Option<CapabilityTier>,
    pub to_tier: CapabilityTier,
    pub reason: String,
    pub metrics: TierMetrics,
}

impl TierTransition {
    /// 留痕用 JSON（gate.checked 的 detail 载体，含全部审计字段）。
    pub fn to_json(&self) -> String {
        json!({
            "capability_id": self.capability_id,
            "from_tier": self.from_tier.map(|t| t.as_str()),
            "to_tier": self.to_tier.as_str(),
            "reason": self.reason,
            "metrics": {
                "calls": self.metrics.calls,
                "success_rate": self.metrics.success_rate,
                "zero_call_windows": self.metrics.zero_call_windows,
                "hot_after": self.metrics.hot_after,
                "warm_after": self.metrics.warm_after,
            }
        })
        .to_string()
    }
}

fn stat_of(stats: &BTreeMap<String, WindowStat>, id: &str) -> WindowStat {
    stats.get(id).cloned().unwrap_or_default()
}

fn success_rate_of(s: &WindowStat) -> Option<f64> {
    if s.calls == 0 {
        None
    } else {
        Some(s.successes as f64 / s.calls as f64)
    }
}

/// 计算一个统计窗口结束时的全部热度迁移（J.2 五规则，纯确定性、可复算）。
///
/// 产出顺序（同类内按 capability_id 升序）：
/// ①新入库→warm；②hot→warm（零调用/腐化/被替代）；③cold→warm（显式复活）；
/// ④warm→hot 晋升（每条晋升若 hot 已满，其前紧邻一条腾位降级，严禁超额）；
/// ⑤warm→cold 归档（含本轮刚降级者）；⑥warm 超软上限时按最冷归档腾位。
/// 不存在 cold→hot 直跳，也不产出任何删除动作——冷层只追加归档。
pub fn compute_tier_transitions(
    capabilities: &[CapabilityHeat],
    window_stats: &BTreeMap<String, WindowStat>,
    policy: &TierPolicy,
) -> Vec<TierTransition> {
    // 条目按 id 去重并升序（重复 id 取首个），保证输出与输入顺序无关。
    let mut entries: BTreeMap<&str, &CapabilityHeat> = BTreeMap::new();
    for c in capabilities {
        entries.entry(&c.capability_id).or_insert(c);
    }

    let mut state: BTreeMap<String, CapabilityTier> = BTreeMap::new();
    for (id, c) in &entries {
        if let Some(t) = c.current {
            state.insert((*id).to_string(), t);
        }
    }
    // 观察期纪律：本轮刚进 warm 的（新入库准入 / cold 复活）不参与本轮晋升，
    // 结构性保证不存在 cold→hot 直跳（J.2.5）。
    let mut this_round_warm: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut out: Vec<TierTransition> = Vec::new();

    let mk = |id: &str, from: Option<CapabilityTier>, to: CapabilityTier, reason: String| {
        let s = stat_of(window_stats, id);
        TierTransition {
            capability_id: id.to_string(),
            from_tier: from,
            to_tier: to,
            reason,
            metrics: TierMetrics {
                calls: s.calls,
                success_rate: success_rate_of(&s),
                zero_call_windows: s.zero_call_windows,
                hot_after: 0,
                warm_after: 0,
            },
        }
    };
    let counts = |state: &BTreeMap<String, CapabilityTier>| -> (usize, usize) {
        (
            state
                .values()
                .filter(|t| **t == CapabilityTier::Hot)
                .count(),
            state
                .values()
                .filter(|t| **t == CapabilityTier::Warm)
                .count(),
        )
    };
    let push = |state: &BTreeMap<String, CapabilityTier>,
                out: &mut Vec<TierTransition>,
                t: TierTransition| {
        let (hot, warm) = counts(state);
        let mut t = t;
        t.metrics.hot_after = hot;
        t.metrics.warm_after = warm;
        out.push(t);
    };

    // ① 新入库准入 → warm（观察期）
    for (id, c) in &entries {
        if c.current.is_none() {
            let t = mk(
                id,
                None,
                CapabilityTier::Warm,
                "新入库默认进 warm（观察期）".into(),
            );
            state.insert((*id).to_string(), CapabilityTier::Warm);
            this_round_warm.insert((*id).to_string());
            push(&state, &mut out, t);
        }
    }

    // ② hot → warm 降级：连续零调用达窗数 / 未解决腐化 / 被替代（被替代先降再归档，不跳层到 cold）
    let demotes: Vec<TierTransition> = entries
        .values()
        .filter(|c| c.current == Some(CapabilityTier::Hot))
        .filter_map(|c| {
            let s = stat_of(window_stats, &c.capability_id);
            let reason = if s.zero_call_windows >= policy.demote_zero_call_windows {
                format!("连续 {} 个窗口零调用，降级 hot→warm", s.zero_call_windows)
            } else if s.open_corruption {
                "未解决 corruption / fact.stale，可靠性跌破阈值，降级 hot→warm".into()
            } else if s.superseded_by.is_some() {
                format!(
                    "已被新版本 {} 替代，先降级 hot→warm（下轮归档）",
                    s.superseded_by.as_deref().unwrap_or("?")
                )
            } else {
                return None;
            };
            Some(mk(
                &c.capability_id,
                Some(CapabilityTier::Hot),
                CapabilityTier::Warm,
                reason,
            ))
        })
        .collect();
    for t in demotes {
        state.insert(t.capability_id.clone(), CapabilityTier::Warm);
        push(&state, &mut out, t);
    }

    // ③ cold → warm 复活：仅显式回滚/恢复或新摩擦引用；绝不直跳 hot
    let revives: Vec<TierTransition> = entries
        .values()
        .filter(|c| c.current == Some(CapabilityTier::Cold))
        .filter(|c| stat_of(window_stats, &c.capability_id).revival_requested)
        .map(|c| {
            mk(
                &c.capability_id,
                Some(CapabilityTier::Cold),
                CapabilityTier::Warm,
                "显式回滚恢复 / 新摩擦引用，复活 cold→warm（不直跳 hot）".into(),
            )
        })
        .collect();
    for t in revives {
        this_round_warm.insert(t.capability_id.clone());
        state.insert(t.capability_id.clone(), CapabilityTier::Warm);
        push(&state, &mut out, t);
    }

    // ④ warm → hot 晋升：门槛 = 调用数 + 成功率 + 无未解决腐化 + 未被替代；
    //    hot 满额时按 LRU（同刻比成功率，再比 id）逐条腾位，先降级后晋升，严禁超额。
    let last_call = |id: &str| entries.get(id).map(|c| c.last_call_ts_ms).unwrap_or(0);
    let mut eligible: Vec<String> = state
        .iter()
        .filter(|(_, t)| **t == CapabilityTier::Warm)
        .filter(|(id, _)| !this_round_warm.contains(*id))
        .filter(|(id, _)| {
            let s = stat_of(window_stats, id);
            s.calls >= policy.promote_min_calls
                && !s.open_corruption
                && s.superseded_by.is_none()
                && success_rate_of(&s).is_some_and(|r| r >= policy.promote_min_success_rate)
        })
        .map(|(id, _)| id.clone())
        .collect();
    eligible.sort_by(|a, b| {
        let sa = stat_of(window_stats, a);
        let sb = stat_of(window_stats, b);
        success_rate_of(&sb)
            .unwrap_or(-1.0)
            .total_cmp(&success_rate_of(&sa).unwrap_or(-1.0))
            .then_with(|| sb.calls.cmp(&sa.calls))
            .then_with(|| a.cmp(b))
    });
    for id in eligible {
        if counts(&state).0 >= policy.hot_cap {
            let mut victims: Vec<String> = state
                .iter()
                .filter(|(_, t)| **t == CapabilityTier::Hot)
                .map(|(id, _)| id.clone())
                .collect();
            victims.sort_by(|a, b| {
                last_call(a)
                    .cmp(&last_call(b))
                    .then_with(|| {
                        success_rate_of(&stat_of(window_stats, a))
                            .unwrap_or(-1.0)
                            .total_cmp(&success_rate_of(&stat_of(window_stats, b)).unwrap_or(-1.0))
                    })
                    .then_with(|| a.cmp(b))
            });
            let Some(victim) = victims.first().cloned() else {
                continue; // 无可腾位对象：放弃本条晋升，绝不静默超额
            };
            let demote = mk(
                &victim,
                Some(CapabilityTier::Hot),
                CapabilityTier::Warm,
                format!("hot 已满 {} 条，LRU 腾位降级", policy.hot_cap),
            );
            state.insert(victim.clone(), CapabilityTier::Warm);
            push(&state, &mut out, demote);
        }
        let promote = mk(
            &id,
            Some(CapabilityTier::Warm),
            CapabilityTier::Hot,
            format!(
                "窗口调用 {} 次达门槛且成功率达标、无未解决腐化，晋升 warm→hot",
                stat_of(window_stats, &id).calls
            ),
        );
        state.insert(id.clone(), CapabilityTier::Hot);
        push(&state, &mut out, promote);
    }

    // ⑤ warm → cold 归档：连续零命中达窗数（含本轮刚降级者）或被新版本替代
    let warm_ids: Vec<String> = state
        .iter()
        .filter(|(_, t)| **t == CapabilityTier::Warm)
        .map(|(id, _)| id.clone())
        .collect();
    for id in warm_ids {
        let s = stat_of(window_stats, &id);
        let reason = if let Some(next) = &s.superseded_by {
            format!(
                "已被新版本 {} 替代，归档 warm→cold（定义只追加不删除）",
                next
            )
        } else if s.zero_call_windows >= policy.archive_zero_call_windows {
            format!("连续 {} 个窗口零调用，归档 warm→cold", s.zero_call_windows)
        } else {
            continue;
        };
        let t = mk(
            &id,
            Some(CapabilityTier::Warm),
            CapabilityTier::Cold,
            reason,
        );
        state.insert(id, CapabilityTier::Cold);
        push(&state, &mut out, t);
    }

    // ⑥ warm 超软上限：按「零调用窗数最多 → 最久未调用 → id」归档超额部分（软上限不截断历史）
    let mut warm_now: Vec<String> = state
        .iter()
        .filter(|(_, t)| **t == CapabilityTier::Warm)
        .map(|(id, _)| id.clone())
        .collect();
    if warm_now.len() > policy.warm_soft_cap {
        warm_now.sort_by(|a, b| {
            stat_of(window_stats, b)
                .zero_call_windows
                .cmp(&stat_of(window_stats, a).zero_call_windows)
                .then_with(|| last_call(a).cmp(&last_call(b)))
                .then_with(|| a.cmp(b))
        });
        let overflow = warm_now.len() - policy.warm_soft_cap;
        for id in warm_now.into_iter().take(overflow) {
            let t = mk(
                &id,
                Some(CapabilityTier::Warm),
                CapabilityTier::Cold,
                format!("warm 超软上限 {}，归档最冷腾位", policy.warm_soft_cap),
            );
            state.insert(id, CapabilityTier::Cold);
            push(&state, &mut out, t);
        }
    }

    out
}

/// 迁移留痕（J.3）：每条写一个 `gate.checked` 事件（复用既有 28 标签，不扩事件表），
/// `gate` = 迁移语义名，`detail` = 迁移全量 JSON（含 from/to/reason/触发指标）。
pub fn record_transitions(
    transitions: &[TierTransition],
    window_label: &str,
    sink: &mut TraceSink,
) -> Result<Vec<String>> {
    let mut ids = Vec::with_capacity(transitions.len());
    for t in transitions {
        let gate = match (t.from_tier, t.to_tier) {
            (None, CapabilityTier::Warm) => "tier.admit",
            (Some(CapabilityTier::Warm), CapabilityTier::Hot) => "tier.promote",
            (Some(CapabilityTier::Hot), CapabilityTier::Warm) => "tier.demote",
            (Some(CapabilityTier::Warm), CapabilityTier::Cold) => "tier.archive",
            (Some(CapabilityTier::Cold), CapabilityTier::Warm) => "tier.revive",
            _ => "tier.transition",
        };
        let detail = t.to_json();
        let id = sink.append(
            &t.capability_id,
            "gate.checked",
            EventKind::Gate(GateEventData {
                gate: gate.to_string(),
                proposal_id: format!("tier-{window_label}"),
                pass: true,
                detail: Some(detail),
            }),
        )?;
        ids.push(id);
    }
    Ok(ids)
}
