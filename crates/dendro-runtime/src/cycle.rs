//! Fact 闭环编排器（docs/06 七步 ①② 的极简垂直切片）：
//! 串联 `FactStore` + `CapabilityStore` + `TraceStore`，propose–probe–commit 全程留痕。
//!
//! 状态迁移纪律（docs/03 E.1）：
//! - 探针通过 + `proposed`/`stale` → `verify()` 转 verified；`untrusted` 来源禁止自动 verify（宪法 A11）。
//! - 探针通过 + `verified` → NOOP 保鲜，只刷 `last_verified`。
//! - 探针失败 + `verified` → `mark_stale()`，并立刻联动 `mark_suspect_by_fact()` 把依赖它的
//!   active 能力转 suspect；受影响能力写进 `fact.stale` 事件的 `dependent[]`（docs/06 步骤②验收口径）。
//!
//! trace 只复用现有 28 种事件里的 `fact.*` 标签，不新造标签。

use std::path::{Path, PathBuf};

use chrono::Utc;
use dendro_proto::{
    Actor, EventKind, Fact, FactChange, FactCommittedData, FactProbeResult, FactProbedData,
    FactProposedData, FactSource, FactStaleData, FactStatus, Probe, TraceEvent, Trust,
    SCHEMA_VERSION, SEMCONV_VERSION,
};
use dendro_store::{
    CapabilityPutOutcome, CapabilityStore, FactPutOutcome, FactStore, Result, StoreError,
    TraceStore,
};

use crate::probe::{sha256_hex, ProbeOutcome, ProbeRunner};

/// 一次 `run_probe` 的完整结果。
#[derive(Debug, Clone)]
pub struct CycleReport {
    pub fact_id: String,
    pub before: FactStatus,
    pub after: FactStatus,
    pub outcome: ProbeOutcome,
    /// 因事实 stale 被联动转 suspect 的能力 id。
    pub suspects: Vec<String>,
    /// 本次写入 trace 的事件 id（按写入顺序）。
    pub trace_event_ids: Vec<String>,
    /// 未做状态迁移时的原因说明（如 untrusted 拦截）。
    pub note: Option<String>,
}

pub struct FactCycle {
    facts: FactStore,
    caps: CapabilityStore,
    trace: TraceStore,
    runner: ProbeRunner,
    host: String,
    trace_id: String,
    seq: u64,
}

impl FactCycle {
    /// 目录布局：`<root>/facts`、`<root>/caps`、`<root>/trace.jsonl`。
    pub fn open(root: impl AsRef<Path>, runner: ProbeRunner) -> Result<Self> {
        let root = root.as_ref();
        let host = detect_host();
        let trace_id = format!(
            "fact-cycle-{}-{}",
            std::process::id(),
            Utc::now().timestamp_millis()
        );
        Ok(Self {
            facts: FactStore::open(root.join("facts"))?,
            caps: CapabilityStore::open(root.join("caps"))?,
            trace: TraceStore::open(root.join("trace.jsonl"))?,
            runner,
            host,
            trace_id,
            seq: 0,
        })
    }

    pub fn facts(&self) -> &FactStore {
        &self.facts
    }

    pub fn caps(&self) -> &CapabilityStore {
        &self.caps
    }

    pub fn trace(&self) -> &TraceStore {
        &self.trace
    }

    pub fn trace_path(&self) -> &Path {
        self.trace.path()
    }

    /// 新事实以 `proposed` 入库（propose–probe–commit 第一步），并写 `fact.proposed`。
    pub fn propose(&mut self, fact: &Fact) -> Result<FactPutOutcome> {
        let outcome = self.facts.put(fact)?;
        if outcome != FactPutOutcome::Noop {
            self.append(
                fact.id.clone(),
                "fact.proposed",
                EventKind::FactProposed(FactProposedData {
                    fact_id: fact.id.clone(),
                    subject: fact.subject.clone(),
                    predicate: fact.predicate.clone(),
                    value_redacted: Some(fact.value.clone()),
                    value_sha256: None,
                    probe_ref: probe_ref(&fact.probe),
                    source: fact.source,
                }),
            )?;
        }
        Ok(outcome)
    }

