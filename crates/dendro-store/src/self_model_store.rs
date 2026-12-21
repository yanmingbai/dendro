//! 自我模型（docs/03 E.2）：派生快照，append-only，只写 derived 视图，不回写源对象。
//!
//! 同 window + 同 trace 必须同结果（可复算）：同 window 重复写入内容一致视为幂等，
//! 内容不一致直接判冲突。

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use dendro_proto::SelfModel;

use crate::error::{Result, StoreError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutOutcome {
    Stored,
    /// 同 window 同内容：幂等。
    Duplicate,
}

pub struct SelfModelStore {
    path: PathBuf,
    models: Vec<SelfModel>,
}

impl SelfModelStore {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        if let Some(dir) = path.parent() {
            if !dir.as_os_str().is_empty() {
                fs::create_dir_all(dir)?;
            }
        }
        let mut store = Self {
            path,
            models: Vec::new(),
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
            let model: SelfModel = serde_json::from_str(&line).map_err(|e| {
                StoreError::Conflict(format!("SelfModel 日志第 {} 行无法解析: {e}", lineno + 1))
            })?;
            let violations = model.validate();
            if !violations.is_empty() {
                return Err(StoreError::invalid(
                    format!("SelfModel 日志第 {} 行（{}）", lineno + 1, model.id),
                    violations,
                ));
            }
            self.models.push(model);
        }
        Ok(())
    }

    pub fn put(&mut self, model: &SelfModel) -> Result<PutOutcome> {
        let violations = model.validate();
        if !violations.is_empty() {
            return Err(StoreError::invalid(
                format!("SelfModel {}", model.id),
                violations,
            ));
        }
        if let Some(existing) = self
            .models
            .iter()
            .find(|m| m.id == model.id && m.source_window == model.source_window)
        {
            if existing == model {
                return Ok(PutOutcome::Duplicate);
            }
            return Err(StoreError::Conflict(format!(
                "SelfModel {} 同 window 派生结果不一致，违反可复算（E.2）",
                model.id
            )));
        }
        let mut line = serde_json::to_string(model)?;
        line.push('\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        file.write_all(line.as_bytes())?;
        file.flush()?;
        self.models.push(model.clone());
        Ok(PutOutcome::Stored)
    }

    /// 该 id 最近一次派生的快照。
    pub fn latest(&self, id: &str) -> Result<&SelfModel> {
        self.models
            .iter()
            .rev()
            .find(|m| m.id == id)
            .ok_or_else(|| StoreError::NotFound(format!("SelfModel {id}")))
    }

    pub fn all(&self) -> &[SelfModel] {
        &self.models
    }

    pub fn len(&self) -> usize {
        self.models.len()
    }

    pub fn is_empty(&self) -> bool {
        self.models.is_empty()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}
