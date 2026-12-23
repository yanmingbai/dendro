//! 工具清单常驻扫描管线（docs/03 G.1，v2.26）：把原宿主侧 `prefctl tools` 的扫描逻辑
//! 搬入 `dendro-runtime`，输出端从写 markdown 改为写 `ToolRegistry` store（`<root>/tools.json`）。
//!
//! 契约口径：
//! - 扫描只读：apt history / `dpkg -S|-L` / `~/.local/bin` / flatpak / `/opt` / PATH 探测；
//!   版本探测执行本地命令（`--version` / `-V` / `--help`），无网络、无写入；
//! - `id` 在源头归一化为 E.1 合法形态（小写 + 非 `[a-z0-9._-]` → `_`），导入端仍 fail-closed；
//! - `installed_at` 取日期（`YYYY-MM-DD`）；`last_seen` 直接以 UTC 记录（无“本地时间当 UTC”
//!   的歧义）；旧形 `tools-import` 的无时区适配保留在 I.3；
//! - 用途注释真值在 store 的 `ToolEntry.purpose`：重扫时 store 已有 purpose 优先，
//!   `prefs.toml [tool_notes]` 只作首次迁移种子；
//! - 投影 `reference-toolchain.md` 由本模块从 store 渲染（dendro 直写投影）。

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use chrono::{DateTime, NaiveDate, Utc};
use dendro_proto::ToolEntry;
use dendro_store::{Result, StoreError, ToolPutOutcome, ToolRegistry};

use crate::tools_import::RejectedEntry;

/// `prefs.toml` 里与工具清单相关的只读元数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrefsMeta {
    pub tool_notes: BTreeMap<String, String>,
    pub scan_since: Option<String>,
    pub stale_days: u32,
    pub rename_traps: Vec<(String, String)>,
    pub pitfalls: Vec<String>,
}

