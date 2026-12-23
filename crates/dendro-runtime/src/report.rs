//! H.12 审计对比面板（docs/03 v2.18）：只读派生报表——「发现了什么问题 →
//! 自主做了什么改进 → 带来什么好处」。扫描 `<root>` 的 trace.jsonl /
//! proposals/proposals.jsonl / artifacts/ 元数据，确定性派生 `AuditReport`，
//! 三种渲染器（json / md / 单文件 html，零外部依赖）。
//!
//! v2.23 采纳后验证：已批准 `prop-fric-*` 提案按批准时点切 before/after 窗口
//! 实测目标摩擦率（docs/03 H.13 采纳后验证段），观察期无数据一律
//! `pending_baseline`，严禁编造收益。
//!
//! 诚实纪律：实测 / 估算 / 参考 / unknown 四类严格分列（`Disclosure`），
//! 无前后基线的对比一律显式 `"pending_baseline"`，绝不编造提升百分比；
//! 全程只读——不写 `<root>` 内任何账本文件。

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Utc};
use dendro_store::{Result, StoreError, TraceStore};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::qoder_adapter::QoderIngestState;

/// 无基线时的显式占位（绝不编造提升数字）。
pub const PENDING_BASELINE: &str = "pending_baseline";

/// 总览 KPI（各口径严格分列，Option=None 表示数据源不存在，见 Disclosure）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct OverviewKpi {
    /// step.act(status=ok) 全通道计数。
    pub tool_ok: usize,
    /// error(class=qoder.tool_error) 减去其中被归类为 blocked 的部分。
    pub tool_error: usize,
    /// 闸门拦截：error(class=tool.out_of_vision|tool.unknown_target) + 摩擦码 QODER_INTERRUPTED。
    pub tool_blocked: usize,
    /// error(class=qoder.malformed_line)。
    pub tool_mismatch: usize,
    pub friction_total: usize,
    /// step.observe(channel=artifact) 护栏落盘审计事件数。
    pub guardrail_events: usize,
    /// `<root>/artifacts/` 文件数与总字节（盘上实测）。
    pub artifact_files: usize,
    pub artifact_bytes: u64,
    /// step.act(step_id 前缀 "direct-") 计数与占比（分母=工具闭环总数，0 → None）。
    pub direct_count: usize,
    pub direct_ratio: Option<f64>,
    /// Σ idea.logged 的 tokens_used（后端实回传，实测）。
    pub api_tokens_sum: Option<u64>,
    /// Σ task.end 的 tokens_est（**叠加口径**=编译估算+实耗，含估算成分）。
    pub estimated_tokens_sum: Option<u64>,
    /// usage 盲区占比：trace 不持久化 usage（Qoder 适配器仅在 CLI 简报输出）→ 恒 None，见 Disclosure。
    pub token_unknown_ratio: Option<f64>,
    /// credits 累计参考值：同上，trace 无该数据源 → 恒 None。
    pub credits_reference: Option<f64>,
}

/// 摩擦榜单条目：按 (tool_name, error_code) 聚合。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TopFrictionItem {
    pub tool_name: String,
    pub error_code: String,
    pub count: usize,
    /// count / friction_total。
    pub share: f64,
    /// 样本来源事件 id（最多 3 条，可回溯 trace）。
    pub sample_event_ids: Vec<String>,
}

/// 问题 → 改进 → 好处 对比记录。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImprovementDelta {
    pub problem: String,
    pub action: String,
    /// 可追溯的事件 / 提案 / 产物 id。
    pub evidence_id: String,
    /// 无前后基线时显式 `pending_baseline`，绝不编造提升百分比。
    pub before_metric: String,
    pub after_metric: String,
    pub benefit: String,
}

/// 采纳后验证摘要（v2.23，docs/03 H.13 采纳后验证段）：已批准 `prop-fric-*`
/// 提案的目标摩擦 before/after 实测对比。窗口切分锚点 = 批准时刻
/// `approved_at`（trace `proposal(stage=approved)` 事件的 `ts_wall`，缺 trace
/// 事件时回落提案 journal 的 `transition(next=approved).at`）。
///
/// 分母口径 `calls(tool)` = `step.act(status=ok, capability=tool)` +
/// `friction.detected(wanted=tool)`；诚实判据：观察期分母 0 或基线分母 0 →
/// `verdict=pending_baseline`（等待新会话），绝不以 0% 或 improved 冒充。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProposalVerification {
    pub proposal_id: String,
    /// 目标键（来自提案 `diff.tool_name`，确定性读取，不做文本猜测）。
    pub tool_name: String,
    /// 目标键（来自提案 `diff.error_code`）。
    pub error_code: String,
    /// 前后分界（RFC3339）：`ts <= approved_at` 基线期，`ts > approved_at` 观察期。
    pub approved_at: String,
    pub before_calls: usize,
    pub before_friction: usize,
    /// before_friction / before_calls；分母 0 → None（不以 0 冒充）。
    pub before_rate: Option<f64>,
    pub after_calls: usize,
    pub after_friction: usize,
    /// after_friction / after_calls；分母 0 → None。
    pub after_rate: Option<f64>,
    /// after_rate − before_rate（负值 = 摩擦率下降）；任一 rate None → None。
    pub rate_delta: Option<f64>,
    /// `pending_baseline` | `improved` | `regressed` | `unchanged`。
    pub verdict: String,
    /// 判据说明（等待新会话 / 实测口径等，显式写清）。
    pub note: String,
}

/// 会话维度汇总（v2.20）：按事件 id 的幂等指纹前缀 `ev-qdr-<fid>` 归属源会话，
/// 无法归属的事件统一入 `"unscoped"`（绝不静默丢弃）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSummary {
    /// `source_file_id`（12 位）或 `"unscoped"`。
    pub session_id: String,
    /// 会话内最早/最晚事件时间（RFC3339 字符串，字典序即时序）。
    pub first_ts: Option<String>,
    pub last_ts: Option<String>,
    pub tool_ok: usize,
    pub tool_error: usize,
    pub tool_blocked: usize,
    pub tool_mismatch: usize,
    pub friction_total: u64,
    /// friction_total / 闭环总数；分母 0 → None（不以 0 冒充）。
    pub friction_rate: Option<f64>,
    /// 头号摩擦 `"tool×code"`；无摩擦 → None。
    pub top_friction_key: Option<String>,
    /// 来自 `qoder_ingest_state.json` 的累计 credits（仅 usage_records>0 时 Some，
    /// 无数据源 → None，**绝不伪造 0**）。
    pub credits_reference: Option<f64>,
    /// 与排序后上一会话的摩擦数变化；首会话 None（不编造基线）。
    pub friction_delta_vs_prev: Option<i64>,
}

/// 诚实声明区：四类口径严格分列。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Disclosure {
    /// 直接来自账本事件/文件的实测值。
    pub measured: Vec<String>,
    /// 含估算成分的派生值。
    pub estimated: Vec<String>,
    /// 仅作参考、不参与任何合计的外部计量。
    pub reference_only: Vec<String>,
    /// 数据源缺失或恒未知的字段（显式列出，不伪造）。
    pub unknown: Vec<String>,
}

