//! 工具清单接管（docs/03 G.1 / Q 组）：源头 id 归一化、store 真值与 UTC 适配、
//! 改道后的读路径（磁盘重开 → 桥接/召回/投影）。

use chrono::{NaiveDate, TimeZone, Utc};
use dendro_proto::ToolEntry;
use dendro_runtime::{
    find_candidates, import_json, load_prefs_meta, make_tool_id, project_registry_entry,
    render_projection_md, set_tool_purpose, upsert_scanned, CandidateSource, MissingEntry,
    PrefsMeta, ToolDispatch,
};
use dendro_store::ToolRegistry;
use tempfile::tempdir;

fn entry(
    id: &str,
    provider: &str,
    path: &str,
    purpose: Option<&str>,
    last_seen: chrono::DateTime<Utc>,
) -> ToolEntry {
    ToolEntry {
        id: id.into(),
        provider: provider.into(),
        path: path.into(),
        version: Some("1.0.0".into()),
        installed_via: Some("apt:demo".into()),
        installed_at: Some(NaiveDate::from_ymd_opt(2026, 12, 21).unwrap()),
        purpose: purpose.map(str::to_string),
        last_seen: Some(last_seen),
        evidence_cmd: Some("command -v demo".into()),
    }
}

#[test]
fn source_id_sanitization_keeps_both_qoder_entries_and_import_stays_fail_closed() {
    // Q2 裁定：源头归一化，小写化 + 非合法字符 → '_'，两条不归并
    assert_eq!(make_tool_id("opt", "Qoder CN"), "opt.qoder_cn");
    assert_eq!(make_tool_id("opt", "Qoder-CN"), "opt.qoder-cn");
    assert_ne!(
        make_tool_id("opt", "Qoder CN"),
        make_tool_id("opt", "Qoder-CN")
    );

    let now = Utc.with_ymd_and_hms(2026, 12, 23, 12, 0, 0).unwrap();
    let a = entry("opt.qoder_cn", "opt", "/opt/Qoder CN", None, now);
    let b = entry("opt.qoder-cn", "opt", "/opt/Qoder-CN", None, now);
    assert!(a.validate().is_empty(), "{:?}", a.validate());
    assert!(b.validate().is_empty(), "{:?}", b.validate());

    let dir = tempdir().unwrap();
    let mut registry = ToolRegistry::open(dir.path().join("tools.json")).unwrap();
    let stats = upsert_scanned(&mut registry, &[a, b], &[]).unwrap();
    assert_eq!(stats.added, 2);
    assert!(stats.rejected.is_empty(), "{:?}", stats.rejected);
    assert!(stats.missing.is_empty());
    assert_eq!(registry.len(), 2);
    assert!(registry.get("opt.qoder_cn").is_some());
    assert!(registry.get("opt.qoder-cn").is_some());

    // 旧 prefctl 形态（大写/空格）导入端仍 fail-closed，不做静默归一化
    let legacy = serde_json::json!([
        {"id": "opt:Qoder CN", "provider": "opt", "path": "/opt/Qoder CN"},
        {"id": "opt:Qoder-CN", "provider": "opt", "path": "/opt/Qoder-CN"}
    ]);
    let dir2 = tempdir().unwrap();
    let mut legacy_registry = ToolRegistry::open(dir2.path().join("tools.json")).unwrap();
    let legacy_stats = import_json(&mut legacy_registry, legacy.to_string().as_bytes()).unwrap();
    assert_eq!(legacy_stats.added, 0);
    assert_eq!(legacy_stats.rejected.len(), 2);
    assert!(legacy_stats
        .rejected
        .iter()
        .all(|r| r.reason.contains("id")));
    assert_eq!(legacy_registry.len(), 0);
}

