//! 元参数配置（docs/03 F，v2.1）：契约与存储层阈值收敛为可注入数据。
//!
//! 各阈值仍属 M 层元参数（docs/02 §3），调整须人类确认并写 DecisionRecord。

use serde::{Deserialize, Serialize};

use crate::common::Violation;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyConfig {
    /// active + shadow 安全上限（docs/03 A.2 / E.5）。
    pub capability_active_limit: usize,
    /// 待批队列上限（docs/03 C.2）。
    pub proposal_pending_limit: usize,
    /// 晋升判定 holdout 任务下限（docs/04 §13）。
    pub holdout_min_tasks: usize,
    /// holdout 步骤下限（与任务口径取或）。
    pub holdout_min_steps: usize,
    /// pass^k 默认 k（docs/04 §13）。
    pub pass_k: usize,
    /// true 时存储层写入后 fsync（断电级持久，docs/08 §10.3）。
    #[serde(default)]
    pub fsync_on_write: bool,
    /// 配置对齐的契约 schema 主版本（与 `SCHEMA_VERSION` 一致）。
    pub schema_version: u32,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            capability_active_limit: crate::objects::CAPACITY_SAFETY_CAP,
            proposal_pending_limit: 5,
            holdout_min_tasks: 30,
            holdout_min_steps: 300,
            pass_k: 3,
            fsync_on_write: false,
            schema_version: crate::schema_major(crate::SCHEMA_VERSION).unwrap_or(2),
        }
    }
}

impl PolicyConfig {
    pub fn validate(&self) -> Vec<Violation> {
        let mut out = Vec::new();
        for (field, value) in [
            ("capability_active_limit", self.capability_active_limit),
            ("proposal_pending_limit", self.proposal_pending_limit),
            ("holdout_min_tasks", self.holdout_min_tasks),
            ("holdout_min_steps", self.holdout_min_steps),
            ("pass_k", self.pass_k),
        ] {
            if value == 0 {
                out.push(Violation::new(field, "必须 > 0（docs/03 F）"));
            }
        }
        if self.schema_version == 0 {
            out.push(Violation::new("schema_version", "必须 > 0（docs/03 F）"));
        }
        out
    }
}
