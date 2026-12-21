//! 决策记录（docs/03 E.4）：`decisions.jsonl` append-only，永久保留，不随 trace 90 天归档。
//!
//! 只提供追加与读取；不提供删除或改写（K2 审计）。每次生效的变更写一条，
//! 可经 `decision_id` 回溯提案、门禁结果、回滚点与批准者。

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use dendro_proto::DecisionRecord;

use crate::error::{Result, StoreError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutOutcome {
    Stored,
    /// 同 decision_id：幂等，不重复写。
    Duplicate,
}

pub struct DecisionStore {
    path: PathBuf,
    records: Vec<DecisionRecord>,
    ids: HashSet<String>,
}

impl DecisionStore {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        if let Some(dir) = path.parent() {
            if !dir.as_os_str().is_empty() {
                fs::create_dir_all(dir)?;
            }
        }
        let mut store = Self {
            path,
            records: Vec::new(),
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
            let rec: DecisionRecord = serde_json::from_str(&line).map_err(|e| {
                StoreError::Conflict(format!("决策日志第 {} 行无法解析: {e}", lineno + 1))
            })?;
            let violations = rec.validate();
            if !violations.is_empty() {
                return Err(StoreError::invalid(
                    format!("决策日志第 {} 行（{}）", lineno + 1, rec.decision_id),
                    violations,
                ));
            }
            if self.ids.insert(rec.decision_id.clone()) {
                self.records.push(rec);
            }
        }
        Ok(())
    }

    pub fn put(&mut self, rec: &DecisionRecord) -> Result<PutOutcome> {
        let violations = rec.validate();
        if !violations.is_empty() {
            return Err(StoreError::invalid(
                format!("决策记录 {}", rec.decision_id),
                violations,
            ));
        }
        if self.ids.contains(&rec.decision_id) {
            return Ok(PutOutcome::Duplicate);
        }
        let mut line = serde_json::to_string(rec)?;
        line.push('\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        file.write_all(line.as_bytes())?;
        file.flush()?;
        self.ids.insert(rec.decision_id.clone());
        self.records.push(rec.clone());
        Ok(PutOutcome::Stored)
    }

    pub fn get(&self, decision_id: &str) -> Result<&DecisionRecord> {
        self.records
            .iter()
            .find(|r| r.decision_id == decision_id)
            .ok_or_else(|| StoreError::NotFound(format!("决策记录 {decision_id}")))
    }

    pub fn all(&self) -> &[DecisionRecord] {
        &self.records
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}
