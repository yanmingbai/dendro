//! 事实库（docs/03 E.1）：稳定 id + 断言哈希版本化 + append-only 审计。
//!
//! 布局：`<root>/<id>/versions/<assertion_hash>.json`、`<root>/<id>/current`、`<root>/<id>/audit.jsonl`。
//! 写入纪律：探针通过且断言未变 → NOOP，只刷 `last_verified`，不产生新版本；
//! 断言或探针变更 → 新版本（须先以 `proposed` 入库）；状态变化走 `verify` / `mark_stale` / `retire`。
//! 每次状态变化由上层写 `fact.*` trace 事件（docs/04 §3），本层只保证审计留痕。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use dendro_proto::{Fact, FactSource, FactStatus, Trust};
use serde::Serialize;

use crate::error::{Result, StoreError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FactPutOutcome {
    /// 新事实入库。
    Stored,
    /// 断言或探针变更 → 新版本。
    Versioned,
    /// 断言未变：不产生新版本，只刷 `last_verified`（E.1 NOOP）。
    Noop,
}

#[derive(Serialize)]
struct AuditRec<'a> {
    op: &'a str,
    version: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<FactStatus>,
    at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    by: Option<&'a str>,
}

pub struct FactStore {
    root: PathBuf,
}

impl FactStore {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    fn fact_dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    fn version_dir(&self, id: &str) -> PathBuf {
        self.fact_dir(id).join("versions")
    }

    fn version_file(&self, id: &str, version: &str) -> PathBuf {
        self.version_dir(id).join(format!("{version}.json"))
    }

    fn current_file(&self, id: &str) -> PathBuf {
        self.fact_dir(id).join("current")
    }

    fn audit_file(&self, id: &str) -> PathBuf {
        self.fact_dir(id).join("audit.jsonl")
    }

    /// 写入断言；新断言必须以 `proposed` 入库，探针通过后由 `verify` 转 `verified`（propose–probe–commit）。
    pub fn put(&mut self, fact: &Fact) -> Result<FactPutOutcome> {
        let hash = fact.assertion_hash();
        let mut stored = fact.clone();
        stored.version = hash.clone();
        let violations = stored.validate();
        if !violations.is_empty() {
            return Err(StoreError::invalid(format!("事实 {}", fact.id), violations));
        }

        if let Ok(current) = self.current(&fact.id) {
            if current.assertion_hash() == hash {
                if current.status != fact.status {
                    return Err(StoreError::Conflict(format!(
                        "事实 {} 状态变化请走 verify / mark_stale / retire（E.1）",
                        fact.id
                    )));
                }
                if current.status == FactStatus::Verified {
                    // NOOP：只刷 last_verified，其余字段沿用当前版本（禁止整块重写）。
                    let mut refreshed = current.clone();
                    refreshed.last_verified = fact.last_verified;
                    self.write_version(&refreshed)?;
                    self.audit(
                        AuditRec {
                            op: "noop",
                            version: &hash,
                            status: Some(refreshed.status),
                            at: Utc::now(),
                            reason: None,
                            by: None,
                        },
                        &fact.id,
                    )?;
                }
                return Ok(FactPutOutcome::Noop);
            }
        }

        if fact.status != FactStatus::Proposed {
            return Err(StoreError::Conflict(format!(
                "事实 {} 的新断言必须以 proposed 入库，探针通过后再 verify（E.1）",
                fact.id
            )));
        }
        if self.version_file(&fact.id, &hash).exists() {
            return Err(StoreError::Conflict(format!(
                "事实 {} 版本 {hash} 已存在，禁止覆盖（E.1）",
                fact.id
            )));
        }

        self.write_version(&stored)?;
        fs::write(self.current_file(&fact.id), &hash)?;
        self.audit(
            AuditRec {
                op: "put",
                version: &hash,
                status: Some(stored.status),
                at: Utc::now(),
                reason: None,
                by: None,
            },
            &fact.id,
        )?;
        Ok(if self.history(&fact.id)?.len() > 1 {
            FactPutOutcome::Versioned
        } else {
            FactPutOutcome::Stored
        })
    }

    /// 人工确认转写（宪法 A11）：untrusted 事实经人类确认后 `source=human`，才允许 `verify`。
    pub fn confirm_by_human(&mut self, id: &str, by: &str) -> Result<Fact> {
        let mut fact = self.current(id)?;
        if fact.trust != Trust::Untrusted || fact.source == FactSource::Human {
            return Err(StoreError::IllegalTransition(format!(
                "事实 {id} 无需人工确认（trust={:?}, source={:?}）",
                fact.trust, fact.source
            )));
        }
        fact.source = FactSource::Human;
        self.commit_status(&fact, "confirm", None, Some(by))?;
        Ok(fact)
    }

