//! 提案库：内容哈希版本化 + append-only 生命周期日志（docs/03 C.1–C.3）。
//!
//! 日志 `<root>/proposals.jsonl` 记录 `put` 与 `transition`；打开时回放。
//! 待批队列（draft / validated / approved）上限 5；rejected 保留在库中。

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use dendro_proto::{PolicyConfig, Proposal, ProposalStatus};
use serde::{Deserialize, Serialize};

use crate::error::{Result, StoreError};

/// 待批队列（draft / validated / approved）上限；运行期实际阈值来自
/// 注入的 `PolicyConfig::proposal_pending_limit`（docs/03 F）。
pub const OPEN_QUEUE_LIMIT: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutOutcome {
    Stored,
    /// 同 proposal_id 同内容哈希：幂等。
    Duplicate,
}

#[derive(Debug, Clone)]
pub struct StoredProposal {
    pub proposal: Proposal,
    pub version: String,
    pub status: ProposalStatus,
}

#[derive(Debug, Clone)]
pub struct Transition {
    pub next: ProposalStatus,
    pub at: DateTime<Utc>,
    pub note: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum JournalRec {
    Put {
        proposal: Box<Proposal>,
    },
    Transition {
        proposal_id: String,
        next: ProposalStatus,
        at: DateTime<Utc>,
        #[serde(default)]
        note: Option<String>,
    },
}

pub struct ProposalStore {
    path: PathBuf,
    policy: PolicyConfig,
    entries: HashMap<String, Vec<StoredProposal>>,
    transitions: HashMap<String, Vec<Transition>>,
}

impl ProposalStore {
    /// 兼容入口：等价于 `with_policy(path, PolicyConfig::default())`。
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        Self::with_policy(path, PolicyConfig::default())
    }

    /// 注入元参数配置（docs/03 F）；非法配置拒绝打开。
    pub fn with_policy(path: impl Into<PathBuf>, policy: PolicyConfig) -> Result<Self> {
        let violations = policy.validate();
        if !violations.is_empty() {
            return Err(StoreError::invalid("PolicyConfig", violations));
        }
        let path = path.into();
        if let Some(dir) = path.parent() {
            if !dir.as_os_str().is_empty() {
                fs::create_dir_all(dir)?;
            }
        }
        let mut store = Self {
            path,
            policy,
            entries: HashMap::new(),
            transitions: HashMap::new(),
        };
        store.replay()?;
        Ok(store)
    }

    pub fn policy(&self) -> &PolicyConfig {
        &self.policy
    }

    fn replay(&mut self) -> Result<()> {
        if !self.path.exists() {
            return Ok(());
        }
        let file = File::open(&self.path)?;
        for (lineno, line) in BufReader::new(file).lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let rec: JournalRec = serde_json::from_str(&line).map_err(|e| {
                StoreError::Conflict(format!("提案日志第 {} 行无法解析: {e}", lineno + 1))
            })?;
            match rec {
                JournalRec::Put { proposal } => {
                    let version = proposal.content_hash();
                    self.entries
                        .entry(proposal.proposal_id.clone())
                        .or_default()
                        .push(StoredProposal {
                            proposal: *proposal,
                            version,
                            status: ProposalStatus::Draft,
                        });
                }
                JournalRec::Transition {
                    proposal_id,
                    next,
                    at,
                    note,
                } => {
                    if let Some(list) = self.entries.get_mut(&proposal_id) {
                        if let Some(latest) = list.last_mut() {
                            latest.status = next;
                        }
                    }
                    self.transitions
                        .entry(proposal_id)
                        .or_default()
                        .push(Transition { next, at, note });
                }
            }
        }
        Ok(())
    }

    fn append(&self, rec: &JournalRec) -> Result<()> {
        let mut line = serde_json::to_string(rec)?;
        line.push('\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        file.write_all(line.as_bytes())?;
        if self.policy.fsync_on_write {
            file.sync_all()?;
        } else {
            file.flush()?;
        }
        Ok(())
    }

    pub fn put(&mut self, proposal: &Proposal) -> Result<PutOutcome> {
        let violations = proposal.validate();
        if !violations.is_empty() {
            return Err(StoreError::invalid(
                format!("提案 {}", proposal.proposal_id),
                violations,
            ));
        }
        let version = proposal.content_hash();
        if let Some(list) = self.entries.get(&proposal.proposal_id) {
            if list.last().map(|e| e.version.as_str()) == Some(version.as_str()) {
                return Ok(PutOutcome::Duplicate);
            }
        }
        let is_new = !self.entries.contains_key(&proposal.proposal_id);
        if is_new && self.open_queue_len() >= self.policy.proposal_pending_limit {
            return Err(StoreError::Capacity(format!(
                "待批队列已达上限 {}（docs/03 C.2）",
                self.policy.proposal_pending_limit
            )));
        }
        self.append(&JournalRec::Put {
            proposal: Box::new(proposal.clone()),
        })?;
        self.entries
            .entry(proposal.proposal_id.clone())
            .or_default()
            .push(StoredProposal {
                proposal: proposal.clone(),
                version,
                status: ProposalStatus::Draft,
            });
        Ok(PutOutcome::Stored)
    }

    pub fn transition(
        &mut self,
        proposal_id: &str,
        next: ProposalStatus,
        note: Option<&str>,
    ) -> Result<()> {
        let latest = self.latest(proposal_id)?;
        let current = latest.status;
        if !current.can_transition(next) {
            return Err(StoreError::IllegalTransition(format!(
                "提案 {proposal_id}: {current:?} → {next:?}（docs/03 C.3）"
            )));
        }
        let at = Utc::now();
        self.append(&JournalRec::Transition {
            proposal_id: proposal_id.to_string(),
            next,
            at,
            note: note.map(str::to_string),
        })?;
        if let Some(list) = self.entries.get_mut(proposal_id) {
            if let Some(latest) = list.last_mut() {
                latest.status = next;
            }
        }
        self.transitions
            .entry(proposal_id.to_string())
            .or_default()
            .push(Transition {
                next,
                at,
                note: note.map(str::to_string),
            });
        Ok(())
    }

    pub fn latest(&self, proposal_id: &str) -> Result<&StoredProposal> {
        self.entries
            .get(proposal_id)
            .and_then(|list| list.last())
            .ok_or_else(|| StoreError::NotFound(format!("提案 {proposal_id}")))
    }

    pub fn status(&self, proposal_id: &str) -> Result<ProposalStatus> {
        Ok(self.latest(proposal_id)?.status)
    }

    /// 所有写入过的版本（按写入顺序）。
    pub fn history(&self, proposal_id: &str) -> Result<&[StoredProposal]> {
        self.entries
            .get(proposal_id)
            .map(Vec::as_slice)
            .ok_or_else(|| StoreError::NotFound(format!("提案 {proposal_id}")))
    }

    pub fn transitions(&self, proposal_id: &str) -> &[Transition] {
        self.transitions
            .get(proposal_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// 待批队列长度（draft / validated / approved 的去重提案数）。
    pub fn open_queue_len(&self) -> usize {
        self.entries
            .values()
            .filter(|list| list.last().map(|e| e.status.is_open()).unwrap_or(false))
            .count()
    }

    pub fn proposal_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.entries.keys().cloned().collect();
        ids.sort();
        ids
    }
}
