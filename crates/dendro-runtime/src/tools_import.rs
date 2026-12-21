//! `tools-import`：`prefctl tools --json` → `ToolRegistry` 的导入链路（docs/03 I.3）。
//!
//! 适配映射（prefctl 实测输出，2026-12-21，46 条在册）：
//! - `id` 冒号 → 点分（`cli:sqlite3` → `cli.sqlite3`），对齐 docs/03 E.1 id 口径；
//! - `name` / `status` 契约无对应字段，丢弃；
//! - `installed_at`（`YYYY-MM-DD HH:MM:SS`）取前 10 字符解析为日期；
//! - `last_seen`（`YYYY-MM-DD HH:MM[:SS]`，本地时间无时区）按 UTC 收录，
//!   仅用于新鲜度排序，不参与任何判定；
//! - 单条校验失败不中断整批，进 `rejected` 统计并附原因。

use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use dendro_proto::ToolEntry;
use dendro_store::{Result, StoreError, ToolPutOutcome, ToolRegistry};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RejectedEntry {
    /// 输入数组中的序号（0 起）。
    pub index: usize,
    pub id: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportStats {
    pub added: usize,
    pub updated: usize,
    pub duplicate: usize,
    pub rejected: Vec<RejectedEntry>,
}

/// 从 JSON 字节导入；仅当顶层结构不可解析时返回 Err。
pub fn import_json(registry: &mut ToolRegistry, raw: &[u8]) -> Result<ImportStats> {
    let value: serde_json::Value = serde_json::from_slice(raw)
        .map_err(|e| StoreError::Conflict(format!("导入 JSON 无法解析: {e}")))?;
    let items = match &value {
        serde_json::Value::Array(items) => items.clone(),
        v => v
            .get("tools")
            .and_then(|t| t.as_array())
            .cloned()
            .ok_or_else(|| {
                StoreError::Conflict("导入 JSON 顶层必须是数组或 {\"tools\": [...]})".into())
            })?,
    };

    let mut stats = ImportStats::default();
    for (index, item) in items.iter().enumerate() {
        let raw_id = item.get("id").and_then(|v| v.as_str()).map(str::to_string);
        match adapt_entry(item) {
            Ok(entry) => match registry.register(&entry) {
                Ok(ToolPutOutcome::Stored) => stats.added += 1,
                Ok(ToolPutOutcome::Updated) => stats.updated += 1,
                Ok(ToolPutOutcome::Duplicate) => stats.duplicate += 1,
                Err(e) => stats.rejected.push(RejectedEntry {
                    index,
                    id: raw_id,
                    reason: format!("登记失败: {e}"),
                }),
            },
            Err(reason) => stats.rejected.push(RejectedEntry {
                index,
                id: raw_id,
                reason,
            }),
        }
    }
    Ok(stats)
}

/// 单条 prefctl 记录 → `ToolEntry`；失败返回可直接展示的原因。
pub fn adapt_entry(item: &serde_json::Value) -> std::result::Result<ToolEntry, String> {
    let raw_id = text(item, "id").ok_or("缺少 id")?;
    // 冒号 → 点分（docs/03 I.3）
    let id = raw_id.replace(':', ".");
    let provider = text(item, "provider").ok_or("缺少 provider")?;
    let path = text(item, "path").ok_or("缺少 path")?;
    let installed_at = match text(item, "installed_at") {
        Some(s) => Some(parse_date(&s).ok_or(format!("installed_at 无法解析: {s}"))?),
        None => None,
    };
    let last_seen = match text(item, "last_seen") {
        Some(s) => Some(parse_local_as_utc(&s).ok_or(format!("last_seen 无法解析: {s}"))?),
        None => None,
    };
    Ok(ToolEntry {
        id,
        provider,
        path,
        version: text(item, "version"),
        installed_via: text(item, "installed_via"),
        installed_at,
        purpose: text(item, "purpose"),
        last_seen,
        evidence_cmd: text(item, "evidence_cmd"),
    })
}

/// 字符串字段：非空字符串才作 Some；null / 缺失 / 空串 → None。
fn text(item: &serde_json::Value, key: &str) -> Option<String> {
    item.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn parse_date(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s.get(..10)?, "%Y-%m-%d").ok()
}

/// prefctl 输出本地时间无时区：按 UTC 收录（仅排序用途，docs/03 I.3）。
fn parse_local_as_utc(s: &str) -> Option<DateTime<Utc>> {
    let with_sec = if s.len() == 16 {
        format!("{s}:00")
    } else {
        s.to_string()
    };
    NaiveDateTime::parse_from_str(&with_sec, "%Y-%m-%d %H:%M:%S")
        .ok()
        .map(|dt| dt.and_utc())
}