    /// 能力注册（透传 CapabilityStore 的全部契约校验：Gate0 / 容量 / validate）。
    pub fn register_capability(
        &mut self,
        cap: &dendro_proto::Capability,
    ) -> Result<CapabilityPutOutcome> {
        self.caps.put(cap)
    }

    /// 执行一条事实的探针并完成状态联动；每次都写 `fact.probed`，迁移再写 committed / stale。
    pub fn run_probe(&mut self, fact_id: &str) -> Result<CycleReport> {
        let fact = self.facts.current(fact_id)?;
        let before = fact.status;
        let outcome = self.runner.run(&fact.probe);
        let now = Utc::now();
        let mut trace_event_ids = Vec::new();
        let mut suspects = Vec::new();
        let mut note = None;

        let probed_id = self.event_id(fact_id, "fact.probed");
        self.append_with_id(
            &probed_id,
            fact_id,
            EventKind::FactProbed(FactProbedData {
                fact_id: fact_id.to_string(),
                probe: fact.probe.clone(),
                result: if outcome.passed() {
                    FactProbeResult::Match
                } else {
                    FactProbeResult::Mismatch
                },
                evidence_hash: outcome.observed_sha256.clone(),
                duration_ms: outcome.duration_ms,
            }),
        )?;
        trace_event_ids.push(probed_id);

        match (outcome.passed(), before) {
            (true, FactStatus::Proposed | FactStatus::Stale) => {
                if fact.trust == Trust::Untrusted {
                    note = Some(
                        "untrusted 来源：探针通过也不得自动 verify，须 confirm_by_human 转写（宪法 A11）".into(),
                    );
                } else {
                    let change = match before {
                        FactStatus::Stale => FactChange::Updated,
                        _ => FactChange::New,
                    };
                    self.facts.verify(fact_id, now, "probe-runner")?;
                    let id = self.append(
                        fact_id.to_string(),
                        "fact.committed",
                        EventKind::FactCommitted(FactCommittedData {
                            fact_id: fact_id.to_string(),
                            version: fact.version.clone(),
                            change,
                            last_verified: now,
                            source_trace: Some(self.trace_id.clone()),
                        }),
                    )?;
                    trace_event_ids.push(id);
                }
            }
            (true, FactStatus::Verified) => {
                // NOOP 保鲜：探针通过且断言未变，只刷 last_verified（docs/03 E.1）
                let mut refreshed = fact.clone();
                refreshed.last_verified = Some(now);
                self.facts.put(&refreshed)?;
                let id = self.append(
                    fact_id.to_string(),
                    "fact.committed",
                    EventKind::FactCommitted(FactCommittedData {
                        fact_id: fact_id.to_string(),
                        version: fact.version.clone(),
                        change: FactChange::Noop,
                        last_verified: now,
                        source_trace: Some(self.trace_id.clone()),
                    }),
                )?;
                trace_event_ids.push(id);
            }
            (true, FactStatus::Retired) => {
                note = Some("事实已 retired（终态），探针通过也不迁移".into());
            }
            (false, FactStatus::Verified) => {
                let reason = format!("探针不一致: {}", outcome.detail().unwrap_or("探针未通过"));
                self.facts.mark_stale(fact_id, &reason, "probe-runner")?;
                suspects = self.caps.mark_suspect_by_fact(fact_id, &reason)?;
                let id = self.append(
                    fact_id.to_string(),
                    "fact.stale",
                    EventKind::FactStale(FactStaleData {
                        fact_id: fact_id.to_string(),
                        expected: fact.value.clone(),
                        observed: serde_json::json!({
                            "summary": outcome.observed_summary,
                            "sha256": outcome.observed_sha256,
                        }),
                        detected_at: now,
                        evidence_hash: outcome.observed_sha256.clone(),
                        dependent: suspects.clone(),
                    }),
                )?;
                trace_event_ids.push(id);
            }
            (false, _) => {
                note = Some("探针未通过且事实本就未 verified：保持原状态，仅留痕".into());
            }
        }

        let after = self.facts.current(fact_id)?.status;
        Ok(CycleReport {
            fact_id: fact_id.to_string(),
            before,
            after,
            outcome,
            suspects,
            trace_event_ids,
            note,
        })
    }

