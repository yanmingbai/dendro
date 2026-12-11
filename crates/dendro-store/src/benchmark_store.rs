//! 基准集存储：按名称保存 / 读取 / 列举（docs/04 §13）。
//!
//! 保存前强制 `BenchmarkSet::validate()`（三分割泄漏与 fixture 三要素）。

use std::fs;
use std::path::PathBuf;

use dendro_proto::{BenchmarkSet, CanaryPartition};

use crate::error::{Result, StoreError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchSummary {
    pub name: String,
    pub select: usize,
    pub holdout: usize,
    pub canary: usize,
    pub holdout_ready: bool,
    pub gate_ready: bool,
}

pub struct BenchmarkStore {
    root: PathBuf,
}

impl BenchmarkStore {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    fn path_for(&self, name: &str) -> PathBuf {
        self.root.join(format!("{name}.json"))
    }

    fn check_name(name: &str) -> Result<()> {
        let ok = !name.is_empty()
            && !name.starts_with('.')
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if ok {
            Ok(())
        } else {
            Err(StoreError::Conflict(format!(
                "基准集名称非法: {name:?}（仅字母数字 / - / _）"
            )))
        }
    }

    pub fn save(&self, name: &str, set: &BenchmarkSet) -> Result<()> {
        Self::check_name(name)?;
        let violations = set.validate();
        if !violations.is_empty() {
            return Err(StoreError::invalid(format!("基准集 {name}"), violations));
        }
        let tmp = self.root.join(format!(".{name}.json.tmp"));
        fs::write(&tmp, serde_json::to_vec_pretty(set)?)?;
        fs::rename(&tmp, self.path_for(name))?;
        Ok(())
    }

    pub fn load(&self, name: &str) -> Result<BenchmarkSet> {
        Self::check_name(name)?;
        let bytes = fs::read(self.path_for(name))
            .map_err(|_| StoreError::NotFound(format!("基准集 {name}")))?;
        let set: BenchmarkSet = serde_json::from_slice(&bytes)?;
        let violations = set.validate();
        if !violations.is_empty() {
            return Err(StoreError::invalid(format!("基准集 {name}"), violations));
        }
        Ok(set)
    }

    pub fn list(&self) -> Result<Vec<BenchSummary>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(set) = self.load(name) else {
                continue;
            };
            let canary = match &set.canary {
                CanaryPartition::Fraction(_) => 0,
                CanaryPartition::Items(items) => items.len(),
            };
            out.push(BenchSummary {
                name: name.to_string(),
                select: set.select.len(),
                holdout: set.holdout.len(),
                canary,
                holdout_ready: set.holdout_ready(),
                gate_ready: set.gate_ready(),
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }
}
