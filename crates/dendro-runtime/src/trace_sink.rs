//! 公共 trace 写入器（K2 审计纪律）：事件 id 生成 / 去重冲突上报 / 公共字段填充。
//!
//! `FactCycle` 与 `ReasoningStep` 共用；只复用现有 28 种事件标签，不新造标签。

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use dendro_proto::{Actor, EventKind, TraceEvent, Trust, SCHEMA_VERSION, SEMCONV_VERSION};
use dendro_store::{Result, StoreError, TraceStore};

pub struct TraceSink {
    trace: TraceStore,
    host: String,
    trace_id: String,
    seq: u64,
    /// 同文件多写入者（H.4 双写入者 / Ledger+Reviewer）同一毫秒各自从 seq=1 起计，
    /// 必须带实例盐，否则 subject+tag 相同即撞 id。
    salt: String,
}

fn sink_salt() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    format!(
        "{:x}{:x}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    )
}

impl TraceSink {
    pub fn open(path: impl Into<PathBuf>, id_prefix: &str) -> Result<Self> {
        Ok(Self {
            trace: TraceStore::open(path)?,
            host: detect_host(),
            trace_id: format!(
                "{id_prefix}-{}-{}",
                std::process::id(),
                Utc::now().timestamp_millis()
            ),
            seq: 0,
            salt: sink_salt(),
        })
    }

    pub fn trace(&self) -> &TraceStore {
        &self.trace
    }

    pub fn path(&self) -> &Path {
        self.trace.path()
    }

    pub fn trace_id(&self) -> &str {
        &self.trace_id
    }

    pub fn event_id(&mut self, subject: &str, tag: &str) -> String {
        self.seq += 1;
        let subject = if subject.trim().is_empty() {
            "anon"
        } else {
            subject.trim()
        };
        format!(
            "ev-{subject}-{tag}-{}-{}-{}",
            Utc::now().timestamp_millis(),
            self.salt,
            self.seq
        )
    }

    pub fn append(&mut self, subject: &str, tag: &str, kind: EventKind) -> Result<String> {
        let id = self.event_id(subject, tag);
        self.append_with_id(&id, kind)?;
        Ok(id)
    }

    /// 以事件真实发生时刻落盘（如日志自带时间戳的摩擦事件）。
    pub fn append_at(
        &mut self,
        subject: &str,
        tag: &str,
        ts_wall: DateTime<Utc>,
        kind: EventKind,
    ) -> Result<String> {
        let id = self.event_id(subject, tag);
        self.append_full(&id, ts_wall, None, kind)?;
        Ok(id)
    }

    pub fn append_with_id(&mut self, id: &str, kind: EventKind) -> Result<()> {
        self.append_full(id, Utc::now(), None, kind)
    }

    /// `task.*` 事件必须带 task_id（trace 校验口径）；H.8 主循环用 subject 兼作 task_id。
    pub fn append_task(
        &mut self,
        subject: &str,
        task_id: &str,
        tag: &str,
        kind: EventKind,
    ) -> Result<String> {
        let id = self.event_id(subject, tag);
        self.append_full(&id, Utc::now(), Some(task_id.to_string()), kind)?;
        Ok(id)
    }

    fn append_full(
        &mut self,
        id: &str,
        ts_wall: DateTime<Utc>,
        task_id: Option<String>,
        kind: EventKind,
    ) -> Result<()> {
        let mono = ts_wall.timestamp_millis().try_into().unwrap_or(u64::MAX);
        let event = TraceEvent {
            event_id: id.to_string(),
            ts_wall,
            ts_mono_ms: mono,
            trace_id: Some(self.trace_id.clone()),
            task_id,
            session_id: None,
            actor: Actor::Daemon,
            host: self.host.clone(),
            schema_version: SCHEMA_VERSION.into(),
            semconv_version: SEMCONV_VERSION.into(),
            trust: Trust::Trusted,
            kind,
        };
        match self.trace.append(&event)? {
            dendro_store::AppendOutcome::Appended => Ok(()),
            dendro_store::AppendOutcome::Duplicate => {
                Err(StoreError::Conflict(format!("trace 事件 id 冲突: {id}")))
            }
        }
    }
}

pub(crate) fn detect_host() -> String {
    if let Ok(name) = std::fs::read_to_string("/etc/hostname") {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    std::env::var("HOSTNAME").unwrap_or_else(|_| "localhost".into())
}
