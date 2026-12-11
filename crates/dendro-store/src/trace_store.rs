//! Append-only JSONL trace 存储（docs/04 §1）。
//!
//! 文件只追加、从不改写；`event_id` 去重（打开时回放、写入时拒绝重复）。

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use dendro_proto::{TraceEvent, TraceQuery};

use crate::error::{Result, StoreError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendOutcome {
    Appended,
    Duplicate,
}

pub struct TraceStore {
    path: PathBuf,
    events: Vec<TraceEvent>,
    ids: HashSet<String>,
}

impl TraceStore {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        if let Some(dir) = path.parent() {
            if !dir.as_os_str().is_empty() {
                fs::create_dir_all(dir)?;
            }
        }
        let mut store = Self {
            path,
            events: Vec::new(),
            ids: HashSet::new(),
        };
        store.load()?;
        Ok(store)
    }

    fn load(&mut self) -> Result<()> {
        if !self.path.exists() {
            return Ok(());
        }
        let file = File::open(&self.path)?;
        for (lineno, line) in BufReader::new(file).lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let ev: TraceEvent = serde_json::from_str(&line).map_err(|e| {
                StoreError::Conflict(format!("trace 第 {} 行无法解析: {e}", lineno + 1))
            })?;
            let violations = ev.validate();
            if !violations.is_empty() {
                return Err(StoreError::invalid(
                    format!("trace 第 {} 行（{}）", lineno + 1, ev.event_id),
                    violations,
                ));
            }
            if self.ids.insert(ev.event_id.clone()) {
                self.events.push(ev);
            }
        }
        Ok(())
    }

    pub fn append(&mut self, ev: &TraceEvent) -> Result<AppendOutcome> {
        let violations = ev.validate();
        if !violations.is_empty() {
            return Err(StoreError::invalid(
                format!("trace 事件 {}", ev.event_id),
                violations,
            ));
        }
        if self.ids.contains(&ev.event_id) {
            return Ok(AppendOutcome::Duplicate);
        }
        let mut line = serde_json::to_string(ev)?;
        line.push('\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        file.write_all(line.as_bytes())?;
        file.flush()?;
        self.ids.insert(ev.event_id.clone());
        self.events.push(ev.clone());
        Ok(AppendOutcome::Appended)
    }

    pub fn query(&self, q: &TraceQuery) -> Vec<&TraceEvent> {
        let mut out: Vec<&TraceEvent> = self.events.iter().filter(|e| q.matches(e)).collect();
        if let Some(limit) = q.limit {
            out.truncate(limit);
        }
        out
    }

    pub fn all(&self) -> &[TraceEvent] {
        &self.events
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}