impl Default for PrefsMeta {
    fn default() -> Self {
        Self {
            tool_notes: BTreeMap::new(),
            scan_since: None,
            stale_days: 7,
            rename_traps: Vec::new(),
            pitfalls: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingEntry {
    pub id: String,
    pub name: String,
    pub purpose: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanReport {
    pub entries: Vec<ToolEntry>,
    pub missing: Vec<MissingEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanUpsert {
    pub added: usize,
    pub updated: usize,
    pub duplicate: usize,
    pub rejected: Vec<RejectedEntry>,
    pub missing: Vec<MissingEntry>,
}

/// 解析 `prefs.toml`（只读；缺文件按默认处理，由调用方决定是否报错）。
pub fn load_prefs_meta(path: &Path) -> std::result::Result<PrefsMeta, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("读取 {} 失败: {e}", path.display()))?;
    let value: toml::Value =
        toml::from_str(&raw).map_err(|e| format!("解析 prefs TOML 失败: {e}"))?;
    let mut meta = PrefsMeta {
        stale_days: 7,
        ..Default::default()
    };
    if let Some(table) = value.get("tool_notes").and_then(|v| v.as_table()) {
        for (k, v) in table {
            if let Some(s) = v.as_str() {
                meta.tool_notes.insert(k.clone(), s.trim().to_string());
            }
        }
    }
    if let Some(scan) = value.get("scan").and_then(|v| v.as_table()) {
        meta.scan_since = scan
            .get("since")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(days) = scan.get("stale_days").and_then(|v| v.as_integer()) {
            if days > 0 {
                meta.stale_days = days as u32;
            }
        }
    }
    if let Some(tools) = value.get("tools").and_then(|v| v.as_table()) {
        if let Some(traps) = tools.get("rename_traps").and_then(|v| v.as_table()) {
            for (k, v) in traps {
                if let Some(s) = v.as_str() {
                    meta.rename_traps.push((k.clone(), s.to_string()));
                }
            }
        }
        if let Some(pitfalls) = tools.get("pitfalls").and_then(|v| v.as_array()) {
            for p in pitfalls {
                if let Some(s) = p.as_str() {
                    meta.pitfalls.push(s.to_string());
                }
            }
        }
    }
    meta.rename_traps.sort();
    Ok(meta)
}

/// 源头 id 归一化：小写化，非法字符（大写外的空格/冒号/中文标点等）替换为 `_`，
/// 去掉首尾分隔符；结果恒满足 E.1 `object_id_ok`（为空时回落 `unnamed`）。
pub fn sanitize_tool_name(raw: &str) -> String {
    let mapped: String = raw
        .chars()
        .map(|c| match c {
            'A'..='Z' => c.to_ascii_lowercase(),
            'a'..='z' | '0'..='9' | '-' | '.' | '_' => c,
            _ => '_',
        })
        .collect();
    let trimmed = mapped.trim_matches(|c| matches!(c, '-' | '.' | '_'));
    if trimmed.is_empty() {
        "unnamed".to_string()
    } else {
        trimmed.to_string()
    }
}

/// `provider.name` → E.1 合法点分 id（`opt` + `Qoder CN` → `opt.qoder_cn`）。
pub fn make_tool_id(provider: &str, name: &str) -> String {
    format!(
        "{}.{}",
        sanitize_tool_name(provider),
        sanitize_tool_name(name)
    )
}

/// prefctl 扫描里的历史别名（note 键 → 真实命令名）。
pub fn note_alias(key: &str) -> &str {
    match key {
        "wl_copy" => "wl-copy",
        "wl_paste" => "wl-paste",
        other => other,
    }
}

/// 真机扫描（只读）：按 prefs notes 探 PATH，再扫 apt 新装包 / `~/.local/bin` / flatpak / `/opt`。
pub fn scan_host(meta: &PrefsMeta, now: DateTime<Utc>) -> ScanReport {
    let mut entries: BTreeMap<String, ToolEntry> = BTreeMap::new();
    let mut missing: Vec<MissingEntry> = Vec::new();
    let mut known_names: HashSet<String> = HashSet::new();

    let dates = apt_install_dates();
    let home = std::env::var("HOME").unwrap_or_default();

    for (key, purpose) in &meta.tool_notes {
        let name = note_alias(key).to_string();
        known_names.insert(name.clone());
        known_names.insert(key.clone());
        let Some(path) = which(&name) else {
            missing.push(MissingEntry {
                id: make_tool_id("cli", &name),
                name,
                purpose: purpose.clone(),
            });
            continue;
        };
        let (_pkg, day, src) = source_of(&path, &dates, &home);
        let installed_at = day.get(..10).and_then(parse_date);
        let entry = ToolEntry {
            id: make_tool_id("cli", &name),
            provider: "cli".into(),
            path,
            version: Some(probe_version(&name)),
            installed_via: Some(src),
            installed_at,
            purpose: Some(purpose.clone()),
            last_seen: Some(now),
            evidence_cmd: Some(format!("command -v {name}")),
        };
        insert_prefer_annotated(&mut entries, entry);
    }

    // 新出现未注释：scan.since 之后 apt 显式安装过的包，其 /usr/bin 命令不在 notes 中
    let since = meta.scan_since.clone().unwrap_or_default();
    let mut sorted_dates: Vec<(String, String)> =
        dates.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    sorted_dates.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    for (pkg, day) in sorted_dates {
        if known_names.contains(&pkg) {
            continue;
        }
        if !since.is_empty() && (day.is_empty() || day.as_str() < since.as_str()) {
            continue;
        }
        let mut bins: Vec<String> = run_capture("dpkg", &["-L", &pkg], Duration::from_secs(8))
            .lines()
            .filter_map(|p| p.strip_prefix("/usr/bin/"))
            .map(str::to_string)
            .filter(|b| !b.is_empty() && !b.contains('/'))
            .filter(|b| !known_names.contains(b))
            .collect();
        bins.sort();
        bins.dedup();
        if bins.is_empty() {
            continue;
        }
        for b in &bins {
            known_names.insert(b.clone());
        }
        let entry = ToolEntry {
            id: make_tool_id("cli", &bins[0]),
            provider: "cli".into(),
            path: "/usr/bin/".into(),
            version: None,
            installed_via: Some(format!("apt:{pkg}")),
            installed_at: parse_date(&day),
            purpose: None,
            last_seen: Some(now),
            evidence_cmd: Some(format!("dpkg -L {pkg}")),
        };
        insert_prefer_annotated(&mut entries, entry);
    }

    // ~/.local/bin 未注释条目
    let local_bin = Path::new(&home).join(".local/bin");
    if local_bin.is_dir() {
        let mut names: Vec<String> = fs::read_dir(&local_bin)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        for name in names {
            if name == "__pycache__" || known_names.contains(&name) {
                continue;
            }
            let path = local_bin.join(&name);
            let meta = fs::metadata(&path).ok();
            let installed_at = meta
                .and_then(|m| m.modified().ok())
                .map(|t| DateTime::<Utc>::from(t).date_naive());
            let entry = ToolEntry {
                id: make_tool_id("local", &name),
                provider: "local".into(),
                path: path.to_string_lossy().into_owned(),
                version: None,
                installed_via: Some("manual".into()),
                installed_at,
                purpose: None,
                last_seen: Some(now),
                evidence_cmd: Some(format!("ls -l {}", path.display())),
            };
            insert_prefer_annotated(&mut entries, entry);
        }
    }

    // flatpak 应用
    for line in run_capture(
        "flatpak",
        &["list", "--app", "--columns=name,application,version"],
        Duration::from_secs(8),
    )
    .lines()
    {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 2 {
            continue;
        }
        let app = parts[1].trim();
        if app.is_empty() {
            continue;
        }
        let version = parts
            .get(2)
            .map(|v| v.trim())
            .filter(|v| !v.is_empty())
            .map(str::to_string);
        let entry = ToolEntry {
            id: make_tool_id("flatpak", app),
            provider: "flatpak".into(),
            path: format!("flatpak:{app}"),
            version,
            installed_via: Some("flatpak".into()),
            installed_at: None,
            purpose: None,
            last_seen: Some(now),
            evidence_cmd: Some("flatpak list".into()),
        };
        insert_prefer_annotated(&mut entries, entry);
    }

    // /opt 目录
    let opt = Path::new("/opt");
    if opt.is_dir() {
        let mut dirs: Vec<PathBuf> = fs::read_dir(opt)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect()
            })
            .unwrap_or_default();
        dirs.sort();
        for path in dirs {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            let installed_at = fs::metadata(&path)
                .ok()
                .and_then(|m| m.modified().ok())
                .map(|t| DateTime::<Utc>::from(t).date_naive());
            let entry = ToolEntry {
                id: make_tool_id("opt", &name),
                provider: "opt".into(),
                path: path.to_string_lossy().into_owned(),
                version: None,
                installed_via: Some("manual".into()),
                installed_at,
                purpose: None,
                last_seen: Some(now),
                evidence_cmd: Some(format!("ls -l {}", path.display())),
            };
            insert_prefer_annotated(&mut entries, entry);
        }
    }

    missing.sort_by(|a, b| a.id.cmp(&b.id));
    ScanReport {
        entries: entries.into_values().collect(),
        missing,
    }
}

fn insert_prefer_annotated(map: &mut BTreeMap<String, ToolEntry>, entry: ToolEntry) {
    match map.get(&entry.id) {
        Some(existing) if existing.purpose.is_some() && entry.purpose.is_none() => {}
        _ => {
            map.insert(entry.id.clone(), entry);
        }
    }
}

/// 扫描结果 → store：读路径不依赖 host，纯函数 + `ToolRegistry::register`。
///
/// 合并口径：store 已有 purpose 优先（注释真值在 store）；`prefs` 种子只在 store 没有时写入。
/// 缺失条目（本次扫描未出现）不删除，进 `missing` 供投影揭示。
pub fn upsert_scanned(
    registry: &mut ToolRegistry,
    entries: &[ToolEntry],
    scan_missing: &[MissingEntry],
) -> Result<ScanUpsert> {
    let mut stats = ScanUpsert::default();
    for (index, entry) in entries.iter().enumerate() {
        let existing_purpose = registry.get(&entry.id).and_then(|e| e.purpose.clone());
        let mut merged = entry.clone();
        if let Some(p) = existing_purpose {
            merged.purpose = Some(p);
        }
        if !merged.validate().is_empty() {
            stats.rejected.push(RejectedEntry {
                index,
                id: Some(entry.id.clone()),
                reason: format!(
                    "契约校验失败: {:?}",
                    merged
                        .validate()
                        .iter()
                        .map(|v| v.to_string())
                        .collect::<Vec<_>>()
                ),
            });
            continue;
        }
        match registry.register(&merged) {
            Ok(ToolPutOutcome::Stored) => stats.added += 1,
            Ok(ToolPutOutcome::Updated) => stats.updated += 1,
            Ok(ToolPutOutcome::Duplicate) => stats.duplicate += 1,
            Err(e) => stats.rejected.push(RejectedEntry {
                index,
                id: Some(entry.id.clone()),
                reason: format!("登记失败: {e}"),
            }),
        }
    }

    let scanned_ids: HashSet<&str> = entries.iter().map(|e| e.id.as_str()).collect();
    let mut missing: Vec<MissingEntry> = scan_missing.to_vec();
    for entry in registry.list() {
        if scanned_ids.contains(entry.id.as_str()) {
            continue;
        }
        if missing.iter().any(|m| m.id == entry.id) {
            continue;
        }
        missing.push(MissingEntry {
            id: entry.id.clone(),
            name: display_name(&entry.id),
            purpose: entry.purpose.clone().unwrap_or_default(),
        });
    }
    missing.sort_by(|a, b| a.id.cmp(&b.id));
    stats.missing = missing;
    Ok(stats)
}

/// 写用途注释到 store（真值入口；`prefctl set tool_notes.*` 与 `/tool-register` 都走这里）。
pub fn set_tool_purpose(
    registry: &mut ToolRegistry,
    id: &str,
    purpose: &str,
) -> Result<ToolPutOutcome> {
    let text = purpose.trim();
    if text.is_empty() {
        return Err(StoreError::Conflict("purpose 不能为空".into()));
    }
    let existing = registry
        .get(id)
        .cloned()
        .ok_or_else(|| StoreError::NotFound(format!("工具未登记: {id}（先运行 tools-scan）")))?;
    let mut updated = existing;
    updated.purpose = Some(text.to_string());
    registry.register(&updated)
}

/// 从 store 渲染 agent 侧投影 `reference-toolchain.md`（dendro 直写投影）。
pub fn render_projection_md(
    registry: &ToolRegistry,
    meta: &PrefsMeta,
    missing: &[MissingEntry],
    generated_at: DateTime<Utc>,
    root: &Path,
) -> String {
    let missing_ids: HashSet<&str> = missing.iter().map(|m| m.id.as_str()).collect();
    let all: Vec<&ToolEntry> = registry
        .list()
        .into_iter()
        .filter(|e| !missing_ids.contains(e.id.as_str()))
        .collect();
    let mut annotated: Vec<&ToolEntry> = all
        .iter()
        .copied()
        .filter(|e| e.provider != "flatpak" && e.provider != "opt" && e.purpose.is_some())
        .collect();
    let mut unannotated: Vec<&ToolEntry> = all
        .iter()
        .copied()
        .filter(|e| e.provider != "flatpak" && e.provider != "opt" && e.purpose.is_none())
        .collect();
    let flatpak: Vec<&ToolEntry> = all
        .iter()
        .copied()
        .filter(|e| e.provider == "flatpak")
        .collect();
    let opt: Vec<&ToolEntry> = all
        .iter()
        .copied()
        .filter(|e| e.provider == "opt")
        .collect();
    annotated.sort_by_key(|e| display_name(&e.id));
    unannotated.sort_by_key(|e| display_name(&e.id));

    let mut out: Vec<String> = vec![
        "---".into(),
        "name: reference-toolchain".into(),
        format!(
            "description: 本机 CLI 工具箱（dendro tools-scan 自动生成，勿手改；用途真值在 dendro-store 的 {}/tools.json [purpose]，用 dendro-runtime tools-note 修改）——在册工具的版本/路径/来源包/安装时间/用途 + 未注释新条目 + 已消失条目 + 环境级坑",
            root.display()
        ),
        "metadata:".into(),
        "  type: reference".into(),
        "---".into(),
        String::new(),
        format!(
            "**生成 {}；刷新：`prefctl tools`（转发 `dendro-runtime tools-scan --root {} --prefs ~/.qoder-cn/prefs/prefs.toml --projection ~/.qoder-cn/memory/reference-toolchain.md`）；超过 {} 天先重扫再引用。**",
            generated_at.format("%Y-%m-%d %H:%M UTC"),
            root.display(),
            meta.stale_days
        ),
        format!(
            "共 在册 {} / 新出现未注释 {} / 已消失 {}。",
            annotated.len(),
            unannotated.len(),
            missing.len()
        ),
        String::new(),
        "## 在册（有注释，事实为实测）".into(),
        String::new(),
        "| 命令 | 版本 | 来源 | 安装时间 | 路径 | 用途 |".into(),
        "| --- | --- | --- | --- | --- | --- |".into(),
    ];
    for e in &annotated {
        out.push(format!(
            "| `{}` | {} | {} | {} | `{}` | {} |",
            display_name(&e.id),
            truncate_chars(e.version.as_deref().unwrap_or("?"), 26),
            escape_md(e.installed_via.as_deref().unwrap_or("—")),
            e.installed_at
                .map(|d| d.to_string())
                .unwrap_or_else(|| "—".into()),
            e.path,
            escape_md(e.purpose.as_deref().unwrap_or(""))
        ));
    }
    if !unannotated.is_empty() {
        out.push(String::new());
        let since = meta.scan_since.as_deref().unwrap_or("—");
        out.push(format!(
            "## 新出现 / 未注释（`scan.since` = {since} 之后装，看到就该补 `tools-note` 或确认是否还要）"
        ));
        out.push(String::new());
        out.push("| 名称 | 来源 | 时间 | 命令 / 路径 |".into());
        out.push("| --- | --- | --- | --- |".into());
        for e in &unannotated {
            out.push(format!(
                "| `{}` | {} | {} | `{}` |",
                display_name(&e.id),
                escape_md(e.installed_via.as_deref().unwrap_or("—")),
                e.installed_at
                    .map(|d| d.to_string())
                    .unwrap_or_else(|| "—".into()),
                e.path
            ));
        }
    }
    if !flatpak.is_empty() {
        out.push(String::new());
        out.push("## flatpak".into());
        out.push(String::new());
        for e in &flatpak {
            out.push(format!(
                "- {} {}",
                display_name(&e.id),
                e.version.as_deref().unwrap_or("")
            ));
        }
    }
    if !opt.is_empty() {
        out.push(String::new());
        out.push("## /opt 目录".into());
        out.push(String::new());
        for e in &opt {
            out.push(format!(
                "- `{}`（{}）",
                e.path,
                e.installed_at
                    .map(|d| d.to_string())
                    .unwrap_or_else(|| "—".into())
            ));
        }
    }
    if !missing.is_empty() {
        out.push(String::new());
        out.push("## 已消失（注释还在，须删或确认重装）".into());
        out.push(String::new());
        for m in missing {
            out.push(format!("- `{}` — {}", m.name, escape_md(&m.purpose)));
        }
    }
    if !meta.rename_traps.is_empty() {
        out.push(String::new());
        out.push("## 命名与存在性坑".into());
        out.push(String::new());
        for (k, v) in &meta.rename_traps {
            out.push(format!("- `{k}` → {v}"));
        }
    }
    if !meta.pitfalls.is_empty() {
        out.push(String::new());
        out.push("## 环境级坑".into());
        out.push(String::new());
        for p in &meta.pitfalls {
            out.push(format!("- {p}"));
        }
    }
    out.push(String::new());
    out.push("## 改这里没用".into());
    out.push(String::new());
    out.push(format!(
        "本文件由 `dendro-runtime tools-scan --projection` 从 `{}/tools.json` 渲染。要改用途用 `dendro-runtime tools-note --root {} --id <id> --purpose <文本>` 再重扫/渲染；增删条目重跑 `tools-scan`。",
        root.display(),
        root.display()
    ));
    out.push(String::new());
    out.join("\n")
}

fn display_name(id: &str) -> String {
    id.split_once('.')
        .map(|(_, n)| n.to_string())
        .unwrap_or_else(|| id.to_string())
}

fn escape_md(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect()
    }
}

