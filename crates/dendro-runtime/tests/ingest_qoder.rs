//! H.11 Qoder 只读审计适配器离线测试：正常执行、报错/非零退出/中断入摩擦账本、
//! 畸形行 → Mismatch（绝不静默丢弃）、usage token 恒 0 → token_source=unknown。

use std::collections::BTreeMap;

use dendro_runtime::envelope::EnvelopeStatus;
use dendro_runtime::qoder_adapter::{translate_line, PendingToolUse, QoderIngestor, UsageState};
use dendro_store::TraceStore;
use serde_json::{json, Value};
use tempfile::tempdir;

fn assistant_line(tool_id: &str, tool: &str) -> String {
    json!({
        "type": "assistant",
        "message": {
            "role": "assistant",
            "content": [{ "type": "tool_use", "id": tool_id, "name": tool, "input": { "command": "ls -la" } }],
            "usage": {
                "input_tokens": 0, "output_tokens": 0,
                "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0,
                "credits": 1.5, "context_usage_ratio": 0.31
            }
        }
    })
    .to_string()
}

fn user_result_line(tool_id: &str, content: Value, is_error: bool, tur: Value) -> String {
    let mut item = json!({ "type": "tool_result", "tool_use_id": tool_id, "content": content });
    if is_error {
        item["is_error"] = json!(true);
    }
    json!({
        "type": "user",
        "message": { "role": "user", "content": [item] },
        "toolUseResult": tur
    })
    .to_string()
}

fn write_session(dir: &std::path::Path, lines: &[String]) -> std::path::PathBuf {
    let path = dir.join("session.jsonl");
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    path
}

fn tags(trace_path: &std::path::Path) -> Vec<(String, usize)> {
    let store = TraceStore::open(trace_path).unwrap();
    let mut out: Vec<(String, usize)> = Vec::new();
    for ev in store.all() {
        let tag = ev.kind.tag().to_string();
        match out.iter_mut().find(|(t, _)| *t == tag) {
            Some((_, n)) => *n += 1,
            None => out.push((tag, 1)),
        }
    }
    out.sort();
    out
}