    /// 探针通过 → `verified`（调用方负责探针已通过；store 只校验契约不变量）。
    pub fn verify(&mut self, id: &str, at: DateTime<Utc>, by: &str) -> Result<Fact> {
        let mut fact = self.current(id)?;
        if !matches!(fact.status, FactStatus::Proposed | FactStatus::Stale) {
            return Err(StoreError::IllegalTransition(format!(
                "事实 {id}: {:?} → verified（E.1）",
                fact.status
            )));
        }
        fact.status = FactStatus::Verified;
        fact.last_verified = Some(at);
        self.commit_status(&fact, "verify", None, Some(by))?;
        Ok(fact)
    }

    /// 探针结果与断言不一致 → `stale`：依赖它的能力 / 计划不得再把它当前提依据。
    pub fn mark_stale(&mut self, id: &str, reason: &str, by: &str) -> Result<Fact> {
        let mut fact = self.current(id)?;
        if fact.status != FactStatus::Verified {
            return Err(StoreError::IllegalTransition(format!(
                "事实 {id}: {:?} → stale（E.1）",
                fact.status
            )));
        }
        fact.status = FactStatus::Stale;
        self.commit_status(&fact, "stale", Some(reason), Some(by))?;
        Ok(fact)
    }

    pub fn retire(&mut self, id: &str, reason: &str, by: &str) -> Result<Fact> {
        let mut fact = self.current(id)?;
        if fact.status == FactStatus::Retired {
            return Err(StoreError::IllegalTransition(format!(
                "事实 {id} 已 retired（终态）"
            )));
        }
        fact.status = FactStatus::Retired;
        self.commit_status(&fact, "retire", Some(reason), Some(by))?;
        Ok(fact)
    }

    fn commit_status(
        &self,
        fact: &Fact,
        op: &str,
        reason: Option<&str>,
        by: Option<&str>,
    ) -> Result<()> {
        let violations = fact.validate();
        if !violations.is_empty() {
            return Err(StoreError::invalid(
                format!("事实 {} 状态变更为 {:?}", fact.id, fact.status),
                violations,
            ));
        }
        self.write_version(fact)?;
        self.audit(
            AuditRec {
                op,
                version: &fact.version,
                status: Some(fact.status),
                at: Utc::now(),
                reason,
                by,
            },
            &fact.id,
        )
    }

    fn write_version(&self, fact: &Fact) -> Result<()> {
        fs::create_dir_all(self.version_dir(&fact.id))?;
        fs::write(
            self.version_file(&fact.id, &fact.version),
            serde_json::to_vec_pretty(fact)?,
        )?;
        Ok(())
    }

    pub fn get(&self, id: &str, version: &str) -> Result<Fact> {
        let bytes = fs::read(self.version_file(id, version))
            .map_err(|_| StoreError::NotFound(format!("事实 {id}@{version}")))?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub fn current(&self, id: &str) -> Result<Fact> {
        let pointer = fs::read_to_string(self.current_file(id))
            .map_err(|_| StoreError::NotFound(format!("事实 {id} 无当前版本")))?;
        self.get(id, pointer.trim())
    }

    /// 按首次写入顺序返回版本列表（来自审计日志）。
    pub fn history(&self, id: &str) -> Result<Vec<String>> {
        let text = match fs::read_to_string(self.audit_file(id)) {
            Ok(t) => t,
            Err(_) => return Ok(Vec::new()),
        };
        let mut versions: Vec<String> = Vec::new();
        for line in text.lines() {
            let Ok(rec) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            if rec["op"] != "put" {
                continue;
            }
            if let Some(v) = rec["version"].as_str() {
                if !versions.iter().any(|x| x == v) {
                    versions.push(v.to_string());
                }
            }
        }
        Ok(versions)
    }

    pub fn ids(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                if let Some(name) = entry.file_name().to_str() {
                    out.push(name.to_string());
                }
            }
        }
        out.sort();
        Ok(out)
    }

    pub fn audit_path(&self, id: &str) -> PathBuf {
        self.audit_file(id)
    }

    fn audit(&self, rec: AuditRec<'_>, id: &str) -> Result<()> {
        fs::create_dir_all(self.fact_dir(id))?;
        let mut line = serde_json::to_string(&rec)?;
        line.push('\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.audit_file(id))?;
        file.write_all(line.as_bytes())?;
        file.flush()?;
        Ok(())
    }
}

impl AsRef<Path> for FactStore {
    fn as_ref(&self) -> &Path {
        &self.root
    }
}