/// H.14 生效态实扫中间态（v2.24）：全部来自 trace/journal 只读扫描，无来源即空。
#[derive(Debug, Clone)]
struct H14Facts<'a> {
    /// 注入过的规则 pid（gate.checked policy.injected detail.injected 去重并集）。
    injected: &'a std::collections::BTreeSet<String>,
    /// 已人工回滚 pid（journal transition next=withdrawn）。
    withdrawn: &'a std::collections::BTreeSet<String>,
    /// policy.injected 留痕条数。
    events: usize,
    /// 最近一次注入的 run 主体 id（proposal_id=run-<task_id>）。
    last_run: Option<&'a str>,
    /// 当前 active 规则数（准入合格 ∧ 已批准 ∧ 未挂起 ∧ 未撤销）。
    active: usize,
    /// 历史注入过的去重规则数。
    injected_total: usize,
}

/// 审计对比面板报表。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditReport {
    pub root: String,
    pub generated_at: String,
    pub events_total: usize,
    pub proposals_total: usize,
    pub kpi: OverviewKpi,
    pub top_friction: Vec<TopFrictionItem>,
    /// 多会话对比（按 first_ts → session_id 排序，v2.20）。
    pub sessions: Vec<SessionSummary>,
    pub improvements: Vec<ImprovementDelta>,
    /// 已批准 prop-fric 提案的采纳后对账（v2.23；无已批准提案 → 空数组）。
    #[serde(default)]
    pub proposal_verifications: Vec<ProposalVerification>,
    pub disclosure: Disclosure,
}

