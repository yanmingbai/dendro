//! H.10 多轮会话水位线自动换窗（docs/03 v2.16）：双水位滞回（高水位触发、目标水位校验），
//! `SessionCheckpoint` 冻结前缀——同一 epoch 内字节级不变，仅 Rollover 一次性重写
//! （与 H.7 缓存友好物理拼接同目标：保 Prompt Cache）。
//!
//! 全程确定性零 LLM：归档 = 原始轮次摘要逐行 JSONL；合并 = 有序去重。

use std::collections::BTreeSet;
use std::path::Path;

use dendro_store::StoreError;
use serde::{Deserialize, Serialize};

use crate::context::{estimate_tokens, SessionTurnSummary, BLOCK_OVERHEAD_TOKENS};
use crate::envelope::ArtifactRef;

fn default_high_watermark_ratio() -> f64 {
    0.75
}
fn default_target_ratio() -> f64 {
    0.40
}
fn default_max_recent_turns() -> usize {
    6
}

/// 双水位滞回策略。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RolloverPolicy {
    /// `estimated_tokens > ratio * max_input_tokens` 触发换窗。
    #[serde(default = "default_high_watermark_ratio")]
    pub high_watermark_ratio: f64,
    /// 换窗后回落估算仍高于 `ratio * max_input_tokens` → `still_over_target` 告警（防死循环换窗）。
    #[serde(default = "default_target_ratio")]
    pub target_ratio: f64,
    /// `recent_turns.len() >= 该值` 也触发换窗。
    #[serde(default = "default_max_recent_turns")]
    pub max_recent_turns: usize,
}

impl Default for RolloverPolicy {
    fn default() -> Self {
        Self {
            high_watermark_ratio: default_high_watermark_ratio(),
            target_ratio: default_target_ratio(),
            max_recent_turns: default_max_recent_turns(),
        }
    }
}

/// 会话检查点：**同一 epoch 内字节级冻结**，仅 Rollover 时一次性重写。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCheckpoint {
    pub epoch: u64,
    #[serde(default)]
    pub active_goal: Option<String>,
    #[serde(default)]
    pub confirmed_fact_ids: Vec<String>,
    #[serde(default)]
    pub pending_proposal_ids: Vec<String>,
    #[serde(default)]
    pub cold_artifact_refs: Vec<ArtifactRef>,
}

impl SessionCheckpoint {
    fn new() -> Self {
        Self {
            epoch: 0,
            active_goal: None,
            confirmed_fact_ids: vec![],
            pending_proposal_ids: vec![],
            cold_artifact_refs: vec![],
        }
    }
}

/// 会话状态 = 冻结检查点 + 热轮次窗口（持久化 `<root>/session.json`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionState {
    pub session_id: String,
    pub checkpoint: SessionCheckpoint,
    #[serde(default)]
    pub recent_turns: Vec<SessionTurnSummary>,
}

/// 换窗结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RolloverOutcome {
    /// 未触发：checkpoint 一个字节都没动（冻结前缀不变性）。
    Kept,
    RolledOver {
        old_epoch: u64,
        new_epoch: u64,
        archived_turns: usize,
        /// 回落后估算仍高于目标水位：调用方须进一步压缩（防止反复换窗死循环）。
        still_over_target: bool,
    },
}

impl SessionState {
    /// 读取 `<root>/session.json`；不存在或不可解析 → 新会话（epoch=0）。
    pub fn load_or_new(root: &Path, session_id: &str) -> Result<Self, StoreError> {
        let path = root.join("session.json");
        if path.exists() {
            let raw = std::fs::read(&path).map_err(StoreError::Io)?;
            if let Ok(state) = serde_json::from_slice::<SessionState>(&raw) {
                return Ok(state);
            }
        }
        Ok(Self {
            session_id: session_id.to_string(),
            checkpoint: SessionCheckpoint::new(),
            recent_turns: vec![],
        })
    }

    /// 一次性重写 `<root>/session.json`（pretty JSON，确定性字段序）。
    pub fn save(&self, root: &Path) -> Result<(), StoreError> {
        std::fs::create_dir_all(root).map_err(StoreError::Io)?;
        let raw = serde_json::to_vec_pretty(self).map_err(|e| StoreError::Invalid {
            what: "SessionState".into(),
            details: e.to_string(),
        })?;
        std::fs::write(root.join("session.json"), raw).map_err(StoreError::Io)
    }

