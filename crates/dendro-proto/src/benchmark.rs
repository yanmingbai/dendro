//! 基准集（docs/04 §13）：select / holdout / canary 三分割，不得互相泄漏。

use serde::{Deserialize, Serialize};

use crate::common::Violation;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fixture {
    /// 初始状态快照（标识或路径）
    pub snapshot: String,
    /// 动作录制（标识或路径，外部调用已打桩）
    pub recording: String,
    /// 状态断言（断言关键决策与最终状态）
    pub assertions: Vec<String>,
    /// 与通道 / 能力契约对齐的工具 schema 哈希
    pub tool_schema_hash: String,
    /// 与当前契约不一致时标 stale，阻断门禁
    #[serde(default)]
    pub stale: bool,
}

impl Fixture {
    pub fn validate(&self, out: &mut Vec<Violation>, field: &str) {
        if self.snapshot.trim().is_empty() {
            out.push(Violation::new(
                format!("{field}.snapshot"),
                "缺少初始状态快照",
            ));
        }
        if self.recording.trim().is_empty() {
            out.push(Violation::new(format!("{field}.recording"), "缺少动作录制"));
        }
        if self.assertions.is_empty() {
            out.push(Violation::new(
                format!("{field}.assertions"),
                "缺少状态断言",
            ));
        }
        if self.tool_schema_hash.trim().is_empty() {
            out.push(Violation::new(
                format!("{field}.tool_schema_hash"),
                "缺少 tool_schema_hash",
            ));
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchItem {
    pub task_id: String,
    #[serde(default)]
    pub steps: u32,
    pub fixture: Fixture,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CanaryPartition {
    /// 生产流量抽样比例（0, 1]
    Fraction(f64),
    Items(Vec<BenchItem>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchmarkSet {
    pub id: String,
    pub version: String,
    /// 可反复用于挑选
    pub select: Vec<BenchItem>,
    /// 从不参与选择，只用于最终判定
    pub holdout: Vec<BenchItem>,
    pub canary: CanaryPartition,
}

impl BenchmarkSet {
    pub fn all_ids(&self) -> Vec<&str> {
        let mut ids: Vec<&str> = self
            .select
            .iter()
            .chain(self.holdout.iter())
            .map(|b| b.task_id.as_str())
            .collect();
        if let CanaryPartition::Items(items) = &self.canary {
            ids.extend(items.iter().map(|b| b.task_id.as_str()));
        }
        ids
    }

    /// 三份不得互相泄漏；fixture 三要素齐全。
    pub fn validate(&self) -> Vec<Violation> {
        let mut out = Vec::new();
        if self.id.trim().is_empty() {
            out.push(Violation::new("id", "不能为空"));
        }
        if self.version.trim().is_empty() {
            out.push(Violation::new("version", "不能为空"));
        }
        let mut seen = std::collections::HashSet::new();
        for (i, item) in self.select.iter().chain(self.holdout.iter()).enumerate() {
            if item.task_id.trim().is_empty() {
                out.push(Violation::new(format!("items[{i}].task_id"), "不能为空"));
            }
            if !seen.insert(item.task_id.as_str()) {
                out.push(Violation::new(
                    format!("items[{i}].task_id"),
                    format!("任务 {} 在分割间泄漏", item.task_id),
                ));
            }
            item.fixture
                .validate(&mut out, &format!("items[{i}].fixture"));
        }
        if let CanaryPartition::Items(items) = &self.canary {
            for (i, item) in items.iter().enumerate() {
                if !seen.insert(item.task_id.as_str()) {
                    out.push(Violation::new(
                        format!("canary[{i}].task_id"),
                        format!("任务 {} 与 select/holdout 泄漏", item.task_id),
                    ));
                }
                item.fixture
                    .validate(&mut out, &format!("canary[{i}].fixture"));
            }
        }
        if let CanaryPartition::Fraction(f) = self.canary {
            if !(f > 0.0 && f <= 1.0) {
                out.push(Violation::new("canary", "比例必须在 (0, 1]"));
            }
        }
        out
    }

    /// 晋升判定样本下限：holdout 任务 ≥30（或步骤 ≥300）；阈值取自默认 PolicyConfig。
    pub fn holdout_ready(&self) -> bool {
        self.holdout_ready_with(&crate::PolicyConfig::default())
    }

    /// 同 `holdout_ready`，阈值由注入的 PolicyConfig 给定（docs/03 F）。
    pub fn holdout_ready_with(&self, policy: &crate::PolicyConfig) -> bool {
        let tasks = self.holdout.len();
        let steps: u32 = self.holdout.iter().map(|b| b.steps).sum();
        tasks >= policy.holdout_min_tasks || steps as usize >= policy.holdout_min_steps
    }

    /// 门禁可用：无 stale fixture 且校验通过。
    pub fn gate_ready(&self) -> bool {
        self.validate().is_empty()
            && self
                .select
                .iter()
                .chain(self.holdout.iter())
                .all(|b| !b.fixture.stale)
            && match &self.canary {
                CanaryPartition::Items(items) => items.iter().all(|b| !b.fixture.stale),
                CanaryPartition::Fraction(_) => true,
            }
    }
}