/// 只读构建报表；`<root>` 为空目录时输出零值诚实报告（不报错、不创建任何文件）。
pub fn build_report(root: &Path, top_n: usize) -> Result<AuditReport> {
    let trace_path = root.join("trace.jsonl");
    let events: Vec<Value> = if trace_path.exists() {
        TraceStore::open(&trace_path)?
            .all()
            .iter()
            .map(|e| serde_json::to_value(e).unwrap_or(Value::Null))
            .collect()
    } else {
        vec![]
    };

    let mut kpi = OverviewKpi::default();
    let mut error_by_class: BTreeMap<String, usize> = BTreeMap::new();
    let mut friction_groups: BTreeMap<(String, String), (usize, Vec<String>)> = BTreeMap::new();
    let mut interrupted = 0usize;
    let mut api_tokens = 0u64;
    let mut idea_logged = 0usize;
    let mut est_tokens = 0u64;
    let mut task_ends = 0usize;
    let mut direct_evidence: Option<String> = None;
    let mut guardrail_evidence: Vec<(String, u64)> = Vec::new();
    let mut malformed_evidence: Option<String> = None;
    // v2.23 采纳后验证采集器：成功闭环 (ts, tool)、摩擦 (ts, tool, code)、批准边界 pid→ts
    let mut tool_calls: Vec<(String, String)> = Vec::new();
    let mut frictions_ts: Vec<(String, String, String)> = Vec::new();
    let mut approved_anchors: BTreeMap<String, String> = BTreeMap::new();

    for ev in &events {
        let tag = ev.get("event").and_then(Value::as_str).unwrap_or_default();
        let eid = ev
            .get("event_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        match tag {
            "step.act" => {
                let ok = ev.get("status").and_then(Value::as_str) == Some("ok");
                if ok {
                    kpi.tool_ok += 1;
                    if let (Some(cap), Some(ts)) = (
                        ev.get("capability").and_then(Value::as_str),
                        ev.get("ts_wall").and_then(Value::as_str),
                    ) {
                        tool_calls.push((ts.to_string(), cap.to_string()));
                    }
                }
                if ev
                    .get("step_id")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.starts_with("direct-"))
                {
                    kpi.direct_count += 1;
                    direct_evidence.get_or_insert(eid);
                }
            }
            "error" => {
                let class = ev
                    .get("class")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                *error_by_class.entry(class.clone()).or_insert(0) += 1;
                if class == "qoder.malformed_line" {
                    malformed_evidence.get_or_insert(eid);
                }
            }
            "friction.detected" => {
                kpi.friction_total += 1;
                let tool = ev
                    .get("wanted")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string();
                let code = ev
                    .get("feasible_path")
                    .and_then(Value::as_str)
                    .map(extract_code)
                    .unwrap_or_else(|| "unspecified".to_string());
                if code == "QODER_INTERRUPTED" {
                    interrupted += 1;
                }
                if let Some(ts) = ev.get("ts_wall").and_then(Value::as_str) {
                    frictions_ts.push((ts.to_string(), tool.clone(), code.clone()));
                }
                let g = friction_groups.entry((tool, code)).or_insert((0, vec![]));
                g.0 += 1;
                if g.1.len() < 3 {
                    g.1.push(eid);
                }
            }
            "step.observe" => {
                if ev.get("channel").and_then(Value::as_str) == Some("artifact") {
                    kpi.guardrail_events += 1;
                    let chars = ev.get("element_count").and_then(Value::as_u64).unwrap_or(0);
                    guardrail_evidence.push((eid, chars));
                }
            }
            "idea.logged" => {
                idea_logged += 1;
                if let Some(content) = ev.get("content_redacted").and_then(Value::as_str) {
                    api_tokens += parse_kv_u64(content, "tokens_used=");
                }
            }
            "task.end" => {
                task_ends += 1;
                est_tokens += ev.get("tokens_est").and_then(Value::as_u64).unwrap_or(0);
            }
            "proposal" if ev.get("stage").and_then(Value::as_str) == Some("approved") => {
                if let (Some(pid), Some(ts)) = (
                    ev.get("proposal_id").and_then(Value::as_str),
                    ev.get("ts_wall").and_then(Value::as_str),
                ) {
                    // 一提案一裁决为准；异常多条 approved 时取最早时刻作分界
                    approved_anchors
                        .entry(pid.to_string())
                        .and_modify(|b| *b = b.clone().min(ts.to_string()))
                        .or_insert(ts.to_string());
                }
            }
            _ => {}
        }
    }

    // 闸门/错误分类（确定性规则表，docs/03 H.12）
    let blocked_gate = error_by_class
        .get("tool.out_of_vision")
        .copied()
        .unwrap_or(0)
        + error_by_class
            .get("tool.unknown_target")
            .copied()
            .unwrap_or(0)
        + interrupted;
    kpi.tool_blocked = blocked_gate;
    kpi.tool_error = error_by_class
        .get("qoder.tool_error")
        .copied()
        .unwrap_or(0)
        .saturating_sub(interrupted);
    kpi.tool_mismatch = error_by_class
        .get("qoder.malformed_line")
        .copied()
        .unwrap_or(0);
    if idea_logged > 0 {
        kpi.api_tokens_sum = Some(api_tokens);
    }
    if task_ends > 0 {
        kpi.estimated_tokens_sum = Some(est_tokens);
    }
    let closures = kpi.tool_ok + kpi.tool_error + kpi.tool_blocked + kpi.tool_mismatch;
    kpi.direct_ratio = if closures > 0 {
        Some(kpi.direct_count as f64 / closures as f64)
    } else {
        None
    };

    // 会话维度聚合（v2.20）：第二遍扫描，与全局完全相同的确定性分类规则
    let mut sessions_agg: BTreeMap<String, SessionAgg> = BTreeMap::new();
    for ev in &events {
        let tag = ev.get("event").and_then(Value::as_str).unwrap_or_default();
        let eid = ev
            .get("event_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let s = sessions_agg.entry(session_of(eid)).or_default();
        s.events += 1;
        if let Some(ts) = ev.get("ts_wall").and_then(Value::as_str) {
            s.first_ts = Some(
                s.first_ts
                    .as_ref()
                    .map_or(ts.to_string(), |f: &String| f.clone().min(ts.to_string())),
            );
            s.last_ts = Some(
                s.last_ts
                    .as_ref()
                    .map_or(ts.to_string(), |l: &String| l.clone().max(ts.to_string())),
            );
        }
        match tag {
            "step.act" => {
                if ev.get("status").and_then(Value::as_str) == Some("ok") {
                    s.tool_ok += 1;
                }
            }
            "error" => {
                let class = ev
                    .get("class")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                *s.error_by_class.entry(class).or_insert(0) += 1;
            }
            "friction.detected" => {
                s.friction += 1;
                let tool = ev
                    .get("wanted")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string();
                let code = ev
                    .get("feasible_path")
                    .and_then(Value::as_str)
                    .map(extract_code)
                    .unwrap_or_else(|| "unspecified".to_string());
                if code == "QODER_INTERRUPTED" {
                    s.interrupted += 1;
                }
                *s.friction_groups.entry((tool, code)).or_insert(0) += 1;
            }
            _ => {}
        }
    }
    let sessions = build_sessions(&sessions_agg, root);

    // artifacts/ 目录元数据（只读）
    let artifacts_dir = root.join("artifacts");
    if artifacts_dir.is_dir() {
        if let Ok(rd) = std::fs::read_dir(&artifacts_dir) {
            for entry in rd.flatten() {
                if let Ok(meta) = entry.metadata() {
                    if meta.is_file() {
                        kpi.artifact_files += 1;
                        kpi.artifact_bytes += meta.len();
                    }
                }
            }
        }
    }

    // 摩擦榜单：count 降序 → (tool, code) 升序
    let mut top: Vec<TopFrictionItem> = friction_groups
        .iter()
        .map(|((tool, code), (n, ids))| TopFrictionItem {
            tool_name: tool.clone(),
            error_code: code.clone(),
            count: *n,
            share: if kpi.friction_total > 0 {
                *n as f64 / kpi.friction_total as f64
            } else {
                0.0
            },
            sample_event_ids: ids.clone(),
        })
        .collect();
    top.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.tool_name.cmp(&b.tool_name))
            .then_with(|| a.error_code.cmp(&b.error_code))
    });
    top.truncate(top_n);

    // 提案账本（只读逐行解析，不走 store API 以免创建文件）
    let proposals = read_jsonl_values(&root.join("proposals").join("proposals.jsonl"));
    // journal 混合记录：只有 put 是提案条目；transition 仅供锚点与状态追溯，
    // 计入行会虚增提案数并复制改进表行（批准后实测暴露）。
    let proposal_count = {
        let mut ids = std::collections::BTreeSet::new();
        for rec in &proposals {
            if rec.get("op").and_then(Value::as_str) == Some("transition") {
                continue;
            }
            if let Some(pid) = rec
                .pointer("/proposal/proposal_id")
                .or_else(|| rec.get("proposal_id"))
                .and_then(Value::as_str)
            {
                ids.insert(pid.to_string());
            }
        }
        ids.len()
    };

    let proposal_verifications =
        build_verifications(&tool_calls, &frictions_ts, &approved_anchors, &proposals);

    // H.14 生效态（v2.24，只读实扫）：注入清单来自 trace
    // gate.checked(gate=policy.injected).detail.injected；回滚来自 journal
    // transition(next=withdrawn)（H.5 人工路径）。无任何来源时不伪造。
    let (injected_pids, inject_events, last_inject_run) = {
        let mut ids = std::collections::BTreeSet::new();
        let mut n = 0usize;
        let mut last_run: Option<String> = None;
        for ev in &events {
            if ev.get("event").and_then(Value::as_str) != Some("gate.checked")
                || ev.get("gate").and_then(Value::as_str) != Some("policy.injected")
            {
                continue;
            }
            n += 1;
            if let Some(rp) = ev.get("proposal_id").and_then(Value::as_str) {
                last_run = Some(rp.to_string());
            }
            let Some(detail) = ev.get("detail").and_then(Value::as_str) else {
                continue;
            };
            if let Ok(v) = serde_json::from_str::<Value>(detail) {
                if let Some(arr) = v.get("injected").and_then(Value::as_array) {
                    for s in arr.iter().filter_map(Value::as_str) {
                        ids.insert(s.to_string());
                    }
                }
            }
        }
        (ids, n, last_run)
    };
    let withdrawn_pids: std::collections::BTreeSet<String> = proposals
        .iter()
        .filter(|rec| {
            rec.get("op").and_then(Value::as_str) == Some("transition")
                && rec.get("next").and_then(Value::as_str) == Some("withdrawn")
        })
        .filter_map(|rec| rec.get("proposal_id").and_then(Value::as_str))
        .map(str::to_string)
        .collect();

    // 当前 active 规则数：准入合格 ∧ 已批准 ∧ 未挂起 ∧ 未撤销（与 apply.rs 同一判据常量）
    let h14_active = {
        let mut seen = std::collections::BTreeSet::new();
        let mut n = 0usize;
        for rec in &proposals {
            if rec.get("op").and_then(Value::as_str) == Some("transition") {
                continue;
            }
            let p = rec.get("proposal").unwrap_or(rec);
            let pid = match p.get("proposal_id").and_then(Value::as_str) {
                Some(s) if s.starts_with("prop-fric-") => s,
                _ => continue,
            };
            if !seen.insert(pid) || withdrawn_pids.contains(pid) {
                continue;
            }
            // active 前提是批准实据（与 apply.rs 同口径：无锚点草稿不进管道）
            if !proposal_verifications.iter().any(|v| v.proposal_id == pid) {
                continue;
            }
            let eligible = p.get("operator").and_then(Value::as_str) == Some("policy_update")
                && p.pointer("/diff/candidate/suggested_action/kind")
                    .and_then(Value::as_str)
                    == Some("policy.precheck.add");
            let suspended = proposal_verifications.iter().any(|v| {
                v.proposal_id == pid
                    && v.verdict == "regressed"
                    && v.after_calls >= crate::apply::REGRESSION_MIN_CALLS
            });
            if eligible && !suspended {
                n += 1;
            }
        }
        n
    };
    let h14 = H14Facts {
        injected: &injected_pids,
        withdrawn: &withdrawn_pids,
        events: inject_events,
        last_run: last_inject_run.as_deref(),
        active: h14_active,
        injected_total: injected_pids.len(),
    };

    let improvements = build_improvements(
        &top,
        &guardrail_evidence,
        direct_evidence.as_deref(),
        malformed_evidence.as_deref(),
        &proposals,
        &proposal_verifications,
        &h14,
    );
    let disclosure = build_disclosure(
        &kpi,
        idea_logged,
        task_ends,
        proposal_count,
        &sessions,
        &proposal_verifications,
        &h14,
    );

    Ok(AuditReport {
        root: root.to_string_lossy().into_owned(),
        generated_at: Utc::now().to_rfc3339(),
        events_total: events.len(),
        proposals_total: proposal_count,
        kpi,
        top_friction: top,
        sessions,
        improvements,
        proposal_verifications,
        disclosure,
    })
}

/// 会话聚合中间态（与全局 KPI 同一套确定性分类规则）。
#[derive(Default)]
struct SessionAgg {
    events: usize,
    first_ts: Option<String>,
    last_ts: Option<String>,
    tool_ok: usize,
    error_by_class: BTreeMap<String, usize>,
    interrupted: usize,
    friction: u64,
    friction_groups: BTreeMap<(String, String), usize>,
}

