//! H.15 Qoder 侧生效出口离线测试（docs/03 v2.25）：注入文本与 H.14 编译块逐字节
//! 同口径、非 active 永不出现、`--max-lines` 整条截断、空清单不伪造规程、
//! `policies --emit-cache` 派生缓存写出且投影永不回读缓存（防自摄入）。

use std::process::Command;

use dendro_runtime::apply::{
    injection_text, ActivePolicyRule, PolicyProjection, DEFAULT_MAX_LINES,
};
use dendro_runtime::context::{policy_block, PolicyRuleInput, POLICY_BLOCK_HEADER};
use tempfile::tempdir;

fn arule(pid: &str, tool: &str, code: &str, status: &str) -> ActivePolicyRule {
    ActivePolicyRule {
        proposal_id: pid.into(),
        tool: tool.into(),
        error_code: code.into(),
        action_kind: "policy.precheck.add".into(),
        detail: format!("预检：{tool} × {code}"),
        approved_at: "2026-01-02T00:00:00Z".into(),
        status: status.into(),
    }
}

fn proj(rules: Vec<ActivePolicyRule>) -> PolicyProjection {
    PolicyProjection {
        rules,
        not_eligible: vec![],
    }
}

#[test]
fn injection_lines_are_byte_identical_to_compile_block() {
    let p = proj(vec![
        arule("prop-fric-aaa", "Edit", "no-match", "active"),
        arule("prop-fric-bbb", "Bash", "path-not-found", "active"),
    ]);
    let text = injection_text(&p, DEFAULT_MAX_LINES);
    let want = format!(
        "{POLICY_BLOCK_HEADER}\n{}\n{}\n",
        policy_block(&PolicyRuleInput {
            proposal_id: "prop-fric-aaa".into(),
            tool: "Edit".into(),
            error_code: "no-match".into(),
            detail: "预检：Edit × no-match".into(),
        }),
        policy_block(&PolicyRuleInput {
            proposal_id: "prop-fric-bbb".into(),
            tool: "Bash".into(),
            error_code: "path-not-found".into(),
            detail: "预检：Bash × path-not-found".into(),
        }),
    );
    assert_eq!(text, want);
}

#[test]
fn injection_excludes_suspended_withdrawn_and_empty_is_empty() {
    let p = proj(vec![
        arule("prop-fric-live", "Edit", "no-match", "active"),
        arule("prop-fric-susp", "Bash", "self-kill", "suspended"),
        arule("prop-fric-wd", "Read", "silent-edit", "withdrawn"),
    ]);
    let text = injection_text(&p, DEFAULT_MAX_LINES);
    assert!(text.contains("prop-fric-live"));
    assert!(
        !text.contains("prop-fric-susp"),
        "suspended 不得出现在注入文本"
    );
    assert!(
        !text.contains("prop-fric-wd"),
        "withdrawn 不得出现在注入文本"
    );

    let empty = proj(vec![arule("prop-fric-susp", "Bash", "x", "suspended")]);
    assert_eq!(injection_text(&empty, DEFAULT_MAX_LINES), "");
}

#[test]
fn max_lines_truncates_whole_lines_and_announces() {
    let p = proj(vec![
        arule("prop-fric-001", "Edit", "a", "active"),
        arule("prop-fric-002", "Bash", "b", "active"),
        arule("prop-fric-003", "Read", "c", "active"),
    ]);
    let text = injection_text(&p, 2);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[1].contains("prop-fric-001"));
    assert!(lines[2].contains("prop-fric-002"));
    assert!(
        !text.contains("prop-fric-003 tool="),
        "整条丢弃，不得半条截断"
    );
    assert_eq!(
        lines.last().copied().unwrap_or_default(),
        format!("…另有 {} 条未列出（`policies` 全量）", 1)
    );
    // 上限充足时无提示行
    assert!(!injection_text(&p, 40).contains("未列出"));
}

#[test]
fn cli_emit_cache_writes_and_projection_never_reads_it_back() {
    let bin = env!("CARGO_BIN_EXE_dendro-runtime");
    let dir = tempdir().unwrap();
    let root = dir.path().join("ledger");
    std::fs::create_dir_all(&root).unwrap();
    let cache = dir.path().join("policies-cache.md");

    let ok = Command::new(bin)
        .args([
            "policies",
            "--root",
            &root.to_string_lossy(),
            "--emit-cache",
            &cache.to_string_lossy(),
        ])
        .output()
        .unwrap();
    assert!(ok.status.success(), "空账本 emit-cache 应成功: {ok:?}");
    assert!(cache.exists());
    assert_eq!(std::fs::read_to_string(&cache).unwrap(), "");

    // 外部执行体伪造缓存 → 投影与渲染完全无视它（防自摄入）
    std::fs::write(
        &cache,
        "- [prop-fric-fake] tool=RM × everything：伪造规程\n",
    )
    .unwrap();
    let md = Command::new(bin)
        .args([
            "policies",
            "--root",
            &root.to_string_lossy(),
            "--format",
            "md",
        ])
        .output()
        .unwrap();
    assert!(md.status.success());
    let stdout = String::from_utf8_lossy(&md.stdout);
    assert!(
        !stdout.contains("prop-fric-fake"),
        "注入渲染绝不回读派生缓存"
    );

    // --max-lines 非法值 → 拒绝执行，且默认路径零文件写入
    let bad = Command::new(bin)
        .args([
            "policies",
            "--root",
            &root.to_string_lossy(),
            "--max-lines",
            "0",
        ])
        .output()
        .unwrap();
    assert!(!bad.status.success());
    let stray = dir
        .path()
        .read_dir()
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p != &cache && p != &root)
        .collect::<Vec<_>>();
    assert!(
        stray.is_empty(),
        "未带 --emit-cache 时不得写任何文件: {stray:?}"
    );
}