#[test]
fn rescan_preserves_store_purpose_and_utc_adaptation_then_read_path() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("tools.json");
    let mut registry = ToolRegistry::open(&path).unwrap();

    let t0 = Utc.with_ymd_and_hms(2026, 12, 21, 22, 35, 0).unwrap();
    let scanned = entry(
        "cli.sqlite3",
        "cli",
        "/usr/bin/sqlite3",
        Some("种子用途"),
        t0,
    );
    let stats = upsert_scanned(&mut registry, std::slice::from_ref(&scanned), &[]).unwrap();
    assert_eq!(stats.added, 1);
    assert_eq!(
        registry
            .get("cli.sqlite3")
            .unwrap()
            .last_seen
            .unwrap()
            .to_rfc3339(),
        "2026-12-21T22:35:00+00:00",
        "last_seen 直接按 UTC 记录，无本地时间当 UTC 的歧义"
    );

    // 真值入口：tools-note 改写 store
    assert_eq!(
        set_tool_purpose(&mut registry, "cli.sqlite3", "新用途（store 真值）").unwrap(),
        dendro_store::ToolPutOutcome::Updated
    );

    // 重扫：即使扫描输入带旧 purpose（prefs 旧种子），store 已有 purpose 优先
    let t1 = Utc.with_ymd_and_hms(2026, 12, 23, 12, 0, 0).unwrap();
    let mut rescanned = scanned;
    rescanned.last_seen = Some(t1);
    let again = upsert_scanned(&mut registry, &[rescanned], &[]).unwrap();
    assert_eq!(again.updated, 1);
    assert_eq!(again.added, 0);
    assert_eq!(
        registry.get("cli.sqlite3").unwrap().purpose.as_deref(),
        Some("新用途（store 真值）")
    );
    assert_eq!(registry.get("cli.sqlite3").unwrap().last_seen, Some(t1));
    assert_eq!(
        registry.get("cli.sqlite3").unwrap().installed_at,
        Some(NaiveDate::from_ymd_opt(2026, 12, 21).unwrap())
    );

    // 改道后的读路径：磁盘重开 → 桥接/召回/提示
    drop(registry);
    let reopened = ToolRegistry::open(&path).unwrap();
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(
        raw.contains("2026-12-23T12:00:00Z"),
        "last_seen 应以 UTC（Z）序列化: {raw}"
    );

    let stored = reopened.get("cli.sqlite3").unwrap();
    let view = project_registry_entry(stored);
    assert!(view.summary.contains("新用途（store 真值）"));
    assert!(!view.executable, "静态登记只可发现不可执行");

    let mut dispatch = ToolDispatch::with_builtins();
    assert_eq!(dispatch.load_registry_hint(&reopened), 1);
    assert!(dispatch.in_registry_hint("cli.sqlite3"));
    let cands = find_candidates("用 sqlite3 读数据库", &dispatch, Some(&reopened), 5);
    let hit = cands
        .iter()
        .find(|c| c.tool_id == "cli.sqlite3")
        .expect("静态条目应被召回");
    assert_eq!(hit.source, CandidateSource::Registry);
    assert!(!hit.executable);
}

