//! 静态工具登记（docs/03 G，v2.1）：宿主工具清单的只读登记，
//! 不占能力库容量、不参与进化；单文件 JSON 落盘（临时文件 + rename 原子写）。
//!
//! 去重口径：同 id 同内容哈希 → `Duplicate`（幂等）；同 id 内容变更 → `Updated`（当前态覆盖）。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use dendro_proto::ToolEntry;

use crate::error::{Result, StoreError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolPutOutcome {
    Stored,
    /// 同 id 内容变更：当前态覆盖。
    Updated,
    /// 同 id 同内容哈希：幂等，不落盘。
    Duplicate,
}

pub struct ToolRegistry {
    path: PathBuf,
    tools: BTreeMap<String, ToolEntry>,
}

impl ToolRegistry {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        if let Some(dir) = path.parent() {
            if !dir.as_os_str().is_empty() {
                fs::create_dir_all(dir)?;
            }
        }
        let mut registry = Self {
            path,
            tools: BTreeMap::new(),
        };
        registry.load()?;
        Ok(registry)
    }

    fn load(&mut self) -> Result<()> {
        if !self.path.exists() {
            return Ok(());
        }
        let bytes = fs::read(&self.path)?;
        let entries: Vec<ToolEntry> = serde_json::from_slice(&bytes)
            .map_err(|e| StoreError::Conflict(format!("工具登记表无法解析: {e}")))?;
        for entry in entries {
            let violations = entry.validate();
            if !violations.is_empty() {
                return Err(StoreError::invalid(
                    format!("工具 {}", entry.id),
                    violations,
                ));
            }
            self.tools.insert(entry.id.clone(), entry);
        }
        Ok(())
    }

    fn save(&self) -> Result<()> {
        let entries: Vec<&ToolEntry> = self.tools.values().collect();
        let tmp = self
            .path
            .with_file_name(format!(".{}.tmp", self.file_name()));
        fs::write(&tmp, serde_json::to_vec_pretty(&entries)?)?;
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "tools.json".into())
    }

    pub fn register(&mut self, entry: &ToolEntry) -> Result<ToolPutOutcome> {
        let violations = entry.validate();
        if !violations.is_empty() {
            return Err(StoreError::invalid(
                format!("工具 {}", entry.id),
                violations,
            ));
        }
        if let Some(existing) = self.tools.get(&entry.id) {
            if existing.content_hash() == entry.content_hash() {
                return Ok(ToolPutOutcome::Duplicate);
            }
            self.tools.insert(entry.id.clone(), entry.clone());
            self.save()?;
            return Ok(ToolPutOutcome::Updated);
        }
        self.tools.insert(entry.id.clone(), entry.clone());
        self.save()?;
        Ok(ToolPutOutcome::Stored)
    }

    pub fn get(&self, id: &str) -> Option<&ToolEntry> {
        self.tools.get(id)
    }

    /// 全部登记条目（按 id 升序）。
    pub fn list(&self) -> Vec<&ToolEntry> {
        self.tools.values().collect()
    }

    pub fn ids(&self) -> Vec<String> {
        self.tools.keys().cloned().collect()
    }

    pub fn len(&self) -> usize {
        self.tools.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}