fn parse_date(day: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(day.get(..10)?, "%Y-%m-%d").ok()
}

fn which(name: &str) -> Option<String> {
    let path = Path::new(name);
    if name.contains('/') {
        return is_executable(path).then(|| name.to_string());
    }
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
        .map(|p| p.to_string_lossy().into_owned())
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn source_of(path: &str, dates: &BTreeMap<String, String>, home: &str) -> (String, String, String) {
    if path.contains("/.qoder-cn/") {
        return (
            String::new(),
            String::new(),
            "qoder-内嵌（用户终端没有）".into(),
        );
    }
    let cargo = Path::new(home).join(".cargo");
    if path.starts_with(&cargo.to_string_lossy().into_owned()) {
        return (String::new(), String::new(), "cargo install".into());
    }
    let owner = run_capture("dpkg", &["-S", path], Duration::from_secs(8));
    let owner = owner.split(':').next().unwrap_or("").trim().to_string();
    if !owner.is_empty() && !owner.contains(' ') {
        let pkg = owner.split(':').next().unwrap_or(&owner).to_string();
        let day = dates.get(&pkg).cloned().unwrap_or_default();
        return (pkg.clone(), day, format!("apt:{pkg}"));
    }
    let p = Path::new(path);
    let parent = p.parent();
    if parent == Some(Path::new("/usr/bin"))
        || parent == Some(Path::new("/usr/sbin"))
        || parent == Some(Path::new("/usr/local/bin"))
    {
        return (String::new(), String::new(), "manual(/usr)".into());
    }
    (String::new(), String::new(), "manual".into())
}

fn apt_install_dates() -> BTreeMap<String, String> {
    let mut dates = BTreeMap::new();
    let Ok(text) = fs::read_to_string("/var/log/apt/history.log") else {
        return dates;
    };
    let stop = ["install", "upgrade", "remove", "purge", "reinstall"];
    let mut cur = String::new();
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Start-Date:") {
            cur = rest.split_whitespace().collect::<Vec<_>>().join(" ");
        } else if let Some(rest) = line.strip_prefix("Commandline:") {
            let mut seen_install = false;
            for tok in rest.split_whitespace() {
                if tok == "install" {
                    seen_install = true;
                    continue;
                }
                if !seen_install
                    || tok.starts_with('-')
                    || tok.contains('/')
                    || stop.contains(&tok)
                    || tok.contains('=')
                {
                    continue;
                }
                let pkg = tok.split(':').next().unwrap_or(tok).to_string();
                dates.entry(pkg).or_insert_with(|| cur.clone());
            }
        }
    }
    dates
}

fn probe_version(name: &str) -> String {
    for flag in ["--version", "-V", "--help"] {
        let out = run_capture(name, &[flag], Duration::from_secs(8));
        if let Some(line) = out
            .lines()
            .map(|l| strip_ansi(l).trim().to_string())
            .find(|l| !l.is_empty())
        {
            if flag == "--help" && line.chars().count() > 60 {
                continue;
            }
            return truncate_chars(&line, 70);
        }
    }
    "?".into()
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for n in chars.by_ref() {
                    if n.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn run_capture(program: &str, args: &[&str], timeout: Duration) -> String {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => return String::new(),
    };
    let stdout = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut buf = String::new();
        if let Some(mut out) = stdout {
            let _ = out.read_to_string(&mut buf);
        }
        buf
    });
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
        }
    }
    reader.join().unwrap_or_default()
}
