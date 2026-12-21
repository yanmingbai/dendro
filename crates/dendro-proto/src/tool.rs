//! 静态工具登记契约（docs/03 G，v2.1）：宿主工具清单是静态注册资产，
//! 不参与进化、门禁与容量配额；字段对齐 `prefctl tools --json` 输出。

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::common::{object_id_ok, scan_text, Violation};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolEntry {
    /// 点分 / 连字符标识（docs/03 E.1 口径）。
    pub id: String,
    /// 提供方，如 `cli`。
    pub provider: String,
    pub path: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub installed_via: Option<String>,
    #[serde(default)]
    pub installed_at: Option<NaiveDate>,
    #[serde(default)]
    pub purpose: Option<String>,
    #[serde(default)]
    pub last_seen: Option<DateTime<Utc>>,
    /// 可复跑的核验命令（登记不做版本史，靠 evidence_cmd 复核）。
    #[serde(default)]
    pub evidence_cmd: Option<String>,
}

impl ToolEntry {
    pub fn content_hash(&self) -> String {
        use sha2::{Digest, Sha256};
        let bytes = serde_json::to_vec(self).expect("tool entry 序列化不应失败");
        format!("{:x}", Sha256::digest(bytes))
    }

    pub fn validate(&self) -> Vec<Violation> {
        let mut out = Vec::new();
        if !object_id_ok(&self.id) {
            out.push(Violation::new(
                "id",
                "必须是非空稳定标识（小写字母 / 数字 / - . _）",
            ));
        }
        if self.provider.trim().is_empty() {
            out.push(Violation::new("provider", "不能为空（docs/03 G）"));
        }
        if self.path.trim().is_empty() {
            out.push(Violation::new("path", "不能为空（docs/03 G）"));
        }
        scan_text(&self.provider, "provider", &mut out);
        scan_text(&self.path, "path", &mut out);
        for (field, value) in [
            ("version", &self.version),
            ("installed_via", &self.installed_via),
            ("purpose", &self.purpose),
            ("evidence_cmd", &self.evidence_cmd),
        ] {
            if let Some(text) = value {
                scan_text(text, field, &mut out);
            }
        }
        out
    }
}