/// 事件归属：确定性 event_id 前缀 `ev-qdr-<fid12>` → fid；其余 → `unscoped`（不丢弃）。
fn session_of(event_id: &str) -> String {
    if let Some(rest) = event_id.strip_prefix("ev-qdr-") {
        if let Some(fid) = rest.split('-').next() {
            if fid.len() == 12 && fid.chars().all(|c| c.is_ascii_hexdigit()) {
                return fid.to_string();
            }
        }
    }
    "unscoped".to_string()
}

/// 组装会话汇总：credits 参考从 `<root>/qoder_ingest_state.json` 读取
/// （仅 usage_records>0 → Some，无数据源保持 None 绝不伪造 0）；
/// 排序 = first_ts 升序（无时间戳排最后）→ session_id 升序；delta 与上一会话比。
fn build_sessions(agg: &BTreeMap<String, SessionAgg>, root: &Path) -> Vec<SessionSummary> {
    let state: QoderIngestState = std::fs::read(root.join("qoder_ingest_state.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();

    let mut sessions: Vec<SessionSummary> = agg
        .iter()
        .map(|(sid, a)| {
            let mismatch = a
                .error_by_class
                .get("qoder.malformed_line")
                .copied()
                .unwrap_or(0);
            let gate = a
                .error_by_class
                .get("tool.out_of_vision")
                .copied()
                .unwrap_or(0)
                + a.error_by_class
                    .get("tool.unknown_target")
                    .copied()
                    .unwrap_or(0);
            let tool_error = a
                .error_by_class
                .get("qoder.tool_error")
                .copied()
                .unwrap_or(0)
                .saturating_sub(a.interrupted);
            let tool_blocked = gate + a.interrupted;
            let closures = a.tool_ok + tool_error + tool_blocked + mismatch;
            // 头号摩擦：count 最大；并列取 (tool, code) 字典序最小（BTreeMap 升序 + 严格大于）
            let top_friction_key = a
                .friction_groups
                .iter()
                .fold(None::<((String, String), usize)>, |acc, (k, n)| match acc {
                    Some((_, best)) if best >= *n => acc,
                    _ => Some((k.clone(), *n)),
                })
                .map(|((tool, code), _)| format!("{tool}×{code}"));
            let credits_reference = state
                .files
                .get(sid)
                .filter(|c| c.usage_records > 0)
                .map(|c| c.credits_total);
            SessionSummary {
                session_id: sid.clone(),
                first_ts: a.first_ts.clone(),
                last_ts: a.last_ts.clone(),
                tool_ok: a.tool_ok,
                tool_error,
                tool_blocked,
                tool_mismatch: mismatch,
                friction_total: a.friction,
                friction_rate: if closures > 0 {
                    Some(a.friction as f64 / closures as f64)
                } else {
                    None
                },
                top_friction_key,
                credits_reference,
                friction_delta_vs_prev: None, // 排序后统一填
            }
        })
        .collect();

    sessions.sort_by(|a, b| match (&a.first_ts, &b.first_ts) {
        (Some(x), Some(y)) => x.cmp(y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    let mut prev: Option<u64> = None;
    for s in &mut sessions {
        s.friction_delta_vs_prev = prev.map(|p| s.friction_total as i64 - p as i64);
        prev = Some(s.friction_total);
    }
    sessions
}

pub(crate) fn read_jsonl_values(path: &Path) -> Vec<Value> {
    match std::fs::read_to_string(path) {
        Ok(raw) => raw
            .lines()
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect(),
        Err(_) => vec![],
    }
}

/// RFC3339 时序比较（解析优先，解析失败回落字典序——同格式下字典序即时序）。
fn ts_at_or_before(ts: &str, boundary: &str) -> bool {
    match (
        DateTime::parse_from_rfc3339(ts),
        DateTime::parse_from_rfc3339(boundary),
    ) {
        (Ok(a), Ok(b)) => a <= b,
        _ => ts <= boundary,
    }
}

/// v2.23 采纳后验证：对**已批准且含确定性目标键** (`diff.tool_name`×`diff.error_code`)
/// 的 `prop-fric-*` 提案，按 `approved_at` 切 before/after 窗口实测目标摩擦率。
/// 未批准 / 无目标键 → 不产出验证条目（改进表维持 `pending_baseline` 原口径）。
fn build_verifications(
    tool_calls: &[(String, String)],
    frictions_ts: &[(String, String, String)],
    trace_approved: &BTreeMap<String, String>,
    proposals: &[Value],
) -> Vec<ProposalVerification> {
    // 边界锚点：trace proposal(stage=approved) 优先，journal transition(next=approved) 兜底
    let mut journal_anchors: BTreeMap<String, String> = BTreeMap::new();
    for rec in proposals {
        if rec.get("op").and_then(Value::as_str) != Some("transition") {
            continue;
        }
        if rec.get("next").and_then(Value::as_str) != Some("approved") {
            continue;
        }
        if let (Some(pid), Some(at)) = (
            rec.get("proposal_id").and_then(Value::as_str),
            rec.get("at").and_then(Value::as_str),
        ) {
            journal_anchors
                .entry(pid.to_string())
                .and_modify(|b| *b = b.clone().min(at.to_string()))
                .or_insert(at.to_string());
        }
    }
    let mut out = Vec::new();
    for rec in proposals {
        let Some(p) = rec.get("proposal") else {
            continue;
        };
        let pid = p
            .get("proposal_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !pid.starts_with("prop-fric-") {
            continue;
        }
        let tool = p
            .pointer("/diff/tool_name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let code = p
            .pointer("/diff/error_code")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if tool.is_empty() || code.is_empty() {
            continue;
        }
        let Some(boundary) = trace_approved
            .get(pid)
            .or_else(|| journal_anchors.get(pid))
            .cloned()
        else {
            continue; // 未批准 → 不在验证范围
        };
        let (mut before_calls, mut before_friction) = (0usize, 0usize);
        let (mut after_calls, mut after_friction) = (0usize, 0usize);
        for (ts, t) in tool_calls {
            if t != tool {
                continue;
            }
            if ts_at_or_before(ts, &boundary) {
                before_calls += 1;
            } else {
                after_calls += 1;
            }
        }
        for (ts, t, c) in frictions_ts {
            if t != tool {
                continue;
            }
            if ts_at_or_before(ts, &boundary) {
                before_calls += 1;
                if c == code {
                    before_friction += 1;
                }
            } else {
                after_calls += 1;
                if c == code {
                    after_friction += 1;
                }
            }
        }
        let before_rate = (before_calls > 0).then(|| before_friction as f64 / before_calls as f64);
        let after_rate = (after_calls > 0).then(|| after_friction as f64 / after_calls as f64);
        const EPS: f64 = 1e-9;
        let (verdict, rate_delta, note) = match (before_rate, after_rate) {
            (Some(b), Some(a)) => {
                let d = a - b;
                let v = if d < -EPS {
                    "improved"
                } else if d > EPS {
                    "regressed"
                } else {
                    "unchanged"
                };
                (
                    v.to_string(),
                    Some(d),
                    format!("实测对比：分母 n={before_calls}/{after_calls}（calls = 成功闭环 + 该工具摩擦）"),
                )
            }
            (None, _) => (
                PENDING_BASELINE.to_string(),
                None,
                format!("基线期无 {tool} 调用（分母 0），无可比基线，绝不编造收益"),
            ),
            (Some(_), None) => (
                PENDING_BASELINE.to_string(),
                None,
                format!("观察期暂无 {tool} 调用（等待新会话）"),
            ),
        };
        out.push(ProposalVerification {
            proposal_id: pid.to_string(),
            tool_name: tool.to_string(),
            error_code: code.to_string(),
            approved_at: boundary,
            before_calls,
            before_friction,
            before_rate,
            after_calls,
            after_friction,
            after_rate,
            rate_delta,
            verdict,
            note,
        });
    }
    out.sort_by(|a, b| a.proposal_id.cmp(&b.proposal_id));
    out
}

/// 从 `feasible_path` 提取括号内错误码（Qoder 适配器的固定格式）。
fn extract_code(feasible: &str) -> String {
    const OPEN: char = '（';
    const CLOSE: char = '）';
    match (feasible.find(OPEN), feasible.find(CLOSE)) {
        (Some(a), Some(b)) if b > a + OPEN.len_utf8() => {
            feasible[a + OPEN.len_utf8()..b].to_string()
        }
        _ => "unspecified".to_string(),
    }
}

fn parse_kv_u64(text: &str, key: &str) -> u64 {
    text.split_whitespace()
        .find_map(|w| w.strip_prefix(key))
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
}

fn build_improvements(
    top: &[TopFrictionItem],
    guardrail: &[(String, u64)],
    direct_evidence: Option<&str>,
    malformed_evidence: Option<&str>,
    proposals: &[Value],
    verifications: &[ProposalVerification],
    // H.14 实扫生效态（trace 注入留痕 + journal 回滚 + P4 判据）
    h14: &H14Facts,
) -> Vec<ImprovementDelta> {
    // H.14 生效态：只由实扫证据决定（注入留痕 / P4 挂起判据 / 人工回滚 / 准入白名单）
    let h14_state = |p: &Value, v: &ProposalVerification| -> Option<String> {
        let pid = p.get("proposal_id").and_then(Value::as_str)?;
        if !pid.starts_with("prop-fric-") {
            return None;
        }
        if h14.withdrawn.contains(pid) {
            return Some("已批准未生效(已撤销 H.5)".into());
        }
        let eligible = p.get("operator").and_then(Value::as_str) == Some("policy_update")
            && p.pointer("/diff/candidate/suggested_action/kind")
                .and_then(Value::as_str)
                == Some("policy.precheck.add");
        if !eligible {
            return Some("已批准未生效(未准入 H.14 白名单)".into());
        }
        if v.verdict == "regressed" && v.after_calls >= crate::apply::REGRESSION_MIN_CALLS {
            return Some(format!(
                "已批准已挂起(suspended, P4：n={} ≥ {} 实测回归)",
                v.after_calls,
                crate::apply::REGRESSION_MIN_CALLS
            ));
        }
        if h14.injected.contains(pid) {
            Some("已批准已生效(H.14)".into())
        } else if h14.events == 0 {
            Some("已批准未生效(管道未启用)".into())
        } else {
            Some("已批准未生效(本轮窗口未注入)".into())
        }
    };
    let mut out = Vec::new();
    for item in top {
        out.push(ImprovementDelta {
            problem: format!(
                "工具 `{}` 高频失败 [{}]（{} 次）",
                item.tool_name, item.error_code, item.count
            ),
            action:
                "friction.detected 回流摩擦账本，作为 SelfModel 能力缺口与确定性替代能力的沉淀输入"
                    .into(),
            evidence_id: item.sample_event_ids.first().cloned().unwrap_or_default(),
            before_metric: PENDING_BASELINE.into(),
            after_metric: format!("{} 次失败全部显式留痕（可回溯事件 id）", item.count),
            benefit: "失败不再被静默吞掉，成为能力沉淀的一等输入".into(),
        });
    }
    for (eid, chars) in guardrail {
        out.push(ImprovementDelta {
            problem: format!("大产物（{chars} 字符）威胁撑爆上下文窗口"),
            action: "guardrail_response 强制落盘 + 内联瘦身（≤500 字符阈值）+ step.observe 审计"
                .into(),
            evidence_id: eid.clone(),
            before_metric: format!("{chars} 字符需内联"),
            after_metric: "≤500 字符（护栏阈值保证）+ 盘上 sha256 可复算原文".into(),
            benefit: "上下文只留指针与摘要，原文按需切片取回".into(),
        });
    }
    if let Some(eid) = direct_evidence {
        out.push(ImprovementDelta {
            problem: "算式/哈希/时间差类确定性输入若走 LLM 需整轮模型调用".into(),
            action: "H.6 零 token 直通截胡（direct_matcher 唯一命中即本地执行）".into(),
            evidence_id: eid.to_string(),
            before_metric: PENDING_BASELINE.into(),
            after_metric: "0 api_calls（trace 实测）".into(),
            benefit: "确定性任务零模型开销、逐字节可复算".into(),
        });
    }
    if let Some(eid) = malformed_evidence {
        out.push(ImprovementDelta {
            problem: "外部畸形/不可解析输出混入数据流".into(),
            action: "wrap_invalid_envelope 显式 mismatch(INVALID_ENVELOPE) 留痕，绝不静默丢弃"
                .into(),
            evidence_id: eid.to_string(),
            before_metric: PENDING_BASELINE.into(),
            after_metric: "畸形行 100% 计数并入简报".into(),
            benefit: "数据质量问题可审计、可追责".into(),
        });
    }
    let ver_by_pid: BTreeMap<&str, &ProposalVerification> = verifications
        .iter()
        .map(|v| (v.proposal_id.as_str(), v))
        .collect();
    for rec in proposals {
        // transition 记录同样携带 proposal_id，不得再出一行（提案行以 put 为准）
        if rec.get("op").and_then(Value::as_str) == Some("transition") {
            continue;
        }
        let p = rec.get("proposal").unwrap_or(rec);
        let pid = p
            .get("proposal_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if pid.is_empty() {
            continue;
        }
        let summary = p
            .pointer("/evidence/summary")
            .and_then(Value::as_str)
            .unwrap_or("(无摘要)");
        let decided = p.pointer("/approval/decision").and_then(Value::as_str);
        let (before_metric, after_metric) = match ver_by_pid.get(pid.as_str()) {
            // 已批准且观察期有数据 → 实测 X.X% → Y.Y%（ΔZ.Zpp｜n=A/B），替换 pending_baseline
            Some(v) if v.verdict != PENDING_BASELINE => {
                let state = h14_state(p, v)
                    .map(|s| format!("｜生效状态: {s}"))
                    .unwrap_or_default();
                (
                    format!(
                        "{:.1}% → {:.1}%｜Δ{:+.1}pp｜n={}/{}",
                        v.before_rate.unwrap_or(0.0) * 100.0,
                        v.after_rate.unwrap_or(0.0) * 100.0,
                        v.rate_delta.unwrap_or(0.0) * 100.0,
                        v.before_calls,
                        v.after_calls
                    ),
                    format!("已裁决: approved｜采纳后验证: {}{state}", v.verdict),
                )
            }
            // 已批准但观察期无数据 → 保持 pending_baseline，注明等待新会话
            Some(v) => {
                let state = h14_state(p, v)
                    .map(|s| format!("｜生效状态: {s}"))
                    .unwrap_or_default();
                (
                    PENDING_BASELINE.to_string(),
                    format!("已裁决: approved｜{}{state}", v.note),
                )
            }
            None => (
                PENDING_BASELINE.to_string(),
                decided
                    .map(|d| format!("已裁决: {d}"))
                    .unwrap_or_else(|| "待人工裁决".into()),
            ),
        };
        out.push(ImprovementDelta {
            problem: format!("模型草案待拍板：{summary}"),
            action: "H.5 提案不可变落库并进入人工审批流（一提案一裁决）".into(),
            evidence_id: pid,
            before_metric,
            after_metric,
            benefit: "高风险变更必经人类拍板，全程可回滚可审计".into(),
        });
    }
    out
}

fn build_disclosure(
    kpi: &OverviewKpi,
    idea_logged: usize,
    task_ends: usize,
    proposal_count: usize,
    sessions: &[SessionSummary],
    verifications: &[ProposalVerification],
    // H.14 实扫生效态（当前 active 数、最近注入 run、留痕条数）
    h14: &H14Facts,
) -> Disclosure {
    let mut d = Disclosure::default();
    d.measured.push(format!(
        "工具闭环计数（ok/error/blocked/mismatch）、摩擦计数、护栏事件、artifacts 文件数与字节、direct 计数：直接来自 trace.jsonl 事件与盘上文件（{} 条事件实扫）",
        kpi.tool_ok + kpi.tool_error + kpi.tool_blocked + kpi.tool_mismatch + kpi.friction_total
    ));
    let unscoped = sessions
        .iter()
        .find(|s| s.session_id == "unscoped")
        .map(|s| {
            s.tool_ok + s.tool_error + s.tool_blocked + s.tool_mismatch + s.friction_total as usize
        })
        .unwrap_or(0);
    d.measured.push(format!(
        "会话分组：按 event_id 确定性前缀 ev-qdr-<fid12> 归属源会话（共 {} 组）；无法归属的事件全部入 unscoped（{} 条闭环/摩擦计数，绝不静默丢弃）",
        sessions.len(),
        unscoped
    ));
    if idea_logged > 0 {
        d.measured.push(format!(
            "api_tokens_sum={}：Σ idea.logged 的 tokens_used（后端实回传，{idea_logged} 条）",
            kpi.api_tokens_sum.unwrap_or(0)
        ));
    }
    if proposal_count > 0 {
        d.measured.push(format!(
            "proposals_total={proposal_count}：提案条目实数（journal put 记录按 id 去重；transition 状态迁移不重复计行）"
        ));
    }
    if task_ends > 0 {
        d.estimated.push(format!(
            "estimated_tokens_sum={}：Σ task.end 的 tokens_est，为**叠加口径**（编译估算+后端实耗），含估算成分，不与 api_tokens_sum 混加",
            kpi.estimated_tokens_sum.unwrap_or(0)
        ));
    }
    d.reference_only.push(
        "credits_reference（全局与 sessions[]）：来自 qoder_ingest_state.json 游标累计（v2.20 起随增量摄入累计），仅平台侧计量参考，**绝不并入任何 token 合计**".into(),
    );
    d.unknown.push(
        "token_unknown_ratio：Qoder 适配器的 usage 盲区占比只在 ingest-qoder CLI 简报输出、不落 trace——显式标 unknown（重跑 ingest-qoder 可得）".into(),
    );
    d.unknown.push(
        "sessions[].credits_reference=None 的会话：状态文件缺失或该会话 usage_records=0（旧游标无累计），保持 None 绝不伪造 0".into(),
    );
    d.unknown
        .push("sessions[0].friction_delta_vs_prev=None：首会话无上一会话基线，不编造".into());
    if kpi.direct_ratio.is_none() {
        d.unknown
            .push("direct_ratio：工具闭环总数为 0，占比无定义（不以 0 冒充）".into());
    }
    d.unknown.push(format!(
        "所有 before_metric={} 的对比项：无改动前基线，绝不编造提升百分比",
        PENDING_BASELINE
    ));
    if !verifications.is_empty() {
        let settled = verifications
            .iter()
            .filter(|v| v.verdict != PENDING_BASELINE)
            .count();
        d.measured.push(format!(
            "采纳后验证（v2.23）：已批准 prop-fric 提案 {} 条按批准时刻切窗实测（有结论 {} 条，等待观察 {} 条）；边界=trace proposal(stage=approved).ts_wall（journal transition 兜底）；分母口径 calls = step.act(ok, capability=tool) + friction(wanted=tool)——v2.22 benign_nonzero 的 error 事件无工具字段不计入分母，分母略偏保守",
            verifications.len(),
            settled,
            verifications.len() - settled
        ));
    }
    if verifications.iter().any(|v| v.verdict == PENDING_BASELINE) {
        d.unknown.push(
            "已批准 prop-fric 的 before_metric=pending_baseline：观察期该工具暂无调用或基线分母 0 → 等待新会话，绝不以 0% 或「下降结论」冒充收益"
                .into(),
        );
    }
    // H.14 应用管道披露（v2.24）：有注入留痕 → measured；只有已批准提案 →
    // unknown 显式说明生效状态来源缺事件，绝不伪造「已生效」。
    if h14.events > 0 {
        d.measured.push(format!(
            "H.14 应用管道：当前 active 规则 {} 条，最近注入 run={}；gate.checked(policy.injected) 留痕 {} 条、历史注入去重 {} 条规程（trace detail.injected 实扫）；生效状态只由注入留痕、P4 挂起判据（regressed ∧ after_calls≥{}）、journal transition(next=withdrawn) 与准入白名单实扫决定",
            h14.active,
            h14.last_run.unwrap_or("无"),
            h14.events,
            h14.injected_total,
            crate::apply::REGRESSION_MIN_CALLS
        ));
    } else if !verifications.is_empty() {
        d.unknown.push(
            "H.14 应用管道：trace 中无 gate.checked(policy.injected) 事件 → 尚无 run 启用应用管道，已批准提案的生效状态一律标「未生效/未准入」，不以批准冒充生效"
                .into(),
        );
    }
    d
}

// ---------------------------------------------------------------------------
// 渲染器
// ---------------------------------------------------------------------------

pub fn render_json(report: &AuditReport) -> String {
    serde_json::to_string_pretty(report)
        .unwrap_or_else(|e| format!("{{\"render_error\": \"{e}\"}}"))
}

pub fn render_md(report: &AuditReport) -> String {
    let k = &report.kpi;
    let mut out = String::new();
    out.push_str(&format!(
        "# 年轮审计对比面板\n\n> root: `{}`｜生成于 {}｜事件 {} 条｜提案 {} 条\n\n",
        report.root, report.generated_at, report.events_total, report.proposals_total
    ));
    out.push_str("## 总览 KPI\n\n| 指标 | 值 |\n|---|---|\n");
    out.push_str(&format!(
        "| 工具闭环 | ok={} error={} blocked={} mismatch={} |\n",
        k.tool_ok, k.tool_error, k.tool_blocked, k.tool_mismatch
    ));
    out.push_str(&format!("| 摩擦事件 | {} |\n", k.friction_total));
    out.push_str(&format!(
        "| 护栏落盘 | 审计事件 {} 个｜artifacts {} 文件 / {} 字节 |\n",
        k.guardrail_events, k.artifact_files, k.artifact_bytes
    ));
    out.push_str(&format!(
        "| direct 零 token 直通 | {} 次（占比 {}）|\n",
        k.direct_count,
        ratio_str(k.direct_ratio)
    ));
    out.push_str(&format!(
        "| Token 口径（严格分列） | 实耗 api_tokens={}｜估算(叠加口径)={}｜unknown 占比={}｜credits 参考={} |\n",
        opt_u64(k.api_tokens_sum),
        opt_u64(k.estimated_tokens_sum),
        ratio_str(k.token_unknown_ratio),
        k.credits_reference
            .map(|c| format!("{c:.2}"))
            .unwrap_or_else(|| "无数据源".into()),
    ));
    out.push_str("\n## Top 摩擦榜（tool × error_code）\n\n");
    if report.top_friction.is_empty() {
        out.push_str("（无摩擦事件）\n");
    } else {
        out.push_str("| 工具 | 错误码 | 次数 | 占比 | 样本事件 |\n|---|---|---|---|---|\n");
        for it in &report.top_friction {
            out.push_str(&format!(
                "| {} | {} | {} | {:.1}% | {} |\n",
                it.tool_name,
                it.error_code,
                it.count,
                it.share * 100.0,
                it.sample_event_ids.join(", ")
            ));
        }
    }
    out.push_str("\n## 多会话对比（按时间顺序）\n\n");
    if report.sessions.is_empty() {
        out.push_str("（无会话事件）\n");
    } else {
        out.push_str("| 会话 ID | 工具闭环(ok/err) | 摩擦数(变化) | 摩擦率 | 头号摩擦 | credits(参考) |\n|---|---|---|---|---|---|\n");
        for s in &report.sessions {
            out.push_str(&format!(
                "| {} | {}/{} | {}{} | {} | {} | {} |\n",
                cell(&s.session_id),
                s.tool_ok,
                s.tool_error,
                s.friction_total,
                delta_str(s.friction_delta_vs_prev),
                s.friction_rate
                    .map(|r| format!("{:.1}%", r * 100.0))
                    .unwrap_or_else(|| "—".into()),
                s.top_friction_key.as_deref().unwrap_or("—"),
                s.credits_reference
                    .map(|c| format!("{c:.2}"))
                    .unwrap_or_else(|| "无数据源".into()),
            ));
        }
    }
    out.push_str("\n## 问题 → 改进 → 好处\n\n");
    if report.improvements.is_empty() {
        out.push_str("（本目录账本暂无可派生的改进记录）\n");
    } else {
        out.push_str(
            "| 问题 | 改进动作 | 证据 | before | after | 好处 |\n|---|---|---|---|---|---|\n",
        );
        for im in &report.improvements {
            out.push_str(&format!(
                "| {} | {} | `{}` | {} | {} | {} |\n",
                cell(&im.problem),
                cell(&im.action),
                im.evidence_id,
                cell(&im.before_metric),
                cell(&im.after_metric),
                cell(&im.benefit)
            ));
        }
    }
    out.push_str("\n## 诚实声明\n\n");
    for (label, items) in [
        ("实测", &report.disclosure.measured),
        ("估算", &report.disclosure.estimated),
        ("仅参考", &report.disclosure.reference_only),
        ("unknown/无数据源", &report.disclosure.unknown),
    ] {
        out.push_str(&format!("- **{label}**：\n"));
        for i in items {
            out.push_str(&format!("  - {i}\n"));
        }
    }
    out
}

fn cell(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

fn ratio_str(r: Option<f64>) -> String {
    r.map(|v| format!("{:.1}%", v * 100.0))
        .unwrap_or_else(|| "无定义".into())
}

/// 摩擦变化列：None → `—`（首会话不编造基线）；有值带符号。
fn delta_str(d: Option<i64>) -> String {
    match d {
        None => "（—）".into(),
        Some(v) if v > 0 => format!("（+{v}）"),
        Some(v) => format!("（{v}）"),
    }
}

fn opt_u64(v: Option<u64>) -> String {
    v.map(|n| n.to_string())
        .unwrap_or_else(|| "无数据源".into())
}

/// 单文件静态 HTML 面板：内联极简 CSS、卡片 KPI、条形占比、对比表格；零 CDN/JS。
pub fn render_html(report: &AuditReport) -> String {
    let k = &report.kpi;
    let closures = k.tool_ok + k.tool_error + k.tool_blocked + k.tool_mismatch;
    let bar = |n: usize, color: &str| -> String {
        let pct = if closures > 0 {
            n as f64 / closures as f64 * 100.0
        } else {
            0.0
        };
        format!(
            "<div class=\"bar\"><div class=\"fill\" style=\"width:{pct:.1}%;background:{color}\"></div><span>{n}（{pct:.1}%）</span></div>"
        )
    };
    let mut friction_rows = String::new();
    for it in &report.top_friction {
        friction_rows.push_str(&format!(
            "<tr><td>{}</td><td><code>{}</code></td><td>{}</td><td><div class=\"bar\"><div class=\"fill\" style=\"width:{:.1}%\"></div><span>{:.1}%</span></div></td><td class=\"ev\">{}</td></tr>",
            esc(&it.tool_name),
            esc(&it.error_code),
            it.count,
            it.share * 100.0,
            it.share * 100.0,
            esc(&it.sample_event_ids.join(", "))
        ));
    }
    if friction_rows.is_empty() {
        friction_rows = "<tr><td colspan=\"5\">（无摩擦事件）</td></tr>".into();
    }
    let mut delta_rows = String::new();
    for im in &report.improvements {
        delta_rows.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td class=\"ev\"><code>{}</code></td><td>{}</td><td>{}</td><td>{}</td></tr>",
            esc(&im.problem),
            esc(&im.action),
            esc(&im.evidence_id),
            esc(&im.before_metric),
            esc(&im.after_metric),
            esc(&im.benefit)
        ));
    }
    if delta_rows.is_empty() {
        delta_rows = "<tr><td colspan=\"6\">（本目录账本暂无可派生的改进记录）</td></tr>".into();
    }
    // 多会话对比行：摩擦数与 credits 各配纯 CSS 条形（相对各列最大值）
    let max_friction = report
        .sessions
        .iter()
        .map(|s| s.friction_total)
        .max()
        .unwrap_or(0);
    let max_credits = report
        .sessions
        .iter()
        .filter_map(|s| s.credits_reference)
        .fold(0.0f64, |a, b| a.max(b));
    let mut session_rows = String::new();
    for s in &report.sessions {
        let fr_pct = if max_friction > 0 {
            s.friction_total as f64 / max_friction as f64 * 100.0
        } else {
            0.0
        };
        let cred_cell = match s.credits_reference {
            Some(c) => {
                let pct = if max_credits > 0.0 {
                    c / max_credits * 100.0
                } else {
                    0.0
                };
                format!(
                    "<div class=\"bar\"><div class=\"fill\" style=\"width:{pct:.1}%;background:#79c\"></div><span>{c:.2}</span></div>"
                )
            }
            None => "无数据源".to_string(),
        };
        session_rows.push_str(&format!(
            "<tr><td><code>{}</code></td><td>{}/{}（blocked {}，mismatch {}）</td><td><div class=\"bar\"><div class=\"fill\" style=\"width:{fr_pct:.1}%;background:#c90\"></div><span>{}{}</span></div></td><td>{}</td><td>{}</td><td>{cred_cell}</td></tr>",
            esc(&s.session_id),
            s.tool_ok,
            s.tool_error,
            s.tool_blocked,
            s.tool_mismatch,
            s.friction_total,
            esc(&delta_str(s.friction_delta_vs_prev)),
            s.friction_rate
                .map(|r| format!("{:.1}%", r * 100.0))
                .unwrap_or_else(|| "—".into()),
            esc(s.top_friction_key.as_deref().unwrap_or("—")),
        ));
    }
    if session_rows.is_empty() {
        session_rows = "<tr><td colspan=\"6\">（无会话事件）</td></tr>".into();
    }
    let disclosure_block = |title: &str, items: &[String]| -> String {
        let lis: String = items
            .iter()
            .map(|i| format!("<li>{}</li>", esc(i)))
            .collect();
        format!("<div class=\"card\"><h3>{title}</h3><ul>{lis}</ul></div>")
    };
    format!(
        "<!DOCTYPE html>\n<html lang=\"zh\">\n<head>\n<meta charset=\"utf-8\">\n<title>年轮审计对比面板</title>\n<style>\nbody{{font-family:system-ui,sans-serif;margin:24px;background:#fafafa;color:#222}}\nh1{{font-size:22px}}h2{{font-size:17px;margin-top:28px;border-left:4px solid #4a7;padding-left:8px}}\n.cards{{display:flex;flex-wrap:wrap;gap:12px}}.card{{background:#fff;border:1px solid #ddd;border-radius:8px;padding:12px 16px;min-width:180px;box-shadow:0 1px 2px rgba(0,0,0,.05)}}\n.card .num{{font-size:26px;font-weight:700}}.card .lbl{{color:#666;font-size:12px}}\n.card h3{{font-size:13px;margin:0 0 6px}}.card ul{{margin:0;padding-left:18px;font-size:12px;color:#444}}\n.bar{{position:relative;background:#eee;border-radius:4px;height:18px;min-width:140px}}\n.bar .fill{{height:100%;border-radius:4px}}.bar span{{position:absolute;left:6px;top:0;font-size:11px;line-height:18px}}\ntable{{border-collapse:collapse;width:100%;background:#fff;font-size:13px}}\nth,td{{border:1px solid #ddd;padding:6px 8px;text-align:left;vertical-align:top}}th{{background:#f0f0f0}}\n.ev{{font-family:monospace;font-size:11px;color:#555;word-break:break-all}}\ncode{{background:#f4f4f4;padding:1px 4px;border-radius:3px;font-size:12px}}\n.meta{{color:#666;font-size:12px}}\n</style>\n</head>\n<body>\n<h1>年轮审计对比面板</h1>\n<p class=\"meta\">root: <code>{root}</code>｜生成于 {ts}｜事件 {evs} 条｜提案 {props} 条｜<b>只读派生，未改动任何账本</b></p>\n<h2>总览 KPI</h2>\n<div class=\"cards\">\n<div class=\"card\"><div class=\"num\">{ok}</div><div class=\"lbl\">工具闭环 ok</div>{bar_ok}</div>\n<div class=\"card\"><div class=\"num\">{err}</div><div class=\"lbl\">error</div>{bar_err}</div>\n<div class=\"card\"><div class=\"num\">{blk}</div><div class=\"lbl\">blocked（闸门拦截）</div>{bar_blk}</div>\n<div class=\"card\"><div class=\"num\">{mis}</div><div class=\"lbl\">mismatch（畸形）</div>{bar_mis}</div>\n<div class=\"card\"><div class=\"num\">{fr}</div><div class=\"lbl\">摩擦事件</div></div>\n<div class=\"card\"><div class=\"num\">{gr}</div><div class=\"lbl\">护栏落盘审计</div></div>\n<div class=\"card\"><div class=\"num\">{af}</div><div class=\"lbl\">artifacts 文件（{ab} 字节）</div></div>\n<div class=\"card\"><div class=\"num\">{dr}</div><div class=\"lbl\">direct 零 token 直通占比</div></div>\n</div>\n<h2>Token 口径（严格分列，绝不混加）</h2>\n<table><tr><th>口径</th><th>值</th><th>说明</th></tr>\n<tr><td>实耗 api_tokens</td><td>{api}</td><td>Σ idea.logged tokens_used（后端实回传）</td></tr>\n<tr><td>估算（叠加口径）</td><td>{est}</td><td>Σ task.end tokens_est = 编译估算 + 实耗，含估算成分</td></tr>\n<tr><td>token_source=unknown 占比</td><td>{unk}</td><td>trace 不持久化 usage 盲区统计（重跑 ingest-qoder 可得）</td></tr>\n<tr><td>credits 参考</td><td>{cred}</td><td>仅平台侧计量参考，不并入任何合计</td></tr></table>\n<h2>Top 摩擦榜（tool × error_code）</h2>\n<table><tr><th>工具</th><th>错误码</th><th>次数</th><th>占比</th><th>样本事件</th></tr>{friction_rows}</table>\n<h2>多会话对比（按时间顺序）</h2>\n<table><tr><th>会话 ID</th><th>工具闭环(ok/err)</th><th>摩擦数(变化)</th><th>摩擦率</th><th>头号摩擦</th><th>credits(参考)</th></tr>{session_rows}</table>\n<h2>问题 → 改进 → 好处</h2>\n<table><tr><th>发现了什么问题</th><th>做了什么改进</th><th>证据 id</th><th>before</th><th>after</th><th>好处</th></tr>{delta_rows}</table>\n<h2>诚实声明</h2>\n<div class=\"cards\">{d_measured}{d_estimated}{d_reference}{d_unknown}</div>\n</body>\n</html>\n",
        root = esc(&report.root),
        ts = esc(&report.generated_at),
        evs = report.events_total,
        props = report.proposals_total,
        ok = k.tool_ok,
        err = k.tool_error,
        blk = k.tool_blocked,
        mis = k.tool_mismatch,
        bar_ok = bar(k.tool_ok, "#4a7"),
        bar_err = bar(k.tool_error, "#c55"),
        bar_blk = bar(k.tool_blocked, "#c90"),
        bar_mis = bar(k.tool_mismatch, "#888"),
        fr = k.friction_total,
        gr = k.guardrail_events,
        af = k.artifact_files,
        ab = k.artifact_bytes,
        dr = ratio_str(k.direct_ratio),
        api = esc(&opt_u64(k.api_tokens_sum)),
        est = esc(&opt_u64(k.estimated_tokens_sum)),
        unk = esc(&ratio_str(k.token_unknown_ratio)),
        cred = esc(
            &k.credits_reference
                .map(|c| format!("{c:.2}"))
                .unwrap_or_else(|| "无数据源".into())
        ),
        friction_rows = friction_rows,
        session_rows = session_rows,
        delta_rows = delta_rows,
        d_measured = disclosure_block("实测", &report.disclosure.measured),
        d_estimated = disclosure_block("估算", &report.disclosure.estimated),
        d_reference = disclosure_block("仅参考", &report.disclosure.reference_only),
        d_unknown = disclosure_block("unknown / 无数据源", &report.disclosure.unknown),
    )
}

/// HTML 转义（防 XSS / 标签破坏）：事件文本与路径全部经此函数。
pub fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// 供 CLI 使用的失败包装（IO → StoreError）。
pub fn write_output(path: &Path, content: &str) -> std::result::Result<(), StoreError> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(StoreError::Io)?;
    }
    std::fs::write(path, content).map_err(StoreError::Io)
}