fn friction_types(trace_path: &std::path::Path) -> Vec<String> {
    TraceStore::open(trace_path)
        .unwrap()
        .all()
        .iter()
        .filter(|e| e.kind.tag() == "friction.detected")
        .map(|e| {
            serde_json::to_value(e).unwrap()["friction_type"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect()
}

fn error_classes(trace_path: &std::path::Path) -> Vec<String> {
    TraceStore::open(trace_path)
        .unwrap()
        .all()
        .iter()
        .filter(|e| e.kind.tag() == "error")
        .map(|e| {
            serde_json::to_value(e).unwrap()["class"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect()
}

// ---------------------------------------------------------------------------
// 1) 正常执行 → Ok 信封 + step.act；usage 恒 0 → token_source=unknown
// ---------------------------------------------------------------------------

#[test]
fn successful_tool_translates_to_ok_envelope_and_step_act() {
    let dir = tempdir().unwrap();
    let session = write_session(
        dir.path(),
        &[
            assistant_line("tu-1", "Bash"),
            user_result_line(
                "tu-1",
                json!("27"),
                false,
                json!({ "exitCode": 0, "interrupted": false, "stdout": "27" }),
            ),
        ],
    );
    let mut ing = QoderIngestor::open(dir.path()).unwrap();
    let stats = ing.ingest_file(&session, false).unwrap();

    assert_eq!(stats.lines_total, 2);
    assert_eq!(stats.tool_ok, 1);
    assert_eq!(stats.tool_error + stats.tool_blocked + stats.malformed, 0);
    assert_eq!(stats.pending_unmatched, 0);
    // usage 盲区：1 条 usage、token 全 0 → unknown 占比 100%，credits 单独累计
    assert_eq!(stats.usage.records, 1);
    assert_eq!(stats.usage.token_source_unknown, 1);
    assert_eq!(stats.token_unknown_ratio(), Some(1.0));
    assert!((stats.usage.credits_total - 1.5).abs() < f64::EPSILON);
    // trace：恰 1 条 step.act（channel=qoder、状态 ok、哈希可复算），零 error 零 friction
    let t = tags(ing.trace_path());
    assert_eq!(t, vec![("step.act".to_string(), 1)], "{t:?}");
    let store = TraceStore::open(ing.trace_path()).unwrap();
    let act = store
        .all()
        .iter()
        .find(|e| e.kind.tag() == "step.act")
        .unwrap();
    let aj = serde_json::to_value(act).unwrap();
    assert_eq!(aj["channel"], json!("qoder"));
    assert_eq!(aj["capability"], json!("Bash"));
    assert_eq!(aj["status"], json!("ok"));
    assert_eq!(
        aj["state_hash_after"].as_str().unwrap(),
        dendro_runtime::probe::sha256_hex("27")
    );

    // 信封字段（translate_line 同口径复核）：token_source 与本地估算严格分开
    let mut pending: BTreeMap<String, PendingToolUse> = BTreeMap::new();
    let mut usage = UsageState::default();
    for (i, line) in [
        assistant_line("tu-1", "Bash"),
        user_result_line("tu-1", json!("27"), false, json!({ "exitCode": 0 })),
    ]
    .iter()
    .enumerate()
    {
        for tr in translate_line(i + 1, line, &mut pending, &mut usage) {
            if let dendro_runtime::LineTranslation::Tool {
                envelope, step_act, ..
            } = tr
            {
                assert_eq!(envelope.status, EnvelopeStatus::Ok);
                assert_eq!(envelope.data["token_source"], json!("unknown"));
                assert!(envelope.data["estimated_tokens_local"].as_u64().unwrap() > 0);
                assert_eq!(
                    envelope.meta.cost_tokens, 0,
                    "usage 恒 0：绝不伪造成真实 0 消耗进 cost_tokens"
                );
                assert!(envelope.meta.side_effects);
                assert!(step_act.is_some());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 2) 报错/非零退出/超时/找不到文件/中断 → Error|Blocked + 摩擦账本
// ---------------------------------------------------------------------------

#[test]
fn failures_land_in_error_trace_and_friction_ledger() {
    let dir = tempdir().unwrap();
    let session = write_session(
        dir.path(),
        &[
            // (a) 非零退出码
            assistant_line("tu-a", "Bash"),
            user_result_line(
                "tu-a",
                json!("error: build failed"),
                true,
                json!({ "exitCode": 2, "interrupted": false, "stderr": "boom" }),
            ),
            // (b) 找不到文件
            assistant_line("tu-b", "Read"),
            user_result_line(
                "tu-b",
                json!("No such file or directory (os error 2)"),
                true,
                json!({ "success": false }),
            ),
            // (c) 用户中断 → Blocked（不是 Error）
            assistant_line("tu-c", "Bash"),
            user_result_line(
                "tu-c",
                json!("[Request interrupted by user]"),
                false,
                json!({ "interrupted": true }),
            ),
        ],
    );
    let mut ing = QoderIngestor::open(dir.path()).unwrap();
    let stats = ing.ingest_file(&session, false).unwrap();

    assert_eq!(stats.tool_ok, 0);
    assert_eq!(stats.tool_error, 2, "非零退出 + 找不到文件");
    assert_eq!(stats.tool_blocked, 1, "中断 → blocked");
    assert_eq!(
        stats.friction_by_type,
        [
            ("channel_unavailable".to_string(), 1),
            ("locate_repeated_failure".to_string(), 1),
            ("manual_workaround".to_string(), 1),
        ]
        .into_iter()
        .collect()
    );
    // trace：error×3（qoder.tool_error）+ friction.detected×3，零 step.act
    let t = tags(ing.trace_path());
    assert!(t.contains(&("error".to_string(), 3)), "{t:?}");
    assert!(t.contains(&("friction.detected".to_string(), 3)), "{t:?}");
    assert!(!t.iter().any(|(tag, _)| tag == "step.act"), "{t:?}");
    assert_eq!(error_classes(ing.trace_path()), vec!["qoder.tool_error"; 3]);
    let fts = friction_types(ing.trace_path());
    assert_eq!(
        fts,
        [
            "manual_workaround",
            "locate_repeated_failure",
            "channel_unavailable"
        ],
        "按行序：非零退出 / 找不到文件 / 中断"
    );

    // 信封层错误码与 retryable 语义（translate_line 复核）
    let mut pending: BTreeMap<String, PendingToolUse> = BTreeMap::new();
    let mut usage = UsageState::default();
    let mut codes = Vec::new();
    for (i, line) in std::fs::read_to_string(&session)
        .unwrap()
        .lines()
        .enumerate()
    {
        for tr in translate_line(i + 1, line, &mut pending, &mut usage) {
            if let dendro_runtime::LineTranslation::Tool {
                envelope, friction, ..
            } = tr
            {
                codes.push((
                    envelope.meta.error_code.clone().unwrap(),
                    envelope.meta.retryable,
                    friction.is_some(),
                ));
            }
        }
    }
    assert_eq!(
        codes,
        [
            ("QODER_NONZERO_EXIT".to_string(), true, true),
            ("QODER_FILE_NOT_FOUND".to_string(), true, true),
            ("QODER_INTERRUPTED".to_string(), false, true),
        ]
    );
}

// ---------------------------------------------------------------------------
// 3) 畸形行 → wrap_invalid_envelope（Mismatch + INVALID_ENVELOPE），绝不静默丢弃
// ---------------------------------------------------------------------------

#[test]
fn malformed_lines_become_mismatch_never_dropped() {
    let dir = tempdir().unwrap();
    let session = write_session(
        dir.path(),
        &[
            "这不是 JSON {{{".to_string(),
            assistant_line("tu-1", "Bash"),
            user_result_line("tu-1", json!("ok"), false, json!({ "exitCode": 0 })),
        ],
    );
    let mut ing = QoderIngestor::open(dir.path()).unwrap();
    let stats = ing.ingest_file(&session, false).unwrap();

    assert_eq!(stats.malformed, 1);
    assert_eq!(stats.tool_ok, 1, "畸形行不影响后续正常行");
    let t = tags(ing.trace_path());
    assert!(t.contains(&("error".to_string(), 1)), "{t:?}");
    assert_eq!(error_classes(ing.trace_path()), ["qoder.malformed_line"]);

    // 信封层：Mismatch + INVALID_ENVELOPE
    let mut pending = BTreeMap::new();
    let mut usage = UsageState::default();
    let trs = translate_line(1, "这不是 JSON {{{", &mut pending, &mut usage);
    match &trs[0] {
        dendro_runtime::LineTranslation::Malformed { envelope, .. } => {
            assert_eq!(envelope.status, EnvelopeStatus::Mismatch);
            assert_eq!(
                envelope.meta.error_code.as_deref(),
                Some("INVALID_ENVELOPE")
            );
            assert_eq!(envelope.data["source"], json!("qoder"));
            assert_eq!(envelope.data["line"], json!(1));
        }
        other => panic!("应 Malformed，实际 {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// 4) dry-run 零写入 + 悬空 tool_use 显式计数 + 无 usage 时 fail-closed unknown
// ---------------------------------------------------------------------------

#[test]
fn dry_run_writes_nothing_and_unmatched_tools_are_counted() {
    let dir = tempdir().unwrap();
    // 只有 tool_use 没有 tool_result → 悬空
    let session = write_session(dir.path(), &[assistant_line("tu-x", "Edit")]);
    let mut ing = QoderIngestor::open(dir.path()).unwrap();
    let stats = ing.ingest_file(&session, true).unwrap();
    assert_eq!(stats.pending_unmatched, 1, "悬空 tool_use 显式计数不静默");
    assert_eq!(stats.tool_ok + stats.tool_error, 0);
    let store = TraceStore::open(ing.trace_path()).unwrap();
    assert_eq!(store.len(), 0, "dry-run 零事件写入");

    // 无 usage 记录的会话：token_source 缺省即 unknown（fail-closed）
    let mut pending = BTreeMap::new();
    let mut usage = UsageState::default();
    let trs = translate_line(
        1,
        &user_result_line("tu-y", json!("hi"), false, json!({ "exitCode": 0 })),
        &mut pending,
        &mut usage,
    );
    match &trs[0] {
        dendro_runtime::LineTranslation::Tool { envelope, .. } => {
            assert_eq!(envelope.data["token_source"], json!("unknown"));
            assert_eq!(
                envelope.data["tool"],
                json!("unknown"),
                "无配对 tool_use → 名称不脑补"
            );
        }
        other => panic!("应 Tool，实际 {other:?}"),
    }
    assert_eq!(usage.records, 0);
    assert_eq!(
        stats.token_unknown_ratio(),
        Some(1.0),
        "dry-run 会话含 1 条全 0 usage → 占比 100%"
    );
}
