//! SelfModel 确定性派生器（docs/03 E.2 派生口径 v2.4，七步③最小切片）。
//!
//! 纯确定性统计，无模型参与：同 window + 同 trace → 逐字节一致（`derived_at := window.to_ts`、
//! 全部聚合走有序容器）。只写 derived 视图，不回写任何源对象。

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use dendro_proto::{
    CapabilityStat, ChannelStat, Corruption, Cost, CoverageGap, EventKind, FrictionType, SelfModel,
    StepStatus, VerifyOutcome, Window,
};
use dendro_store::{Result, StoreError, TraceStore};

/// 最少样本数（沿用 docs/03 E.5 N_min 任务口径）：低于它的条目显式标 `insufficient`。
pub const MIN_SAMPLES: u64 = 30;

/// 派生窗口：`from` / `to` 为 None 时取窗口内事件的最早 / 最晚 `ts_wall`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowSpec {
    /// 同时作为 `SelfModel.id`，须过对象 id 口径（小写字母 / 数字 / - . _）。
    pub label: String,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
}

impl WindowSpec {
    pub fn full_range(label: &str) -> Self {
        Self {
            label: label.to_string(),
            from: None,
            to: None,
        }
    }
}

/// fact 闭环统计（`fact.*` 标签计数与比例）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FactCycleStats {
    pub proposed: u64,
    pub probed: u64,
    pub committed: u64,
    /// committed 中 change=noop（保鲜）的数量。
    pub committed_noop: u64,
    pub stale: u64,
    /// committed / probed；probed=0 时为 None（不脑补比例）。
    pub pass_ratio: Option<f64>,
}

/// 工具调用实际使用精度（v2.10，docs/03 E.2 口径）：纯窗口计数，保留分子/分母供复算。
///
/// 成功 = `step.act(channel="dispatch")` 且 status=ok；失败/拒绝 = `error(class` 以 `tool.` 开头)。
/// `friction.detected` 不重复计负（H.6.1 对同一次拒绝成对写 error + friction，计两次会失真）。
/// 零样本 → `accuracy=None`（E.2：不填 0/1 冒充真实值）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolUsageStats {
    pub success: u64,
    pub failure: u64,
}

impl ToolUsageStats {
    pub fn total(&self) -> u64 {
        self.success + self.failure
    }

    pub fn accuracy(&self) -> Option<f64> {
        let total = self.total();
        if total == 0 {
            None
        } else {
            Some(self.success as f64 / total as f64)
        }
    }
}

/// L4 单后端调用计量（从 `idea.logged` 的 content_redacted 前缀解析）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct L4CallStats {
    pub backend: String,
    pub calls: u64,
    pub tokens_used: u64,
    pub duration_ms_total: u64,
}

/// 一次派生的完整产出：SelfModel（落盘）+ 报告统计（CLI 打印，不进契约对象）。
#[derive(Debug, Clone, PartialEq)]
pub struct DerivationReport {
    pub model: SelfModel,
    pub total_events: usize,
    /// 各标签计数（按 tag 升序）。
    pub tag_counts: Vec<(String, usize)>,
    pub fact_cycle: FactCycleStats,
    /// 按 backend 升序。
    pub l4_calls: Vec<L4CallStats>,
    /// `idea.logged` 中解析不出计量的条数（显式忽略，不脑补）。
    pub l4_unparsed: usize,
    /// `error.class` 分布（按 class 升序）。
    pub error_classes: Vec<(String, usize)>,
    /// 窗口内工具调用实际使用精度的分子/分母（v2.10，供复算）。
    pub tool_usage: ToolUsageStats,
    /// 窗口总样本是否达到 `MIN_SAMPLES`。
    pub sample_sufficient: bool,
}

#[derive(Default)]
struct CapAgg {
    runs: u64,
    success: u64,
    failure_modes: BTreeSet<String>,
    duration_sum_ms: u64,
    tokens_sum: u64,
    tokens_n: u64,
}

#[derive(Default)]
struct ChanAgg {
    total: u64,
    ok: u64,
    durations_ms: Vec<u64>,
}

pub struct SelfModelBuilder;

impl SelfModelBuilder {
    pub fn new() -> Self {
        Self
    }

