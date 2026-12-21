//! 算力档位（docs/03 E.3）：人类维护 + 探针刷新 `last_verified`。
//!
//! 布局：`<root>/<id>.json`（当前态）+ `<root>/audit.jsonl`（append-only 变更审计）。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use dendro_proto::{Availability, ComputeProfile};
use serde::Serialize;

use crate::error::{Result, StoreError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutOutcome {
    Stored,
    /// 内容未变：幂等，不重复写。
    Duplicate,
}

#[derive(Serialize)]
struct AuditRec<'a> {
    op: &'a str,
    id: &'a str,
    at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    availability: Option<Availability>,
    #[serde(skip_serializing_if = "Option::is_none")]
    by: Option<&'a str>,
}

pub struct ComputeProfileStore {
    root: PathBuf,
}

impl ComputeProfileStore {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    fn profile_file(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.json"))
    }

    fn audit_file(&self) -> PathBuf {
        self.root.join("audit.jsonl")
    }

    pub fn put(&mut self, profile: &ComputeProfile) -> Result<PutOutcome> {
        let violations = profile.validate();
        if !violations.is_empty() {
            return Err(StoreError::invalid(
                format!("ComputeProfile {}", profile.id),
                violations,
            ));
        }
        if let Ok(existing) = self.get(&profile.id) {
            if existing == *profile {
                return Ok(PutOutcome::Duplicate);
            }
        }
        fs::write(
            self.profile_file(&profile.id),
            serde_json::to_vec_pretty(profile)?,
        )?;
        self.audit(AuditRec {
            op: "put",
            id: &profile.id,
            at: Utc::now(),
            availability: Some(profile.availability),
            by: None,
        })?;
        Ok(PutOutcome::Stored)
    }

    /// 探针刷新：更新 `last_verified` 与可用性（E.3）。
    pub fn refresh(
        &mut self,
        id: &str,
        at: DateTime<Utc>,
        availability: Availability,
        by: &str,
    ) -> Result<ComputeProfile> {
        let mut profile = self.get(id)?;
        profile.last_verified = at;
        profile.availability = availability;
        let violations = profile.validate();
        if !violations.is_empty() {
            return Err(StoreError::invalid(
                format!("ComputeProfile {id} 探针刷新"),
                violations,
            ));
        }
        fs::write(self.profile_file(id), serde_json::to_vec_pretty(&profile)?)?;
        self.audit(AuditRec {
            op: "probe",
            id,
            at: Utc::now(),
            availability: Some(availability),
            by: Some(by),
        })?;
        Ok(profile)
    }

    pub fn get(&self, id: &str) -> Result<ComputeProfile> {
        let bytes = fs::read(self.profile_file(id))
            .map_err(|_| StoreError::NotFound(format!("ComputeProfile {id}")))?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub fn ids(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if let Some(id) = name.strip_suffix(".json") {
                out.push(id.to_string());
            }
        }
        out.sort();
        Ok(out)
    }

    pub fn audit_path(&self) -> PathBuf {
        self.audit_file()
    }

    fn audit(&self, rec: AuditRec<'_>) -> Result<()> {
        let mut line = serde_json::to_string(&rec)?;
        line.push('\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.audit_file())?;
        file.write_all(line.as_bytes())?;
        file.flush()?;
        Ok(())
    }
}

impl AsRef<Path> for ComputeProfileStore {
    fn as_ref(&self) -> &Path {
        &self.root
    }
}