    /// 会话内产物白名单（供 `ContextAllowlist::with_artifacts` 注入，id 升序去重）。
    pub fn allowed_artifact_ids(&self) -> Vec<String> {
        self.checkpoint
            .cold_artifact_refs
            .iter()
            .map(|a| a.id.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// 注册冷产物：按 `sha256` 去重（同内容只留第一条引用）。
    pub fn register_artifact(&mut self, artifact: ArtifactRef) {
        if self
            .checkpoint
            .cold_artifact_refs
            .iter()
            .any(|a| a.sha256 == artifact.sha256)
        {
            return;
        }
        self.checkpoint.cold_artifact_refs.push(artifact);
    }

    /// 双水位滞回换窗：
    /// 触发 = `estimated_tokens > high_watermark_ratio * max_input_tokens`
    ///     或 `recent_turns.len() >= max_recent_turns`。
    /// 触发时：旧轮次**追加**归档 `<root>/session-<old_epoch>.jsonl`（逐行 JSON）→
    /// 合并去重 `new_fact_ids` / `pending_proposal_ids` 进 checkpoint → `epoch += 1` →
    /// 清空 recent_turns → 一次性重写 session.json。未触发时**零写入**（checkpoint 冻结）。
    ///
    /// 回落估算口径（确定性）：`estimated_tokens − Σ(estimate_tokens(轮次 JSON 行) + 区块开销)`，
    /// 仍高于 `target_ratio * max_input_tokens` → `still_over_target = true`。
    pub fn maybe_rollover(
        &mut self,
        root: &Path,
        estimated_tokens: usize,
        max_input_tokens: usize,
        policy: &RolloverPolicy,
        new_fact_ids: &[String],
        pending_proposal_ids: &[String],
    ) -> Result<RolloverOutcome, StoreError> {
        let high = (policy.high_watermark_ratio * max_input_tokens as f64) as usize;
        let triggered =
            estimated_tokens > high || self.recent_turns.len() >= policy.max_recent_turns;
        if !triggered {
            return Ok(RolloverOutcome::Kept);
        }

        let old_epoch = self.checkpoint.epoch;

        // 1) 归档旧轮次（追加式 JSONL，每行一个 SessionTurnSummary）
        let archive_path = root.join(format!("session-{old_epoch}.jsonl"));
        if let Some(dir) = archive_path.parent() {
            std::fs::create_dir_all(dir).map_err(StoreError::Io)?;
        }
        let mut archived = String::new();
        let mut freed_tokens = 0usize;
        for turn in &self.recent_turns {
            let line = serde_json::to_string(turn).map_err(|e| StoreError::Invalid {
                what: "SessionTurnSummary".into(),
                details: e.to_string(),
            })?;
            freed_tokens += estimate_tokens(&line) + BLOCK_OVERHEAD_TOKENS;
            archived.push_str(&line);
            archived.push('\n');
        }
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&archive_path)
                .map_err(StoreError::Io)?;
            f.write_all(archived.as_bytes()).map_err(StoreError::Io)?;
        }
        let archived_turns = self.recent_turns.len();

        // 2) 合并去重进 checkpoint（有序，确定性）
        let mut facts: BTreeSet<String> =
            self.checkpoint.confirmed_fact_ids.iter().cloned().collect();
        facts.extend(new_fact_ids.iter().cloned());
        self.checkpoint.confirmed_fact_ids = facts.into_iter().collect();
        let mut pending: BTreeSet<String> = self
            .checkpoint
            .pending_proposal_ids
            .iter()
            .cloned()
            .collect();
        pending.extend(pending_proposal_ids.iter().cloned());
        self.checkpoint.pending_proposal_ids = pending.into_iter().collect();

        // 3) epoch 递增 + 清空热窗口 + 一次性重写
        self.checkpoint.epoch = old_epoch + 1;
        self.recent_turns.clear();
        self.save(root)?;

        // 4) 目标水位校验（防死循环换窗）
        let after = estimated_tokens.saturating_sub(freed_tokens);
        let target = (policy.target_ratio * max_input_tokens as f64) as usize;
        Ok(RolloverOutcome::RolledOver {
            old_epoch,
            new_epoch: self.checkpoint.epoch,
            archived_turns,
            still_over_target: after > target,
        })
    }
}