    /// 从 trace 派生 SelfModel 与统计报告；产出未过契约校验时返回 `StoreError::Invalid`。
    pub fn derive(&self, trace: &TraceStore, window: &WindowSpec) -> Result<DerivationReport> {
        // 1) 窗口过滤（闭区间）
        let events: Vec<_> = trace
            .all()
            .iter()
            .filter(|e| {
                window.from.is_none_or(|f| e.ts_wall >= f)
                    && window.to.is_none_or(|t| e.ts_wall <= t)
            })
            .collect();
        let total_events = events.len();

        // 2) 窗口边界：未显式给界时取事件最早/最晚 ts_wall；空 trace 取 UNIX epoch
        let (min_ts, max_ts) = events.iter().fold((None, None), |(lo, hi), e| {
            (
                Some(lo.map_or(e.ts_wall, |l: DateTime<Utc>| l.min(e.ts_wall))),
                Some(hi.map_or(e.ts_wall, |h: DateTime<Utc>| h.max(e.ts_wall))),
            )
        });
        let from_ts = window.from.or(min_ts).unwrap_or(DateTime::UNIX_EPOCH);
        let to_ts = window.to.or(max_ts).unwrap_or(DateTime::UNIX_EPOCH);

        // 3) 聚合（全部 BTreeMap/BTreeSet，遍历序确定）
        let mut tag_counts: BTreeMap<&str, usize> = BTreeMap::new();
        let mut caps: BTreeMap<(String, String), CapAgg> = BTreeMap::new();
        let mut channels: BTreeMap<&str, ChanAgg> = BTreeMap::new();
        let mut gaps: BTreeMap<&'static str, u64> = BTreeMap::new();
        let mut error_classes: BTreeMap<&str, usize> = BTreeMap::new();
        let mut l4: BTreeMap<String, (u64, u64, u64)> = BTreeMap::new(); // backend → (calls, tokens, ms)
        let mut l4_unparsed = 0usize;
        let mut corruptions: Vec<Corruption> = Vec::new();
        let mut fact_cycle = FactCycleStats::default();
        let mut tool_usage = ToolUsageStats::default();

        for ev in &events {
            *tag_counts.entry(ev.kind.tag()).or_insert(0) += 1;
            match &ev.kind {
                EventKind::StepAct(d) => {
                    if d.channel == "dispatch" {
                        if d.status == StepStatus::Ok {
                            tool_usage.success += 1;
                        } else {
                            tool_usage.failure += 1;
                        }
                    }
                    // 能力统计：capability_ref 无 @version 的事件跳过（不脑补版本号）
                    if let Some((id, version)) = d.capability.split_once('@') {
                        if !id.is_empty() && !version.is_empty() {
                            let agg = caps
                                .entry((id.to_string(), version.to_string()))
                                .or_default();
                            agg.runs += 1;
                            if d.status == StepStatus::Ok {
                                agg.success += 1;
                            } else {
                                agg.failure_modes
                                    .insert(format!("{:?}", d.status).to_lowercase());
                            }
                            if matches!(
                                d.verify.as_ref().map(|v| v.result),
                                Some(VerifyOutcome::Fail)
                            ) {
                                agg.failure_modes.insert("verify_fail".into());
                            }
                            agg.duration_sum_ms += d.duration_ms;
                            if let Some(tokens) = d.tokens_est {
                                agg.tokens_sum += tokens;
                                agg.tokens_n += 1;
                            }
                        }
                    }
                    let chan = channels.entry(d.channel.as_str()).or_default();
                    chan.total += 1;
                    if d.status == StepStatus::Ok {
                        chan.ok += 1;
                    }
                    chan.durations_ms.push(d.duration_ms);
                }
                EventKind::FrictionDetected(d) => {
                    *gaps.entry(friction_label(d.friction_type)).or_insert(0) += 1;
                }
                EventKind::FactProposed(_) => fact_cycle.proposed += 1,
                EventKind::FactProbed(_) => fact_cycle.probed += 1,
                EventKind::FactCommitted(d) => {
                    fact_cycle.committed += 1;
                    if d.change == dendro_proto::FactChange::Noop {
                        fact_cycle.committed_noop += 1;
                    }
                }
                EventKind::FactStale(d) => {
                    fact_cycle.stale += 1;
                    corruptions.push(Corruption {
                        capability_id: d.fact_id.clone(),
                        mismatch: format!("事实 {} 探针不一致（期望≠观测）", d.fact_id),
                        evidence_trace_ids: vec![ev.event_id.clone()],
                    });
                }
                EventKind::Error(d) => {
                    *error_classes.entry(d.class.as_str()).or_insert(0) += 1;
                    if d.class.starts_with("tool.") {
                        tool_usage.failure += 1;
                    }
                    if d.class == "output.hallucinated_premise" || d.class == "output.invalid" {
                        corruptions.push(Corruption {
                            capability_id: "l4.output".into(),
                            mismatch: truncate(
                                &format!("L4 输出违例 [{}]: {}", d.class, d.message),
                                200,
                            ),
                            evidence_trace_ids: vec![ev.event_id.clone()],
                        });
                    }
                }
                EventKind::IdeaLogged(d) => match parse_l4_metrics(&d.content_redacted) {
                    Some((backend, tokens, ms)) => {
                        let e = l4.entry(backend).or_insert((0, 0, 0));
                        e.0 += 1;
                        e.1 += tokens;
                        e.2 += ms;
                    }
                    None => l4_unparsed += 1,
                },
                _ => {}
            }
        }

        fact_cycle.pass_ratio = if fact_cycle.probed > 0 {
            Some(fact_cycle.committed as f64 / fact_cycle.probed as f64)
        } else {
            None
        };

        // 4) 组装 SelfModel（确定性字段序与排序）
        let capabilities: Vec<CapabilityStat> = caps
            .into_iter()
            .map(|((capability_id, version), agg)| CapabilityStat {
                capability_id,
                version,
                runs: agg.runs,
                success_rate: agg.success as f64 / agg.runs as f64,
                pass_k: None,
                avg_cost: Some(Cost {
                    time_ms: agg.duration_sum_ms / agg.runs,
                    tokens: agg.tokens_sum.checked_div(agg.tokens_n).unwrap_or(0),
                    steps: 1,
                }),
                failure_modes: agg.failure_modes.into_iter().collect(),
                insufficient: agg.runs < MIN_SAMPLES,
            })
            .collect();

        let channels_out: Vec<ChannelStat> = channels
            .into_iter()
            .map(|(channel_id, agg)| {
                let mut durations = agg.durations_ms;
                durations.sort_unstable();
                // p50 取下中位（docs/03 E.2 派生口径）
                let p50 = durations[(durations.len() - 1) / 2];
                ChannelStat {
                    channel_id: channel_id.to_string(),
                    success_rate: agg.ok as f64 / agg.total as f64,
                    p50_ms: p50,
                    insufficient: agg.total < MIN_SAMPLES,
                }
            })
            .collect();

        let coverage_gaps: Vec<CoverageGap> = gaps
            .into_iter()
            .map(|(label, n)| CoverageGap {
                intent_cluster: format!("friction.{label}"),
                // v2.10：窗口级工具调用实际使用精度（分子/分母见 DerivationReport.tool_usage）；
                // 零样本保持显式 None，不填 0/1 冒充真实值（docs/03 E.2）。
                actual_usage_accuracy: tool_usage.accuracy(),
                sample_n: n,
                insufficient: n < MIN_SAMPLES,
            })
            .collect();

        corruptions.sort_by(|a, b| a.evidence_trace_ids.cmp(&b.evidence_trace_ids));

        let model = SelfModel {
            id: window.label.clone(),
            derived_at: to_ts,
            source_window: Window {
                from_ts,
                to_ts,
                trace_count: total_events as u64,
            },
            capabilities,
            channels: channels_out,
            coverage_gaps,
            corruptions,
        };

        let violations = model.validate();
        if !violations.is_empty() {
            return Err(StoreError::Invalid {
                what: format!("SelfModel {}", model.id),
                details: violations
                    .iter()
                    .map(|v| v.to_string())
                    .collect::<Vec<_>>()
                    .join("; "),
            });
        }

        Ok(DerivationReport {
            model,
            total_events,
            tag_counts: tag_counts
                .into_iter()
                .map(|(t, n)| (t.to_string(), n))
                .collect(),
            fact_cycle,
            l4_calls: l4
                .into_iter()
                .map(
                    |(backend, (calls, tokens_used, duration_ms_total))| L4CallStats {
                        backend,
                        calls,
                        tokens_used,
                        duration_ms_total,
                    },
                )
                .collect(),
            l4_unparsed,
            error_classes: error_classes
                .into_iter()
                .map(|(c, n)| (c.to_string(), n))
                .collect(),
            tool_usage,
            sample_sufficient: (total_events as u64) >= MIN_SAMPLES,
        })
    }
}

impl Default for SelfModelBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// idea.logged 的计量前缀解析：`backend=X tokens_used=N duration_ms=M …`；
/// 任一字段缺失或非法 → None（调用方计入 l4_unparsed，显式忽略）。
fn parse_l4_metrics(content: &str) -> Option<(String, u64, u64)> {
    let mut backend = None;
    let mut tokens = None;
    let mut ms = None;
    for word in content.split_whitespace() {
        if let Some(v) = word.strip_prefix("backend=") {
            backend = Some(v.to_string());
        } else if let Some(v) = word.strip_prefix("tokens_used=") {
            tokens = v.parse::<u64>().ok();
        } else if let Some(v) = word.strip_prefix("duration_ms=") {
            ms = v.parse::<u64>().ok();
        }
    }
    Some((backend?, tokens?, ms?))
}

fn friction_label(t: FrictionType) -> &'static str {
    match t {
        FrictionType::MissingPrimitive => "missing_primitive",
        FrictionType::ChannelUnavailable => "channel_unavailable",
        FrictionType::LocateRepeatedFailure => "locate_repeated_failure",
        FrictionType::ManualWorkaround => "manual_workaround",
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        let cut: String = text.chars().take(max_chars).collect();
        format!("{cut}…")
    }
}