#[test]
fn projection_renders_from_store_and_reports_missing_entries() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("tools.json");
    let mut registry = ToolRegistry::open(&path).unwrap();
    let now = Utc.with_ymd_and_hms(2026, 12, 23, 12, 0, 0).unwrap();

    let entries = vec![
        entry(
            "cli.sqlite3",
            "cli",
            "/usr/bin/sqlite3",
            Some("读 SQLite 库"),
            now,
        ),
        entry(
            "local.spare",
            "local",
            "/home/u/.local/bin/spare",
            None,
            now,
        ),
        entry(
            "flatpak.org.telegram.desktop",
            "flatpak",
            "flatpak:org.telegram.desktop",
            None,
            now,
        ),
        entry("opt.qoder_cn", "opt", "/opt/Qoder CN", None, now),
        entry("opt.qoder-cn", "opt", "/opt/Qoder-CN", None, now),
    ];
    let stats = upsert_scanned(&mut registry, &entries, &[]).unwrap();
    assert_eq!(stats.added, 5);

    // 再建一条“已消失”：在 store 有记录但本次扫描未出现
    let gone = entry("cli.gone", "cli", "/usr/bin/gone", Some("曾装过"), now);
    upsert_scanned(&mut registry, &[gone], &[]).unwrap();
    let rescan = upsert_scanned(&mut registry, &entries, &[]).unwrap();
    assert_eq!(rescan.missing.len(), 1);
    assert_eq!(rescan.missing[0].id, "cli.gone");

    let meta = PrefsMeta {
        scan_since: Some("2026-12-09".into()),
        stale_days: 7,
        rename_traps: vec![("fd".into(), "fdfind".into())],
        pitfalls: vec!["示例环境坑".into()],
        ..Default::default()
    };
    let missing: Vec<MissingEntry> = rescan.missing.clone();
    let md = render_projection_md(&registry, &meta, &missing, now, dir.path());
    assert!(md.contains("用途真值在 dendro-store"), "{md}");
    assert!(md.contains("在册 1 / 新出现未注释 1 / 已消失 1"), "{md}");
    assert!(md.contains("| `sqlite3` | 1.0.0 | apt:demo | 2026-12-21 |"));
    assert!(md.contains("读 SQLite 库"));
    assert!(md.contains("## 新出现 / 未注释"));
    assert!(md.contains("`spare`"));
    assert!(md.contains("## flatpak"));
    assert!(md.contains("- org.telegram.desktop"));
    assert!(md.contains("## /opt 目录"));
    assert!(md.contains("- `/opt/Qoder CN`（2026-12-21）"));
    assert!(md.contains("- `/opt/Qoder-CN`（2026-12-21）"));
    assert!(md.contains("## 已消失"));
    assert!(md.contains("`gone` — 曾装过"));
    assert!(md.contains("`fd` → fdfind"));
    assert!(md.contains("示例环境坑"));
    assert!(md.contains("dendro-runtime tools-note"));
    assert!(md.contains("在册 1 / 新出现未注释 1 / 已消失 1"));

    // 投影不写回 store：重开仍为 6 条且 purpose 未被投影文本污染
    drop(registry);
    let reopened = ToolRegistry::open(&path).unwrap();
    assert_eq!(reopened.len(), 6);
    assert_eq!(
        reopened.get("cli.sqlite3").unwrap().purpose.as_deref(),
        Some("读 SQLite 库")
    );
}

#[test]
fn prefs_meta_parses_notes_scan_and_tools_sections() {
    let dir = tempdir().unwrap();
    let p = dir.path().join("prefs.toml");
    std::fs::write(
        &p,
        r#"
[project]
language_default = "rust"

[tools]
pitfalls = ["坑一", "坑二"]
[tools.rename_traps]
fd = "fdfind"

[tool_notes]
sqlite3 = "读 SQLite 库"
wl_copy = "剪切板写入"

[scan]
since = "2026-12-09"
stale_days = 14
"#,
    )
    .unwrap();
    let meta = load_prefs_meta(&p).unwrap();
    assert_eq!(
        meta.tool_notes.get("sqlite3").map(String::as_str),
        Some("读 SQLite 库")
    );
    assert_eq!(
        meta.tool_notes.get("wl_copy").map(String::as_str),
        Some("剪切板写入")
    );
    assert_eq!(meta.scan_since.as_deref(), Some("2026-12-09"));
    assert_eq!(meta.stale_days, 14);
    assert_eq!(
        meta.rename_traps,
        vec![("fd".to_string(), "fdfind".to_string())]
    );
    assert_eq!(meta.pitfalls, vec!["坑一".to_string(), "坑二".to_string()]);

    let default = load_prefs_meta(&p.parent().unwrap().join("missing.toml"));
    assert!(default.is_err());
    let empty = PrefsMeta::default();
    assert_eq!(empty.stale_days, 7, "无 prefs 时默认陈旧阈值 7 天");
}

#[test]
fn setting_purpose_for_unknown_tool_is_explicit_error() {
    let dir = tempdir().unwrap();
    let mut registry = ToolRegistry::open(dir.path().join("tools.json")).unwrap();
    let err = set_tool_purpose(&mut registry, "cli.nope", "用途").unwrap_err();
    assert!(
        matches!(err, dendro_store::StoreError::NotFound(_)),
        "{err}"
    );
    let err = set_tool_purpose(&mut registry, "cli.nope", "   ").unwrap_err();
    assert!(
        matches!(err, dendro_store::StoreError::Conflict(_)),
        "{err}"
    );
}
