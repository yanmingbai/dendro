//! 能力库：内容哈希版本化、当前指针、历史与回滚、容量与 Gate0（docs/03 A.1 / A.2）。
//!
//! 布局：`<root>/<id>/versions/<hash>.json`、`<root>/<id>/current`、`<root>/<id>/audit.jsonl`。

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use dendro_proto::{Capability, CapabilityStatus, CapacityTrio, PolicyConfig};
use serde::Serialize;

use crate::error::{Result, StoreError};

/// active + shadow 安全上限（docs/03 A.2 / E.5）：只控方差不控均值，主控为容量三件套。
/// 运行期实际阈值来自注入的 `PolicyConfig::capability_active_limit`（docs/03 F）。
pub const CAPACITY_LIMIT: usize = dendro_proto::CAPACITY_SAFETY_CAP;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutOutcome {
    Stored,
    /// 同 id 同内容哈希：幂等，不重复写。
    Duplicate,
}

#[derive(Serialize)]
struct AuditRec<'a> {
    op: &'a str,
    version: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<CapabilityStatus>,
    at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    by: Option<&'a str>,
}

pub struct CapabilityStore {
    root: PathBuf,
    policy: PolicyConfig,
}

impl CapabilityStore {
    /// 兼容入口：等价于 `with_policy(root, PolicyConfig::default())`。
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        Self::with_policy(root, PolicyConfig::default())
    }

    /// 注入元参数配置（docs/03 F）；非法配置拒绝打开。
    pub fn with_policy(root: impl Into<PathBuf>, policy: PolicyConfig) -> Result<Self> {
        let violations = policy.validate();
        if !violations.is_empty() {
            return Err(StoreError::invalid("PolicyConfig", violations));
        }
        let root = root.into();
        fs::create_dir_all(&root)?;
        Ok(Self { root, policy })
    }

    pub fn policy(&self) -> &PolicyConfig {
        &self.policy
    }

    fn write_durable(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        let mut file = File::create(path)?;
        file.write_all(bytes)?;
        if self.policy.fsync_on_write {
            file.sync_all()?;
        } else {
            file.flush()?;
        }
        Ok(())
    }

    fn cap_dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    fn version_dir(&self, id: &str) -> PathBuf {
        self.cap_dir(id).join("versions")
    }

    fn current_file(&self, id: &str) -> PathBuf {
        self.cap_dir(id).join("current")
    }

    fn audit_file(&self, id: &str) -> PathBuf {
        self.cap_dir(id).join("audit.jsonl")
    }

    pub fn put(&mut self, cap: &Capability) -> Result<PutOutcome> {
        let violations = cap.validate();
        if !violations.is_empty() {
            return Err(StoreError::invalid(format!("能力 {}", cap.id), violations));
        }
        let hash = cap.content_hash();
        let version_file = self.version_dir(&cap.id).join(format!("{hash}.json"));
        if version_file.exists() {
            return Ok(PutOutcome::Duplicate);
        }
        if cap.status.counts_capacity()
            && self
                .current(&cap.id)
                .map(|c| !c.status.counts_capacity())
                .unwrap_or(true)
            && self.capacity_used()? >= self.policy.capability_active_limit
        {
            return Err(StoreError::Capacity(format!(
                "active+shadow 已达安全上限 {}（docs/03 A.2）",
                self.policy.capability_active_limit
            )));
        }
        self.gate0(cap)?;

        let mut stored = cap.clone();
        stored.version = hash.clone();
        fs::create_dir_all(self.version_dir(&cap.id))?;
        self.write_durable(&version_file, &serde_json::to_vec_pretty(&stored)?)?;
        self.write_durable(&self.current_file(&cap.id), hash.as_bytes())?;
        self.audit(
            AuditRec {
                op: "put",
                version: &hash,
                status: Some(stored.status),
                at: Utc::now(),
                reason: None,
                by: None,
            },
            &cap.id,
        )?;
        Ok(PutOutcome::Stored)
    }

    /// Gate0：同 id 同哈希幂等（在上层处理）；active 能力之间意图与效果重复即拒绝。
    fn gate0(&self, cap: &Capability) -> Result<()> {
        if cap.status != CapabilityStatus::Active {
            return Ok(());
        }
        for other_id in self.ids()? {
            if other_id == cap.id {
                continue;
            }
            let Ok(other) = self.current(&other_id) else {
                continue;
            };
            if other.status != CapabilityStatus::Active {
                continue;
            }
            let same_intent = other.intent.iter().any(|i| cap.intent.contains(i));
            if same_intent && other.effects == cap.effects {
                return Err(StoreError::Conflict(format!(
                    "Gate0：能力 {} 与 {} 意图与效果重复",
                    cap.id, other_id
                )));
            }
        }
        Ok(())
    }

    pub fn get(&self, id: &str, version: &str) -> Result<Capability> {
        let path = self.version_dir(id).join(format!("{version}.json"));
        let bytes =
            fs::read(&path).map_err(|_| StoreError::NotFound(format!("能力 {id}@{version}")))?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub fn current(&self, id: &str) -> Result<Capability> {
        let pointer = fs::read_to_string(self.current_file(id))
            .map_err(|_| StoreError::NotFound(format!("能力 {id} 无当前版本")))?;
        self.get(id, pointer.trim())
    }

    /// 按首次写入顺序返回版本列表（来自审计日志，回滚不产生新版本）。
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

    pub fn set_status(&mut self, id: &str, version: &str, status: CapabilityStatus) -> Result<()> {
        let mut cap = self.get(id, version)?;
        let was_counting = cap.status.counts_capacity();
        cap.status = status;
        let violations = cap.validate();
        if !violations.is_empty() {
            return Err(StoreError::invalid(
                format!("能力 {id}@{version} 状态变更为 {status:?}"),
                violations,
            ));
        }
        if status.counts_capacity()
            && !was_counting
            && self.capacity_used()? >= self.policy.capability_active_limit
        {
            return Err(StoreError::Capacity(format!(
                "active+shadow 已达安全上限 {}（docs/03 A.2）",
                self.policy.capability_active_limit
            )));
        }
        self.write_durable(
            &self.version_dir(id).join(format!("{version}.json")),
            &serde_json::to_vec_pretty(&cap)?,
        )?;
        self.audit(
            AuditRec {
                op: "status",
                version,
                status: Some(status),
                at: Utc::now(),
                reason: None,
                by: None,
            },
            id,
        )?;
        Ok(())
    }

    /// 回滚当前指针到指定版本，并写审计（C.3 回滚点）。
    pub fn rollback(
        &mut self,
        id: &str,
        to_version: &str,
        reason: &str,
        by: &str,
    ) -> Result<Capability> {
        self.get(id, to_version)?;
        self.write_durable(&self.current_file(id), to_version.as_bytes())?;
        self.audit(
            AuditRec {
                op: "rollback",
                version: to_version,
                status: None,
                at: Utc::now(),
                reason: Some(reason),
                by: Some(by),
            },
            id,
        )?;
        self.get(id, to_version)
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

    /// 当前处于 active + shadow 的能力数量。
    pub fn capacity_used(&self) -> Result<usize> {
        let mut count = 0;
        for id in self.ids()? {
            if let Ok(cap) = self.current(&id) {
                if cap.status.counts_capacity() {
                    count += 1;
                }
            }
        }
        Ok(count)
    }

    /// 容量三件套下的退役候选（docs/03 E.5）：贡献分 < τ 且样本 ≥ N_min。
    ///
    /// 样本口径暂用 `stats.runs` 作任务数；步骤口径待评估 v2 标定后接入。
    /// τ 未标定时 `should_retire` 一律返回 false，因此不会产生候选。
    pub fn retire_candidates(&self, trio: &CapacityTrio) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for id in self.ids()? {
            let Ok(cap) = self.current(&id) else {
                continue;
            };
            if cap.status != CapabilityStatus::Active {
                continue;
            }
            if trio.should_retire(cap.stats.contribution, cap.stats.runs, 0) {
                out.push(id);
            }
        }
        out.sort();
        Ok(out)
    }

    /// Fact 转 stale 后的依赖传播（docs/03 A.2「事实依赖传播」）：
    /// 所有 `active` 且 `depends_on_facts` 含 `fact_id` 的能力转 `suspect`，
    /// 各自审计留痕（原因 + `fact:<id>` 来源），返回受影响能力 id（升序）。
    pub fn mark_suspect_by_fact(&mut self, fact_id: &str, reason: &str) -> Result<Vec<String>> {
        let mut affected = Vec::new();
        for id in self.ids()? {
            let Ok(cap) = self.current(&id) else {
                continue;
            };
            if cap.status != CapabilityStatus::Active
                || !cap.depends_on_facts.iter().any(|f| f == fact_id)
            {
                continue;
            }
            let mut updated = cap.clone();
            updated.status = CapabilityStatus::Suspect;
            let violations = updated.validate();
            if !violations.is_empty() {
                return Err(StoreError::invalid(
                    format!("能力 {id} 因事实 {fact_id} 转 suspect"),
                    violations,
                ));
            }
            // status 不进内容哈希，仍写回原版本文件（与 set_status 同口径）。
            self.write_durable(
                &self.version_dir(&id).join(format!("{}.json", cap.version)),
                &serde_json::to_vec_pretty(&updated)?,
            )?;
            self.audit(
                AuditRec {
                    op: "suspect",
                    version: &cap.version,
                    status: Some(CapabilityStatus::Suspect),
                    at: Utc::now(),
                    reason: Some(reason),
                    by: Some(&format!("fact:{fact_id}")),
                },
                &id,
            )?;
            affected.push(id);
        }
        Ok(affected)
    }

    pub fn audit_path(&self, id: &str) -> PathBuf {
        self.audit_file(id)
    }

    fn audit(&self, rec: AuditRec<'_>, id: &str) -> Result<()> {
        fs::create_dir_all(self.cap_dir(id))?;
        let mut line = serde_json::to_string(&rec)?;
        line.push('\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.audit_file(id))?;
        file.write_all(line.as_bytes())?;
        if self.policy.fsync_on_write {
            file.sync_all()?;
        } else {
            file.flush()?;
        }
        Ok(())
    }
}

impl AsRef<Path> for CapabilityStore {
    fn as_ref(&self) -> &Path {
        &self.root
    }
}