    fn event_id(&mut self, fact_id: &str, tag: &str) -> String {
        self.seq += 1;
        format!(
            "ev-{fact_id}-{tag}-{}-{}",
            Utc::now().timestamp_millis(),
            self.seq
        )
    }

    fn append(&mut self, fact_id: String, tag: &str, kind: EventKind) -> Result<String> {
        let id = self.event_id(&fact_id, tag);
        self.append_with_id(&id, &fact_id, kind)?;
        Ok(id)
    }

    fn append_with_id(&mut self, id: &str, fact_id: &str, kind: EventKind) -> Result<()> {
        let mono = Utc::now().timestamp_millis().try_into().unwrap_or(u64::MAX);
        let event = TraceEvent {
            event_id: id.to_string(),
            ts_wall: Utc::now(),
            ts_mono_ms: mono,
            trace_id: Some(self.trace_id.clone()),
            task_id: None,
            session_id: None,
            actor: Actor::Daemon,
            host: self.host.clone(),
            schema_version: SCHEMA_VERSION.into(),
            semconv_version: SEMCONV_VERSION.into(),
            trust: Trust::Trusted,
            kind,
        };
        let _ = fact_id;
        match self.trace.append(&event)? {
            dendro_store::AppendOutcome::Appended => Ok(()),
            dendro_store::AppendOutcome::Duplicate => {
                Err(StoreError::Conflict(format!("trace 事件 id 冲突: {id}")))
            }
        }
    }
}

fn probe_ref(probe: &Probe) -> String {
    format!("{}#{}", probe.kind, &sha256_hex(&probe.spec)[..12])
}

fn detect_host() -> String {
    if let Ok(name) = std::fs::read_to_string("/etc/hostname") {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    std::env::var("HOSTNAME").unwrap_or_else(|_| "localhost".into())
}

/// 生成占位 `evidence.output_hash`：首次探针输出前用 spec 哈希满足 64 位十六进制契约；
/// 探针跑过后由事件里的 `evidence_hash` 承载真实观测哈希。
pub fn placeholder_output_hash(probe: &Probe) -> String {
    sha256_hex(&format!("{}:{}", probe.kind, probe.spec))
}

/// 便捷构造：一条 `proposed` 状态的事实（探针 / 断言由调用方给定）。
pub fn proposed_fact(
    id: &str,
    subject: &str,
    predicate: &str,
    value: serde_json::Value,
    probe: Probe,
) -> Fact {
    Fact {
        id: id.to_string(),
        version: String::new(),
        subject: subject.to_string(),
        predicate: predicate.to_string(),
        value,
        evidence: dendro_proto::FactEvidence {
            output_hash: placeholder_output_hash(&probe),
            trace_id: None,
        },
        status: FactStatus::Proposed,
        trust: Trust::Trusted,
        source: FactSource::Probe,
        last_verified: None,
        lineage: dendro_proto::FactLineage {
            task_id: None,
            step_id: None,
            created_at: Utc::now().date_naive(),
        },
        notes: None,
        probe,
    }
}

/// demo / 测试用的确定性探针构造。
pub fn probe(kind: &str, spec: &str, parse: Option<&str>) -> Probe {
    Probe {
        kind: kind.to_string(),
        spec: spec.to_string(),
        timeout_ms: Some(5000),
        parse: parse.map(str::to_string),
    }
}

/// 数据根目录布局说明用：`<root>/facts`、`<root>/caps`、`<root>/trace.jsonl`。
pub fn trace_file(root: &Path) -> PathBuf {
    root.join("trace.jsonl")
}
