//! H.11 Qoder 只读审计适配器离线测试：正常执行、报错/非零退出/中断入摩擦账本、
//! 畸形行 → Mismatch（绝不静默丢弃）、usage token 恒 0 → token_source=unknown。

use std::collections::BTreeMap;

use dendro_runtime::envelope::EnvelopeStatus;
use dendro_runtime::qoder_adapter::{
    benign_probe_exit, translate_line, PendingToolUse, QoderIngestor, UsageState,
};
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
        for tr in translate_line(
            i + 1,
            "testfile0000",
            "deadbeef",
            line,
            &mut pending,
            &mut usage,
        ) {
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
        for tr in translate_line(
            i + 1,
            "testfile0000",
            "deadbeef",
            line,
            &mut pending,
            &mut usage,
        ) {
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
    let trs = translate_line(
        1,
        "testfile0000",
        "deadbeef",
        "这不是 JSON {{{",
        &mut pending,
        &mut usage,
    );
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
        "testfile0000",
        "deadbeef",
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

// ---------------------------------------------------------------------------
// 5) 真增量幂等（v2.19）：重跑零增长，追加行只入新事件
// ---------------------------------------------------------------------------

fn trace_len(path: &std::path::Path) -> usize {
    TraceStore::open(path).unwrap().len()
}

#[test]
fn rerun_is_idempotent_and_appended_lines_ingest_only_once() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let session = write_session(
        root,
        &[
            assistant_line("tu-1", "Bash"),
            user_result_line("tu-1", json!("27"), false, json!({ "exitCode": 0 })),
            assistant_line("tu-2", "Edit"),
            user_result_line(
                "tu-2",
                json!("error: old_string not found"),
                true,
                json!({ "success": false }),
            ),
        ],
    );

    // 第一次：全量入库
    let mut ing = QoderIngestor::open(root).unwrap();
    let s1 = ing.ingest_file(&session, false).unwrap();
    assert_eq!(s1.skipped_duplicates, 0);
    assert!(!s1.rewound);
    assert_eq!(s1.tool_ok, 1);
    assert_eq!(s1.tool_error, 1);
    let len1 = trace_len(ing.trace_path());
    assert_eq!(len1, 3, "ok→step.act；error→error+friction");
    let friction1 = friction_types(ing.trace_path()).len();
    assert_eq!(friction1, 1);
    // 状态文件已落，且 dry-run 不动它
    assert!(root.join("qoder_ingest_state.json").exists());

    // 第二次：同一文件重跑 → 游标快路径全部跳过，trace 与摩擦零增长
    let s2 = ing.ingest_file(&session, false).unwrap();
    assert_eq!(s2.skipped_duplicates, 4, "4 行全部命中已入库游标");
    assert!(!s2.rewound);
    assert_eq!(trace_len(ing.trace_path()), len1, "trace 零增长");
    assert_eq!(
        friction_types(ing.trace_path()).len(),
        friction1,
        "摩擦不重复计入"
    );

    // 追加 2 行（1 对工具闭环，含 1 条报错）→ 只入新增行对应事件
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&session)
            .unwrap();
        writeln!(f, "{}", assistant_line("tu-3", "Bash")).unwrap();
        writeln!(
            f,
            "{}",
            user_result_line("tu-3", json!("error: boom"), true, json!({ "exitCode": 2 }))
        )
        .unwrap();
    }
    let s3 = ing.ingest_file(&session, false).unwrap();
    assert_eq!(s3.skipped_duplicates, 4, "旧 4 行跳过");
    assert_eq!(s3.lines_total, 6);
    assert_eq!(s3.tool_error, 1, "只翻译新增行");
    // 新增事件 = error + friction 各 1（assistant 行无事件）
    assert_eq!(trace_len(ing.trace_path()), len1 + 2);
    assert_eq!(friction_types(ing.trace_path()).len(), friction1 + 1);
    assert_eq!(s3.friction_by_type.get("manual_workaround"), Some(&1));
}

// ---------------------------------------------------------------------------
// 6) 文件截断/重写防漏：显式回退全量重扫，不卡死在旧行号、不静默丢数据
// ---------------------------------------------------------------------------

#[test]
fn truncated_or_rewritten_file_rewinds_explicitly() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let session = write_session(
        root,
        &[
            assistant_line("tu-1", "Bash"),
            user_result_line("tu-1", json!("27"), false, json!({ "exitCode": 0 })),
            assistant_line("tu-2", "Read"),
            user_result_line("tu-2", json!("x"), false, json!({ "exitCode": 0 })),
        ],
    );
    let mut ing = QoderIngestor::open(root).unwrap();
    ing.ingest_file(&session, false).unwrap();
    let len1 = trace_len(ing.trace_path());

    // 同名文件被替换为更短且内容不同的新文件（模拟会话压缩/重写）
    write_session(
        root,
        &[
            assistant_line("tu-9", "Grep"),
            user_result_line("tu-9", json!("hits"), false, json!({ "exitCode": 0 })),
        ],
    );
    let s2 = ing.ingest_file(&session, false).unwrap();
    assert!(s2.rewound, "首行指纹不符必须显式回退，不静默");
    assert_eq!(s2.lines_total, 2);
    // 新内容按新指纹入库（不卡死在旧行号 4）：+1 事件（result 行 step.act，assistant 行无事件）
    assert_eq!(trace_len(ing.trace_path()), len1 + 1);
    assert_eq!(s2.tool_ok, 1, "assistant 行 Ignored，result 行 ok=1");

    // 重跑替换后的文件 → 游标恢复快路径，零增长
    let s3 = ing.ingest_file(&session, false).unwrap();
    assert!(!s3.rewound);
    assert_eq!(s3.skipped_duplicates, 2);
    assert_eq!(trace_len(ing.trace_path()), len1 + 1, "零增长");
}

// ---------------------------------------------------------------------------
// 7) v2.22 假摩擦白名单：单段探测命令 exit 1 → 闭环照记、不产 friction、计数精确
// ---------------------------------------------------------------------------

fn assistant_line_cmd(tool_id: &str, tool: &str, cmd: &str) -> String {
    json!({
        "type": "assistant",
        "message": {
            "role": "assistant",
            "content": [{ "type": "tool_use", "id": tool_id, "name": tool, "input": { "command": cmd } }],
            "usage": {
                "input_tokens": 0, "output_tokens": 0,
                "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0,
                "credits": 0.4, "context_usage_ratio": 0.2
            }
        }
    })
    .to_string()
}

#[test]
fn benign_probe_exit_1_skips_friction_but_keeps_closed_loop() {
    // 纯函数口径：五个白名单命令 + 单段 + exit 1 → true
    for cmd in [
        "grep foo bar.txt",
        "rg needle file.rs",
        "pgrep nginx",
        "pkill stale_proc",
        "test -e /nope",
        "[ -f x ]",
    ] {
        assert!(
            benign_probe_exit("Bash", Some(cmd), Some(1)),
            "应判假摩擦: {cmd}"
        );
    }
    assert!(
        !benign_probe_exit("Bash", Some("grep a b"), Some(2)),
        "exit 2 用法错绝不放行"
    );
    assert!(
        !benign_probe_exit("Bash", Some("pkill x"), Some(143)),
        "SIGTERM 反噬绝不放行"
    );
    assert!(
        !benign_probe_exit("Bash", Some("cd d && grep a b"), Some(1)),
        "复合链绝不放行"
    );
    assert!(
        !benign_probe_exit("Bash", Some("grep \"a|b\" f"), Some(1)),
        "含 | 字符即拒（保守）"
    );
    assert!(
        !benign_probe_exit("Bash", None, Some(1)),
        "命令缺失 fail-closed"
    );
    assert!(
        !benign_probe_exit("Edit", Some("grep a b"), Some(1)),
        "非 Bash 绝不放行"
    );

    // 全量摄入：5 条白名单 exit1 → error 照记、friction 零、benign_nonzero 精确
    let dir = tempdir().unwrap();
    let cases = [
        ("tu-g", "grep foo bar.txt"),
        ("tu-r", "rg needle file.rs"),
        ("tu-p", "pgrep nginx"),
        ("tu-k", "pkill stale_proc"),
        ("tu-t", "test -e /nope"),
    ];
    let mut lines = Vec::new();
    for (id, cmd) in cases {
        lines.push(assistant_line_cmd(id, "Bash", cmd));
        lines.push(user_result_line(
            id,
            json!(""),
            false,
            json!({ "exitCode": 1, "stderr": "" }),
        ));
    }
    let session = write_session(dir.path(), &lines);
    let mut ing = QoderIngestor::open(dir.path()).unwrap();
    let stats = ing.ingest_file(&session, false).unwrap();

    assert_eq!(stats.tool_ok, 0);
    assert_eq!(
        stats.tool_error, 5,
        "假摩擦仍是非零退出，error 闭环必须照记"
    );
    assert_eq!(stats.benign_nonzero, 5);
    assert!(
        stats.friction_by_type.is_empty(),
        "白名单命中不得产 friction: {:?}",
        stats.friction_by_type
    );
    // trace：恰 5 条 error（class=qoder.tool_error），零 friction.detected、零 step.act
    assert_eq!(tags(ing.trace_path()), vec![("error".to_string(), 5)]);
    assert_eq!(error_classes(ing.trace_path()), vec!["qoder.tool_error"; 5]);
    assert!(friction_types(ing.trace_path()).is_empty());

    // 信封留痕口径：data.benign_nonzero=true + error_code 保持 QODER_NONZERO_EXIT（不伪装成 ok）
    let mut pending: BTreeMap<String, PendingToolUse> = BTreeMap::new();
    let mut usage = UsageState::default();
    translate_line(
        1,
        "testfile0000",
        "deadbeef",
        &lines[0],
        &mut pending,
        &mut usage,
    );
    let trs = translate_line(
        2,
        "testfile0000",
        "deadbeef",
        &lines[1],
        &mut pending,
        &mut usage,
    );
    for tr in trs {
        if let dendro_runtime::LineTranslation::Tool {
            envelope, friction, ..
        } = tr
        {
            assert_eq!(envelope.data["benign_nonzero"], json!(true));
            assert_eq!(
                envelope.meta.error_code.as_deref(),
                Some("QODER_NONZERO_EXIT")
            );
            assert!(friction.is_none());
        }
    }
}

// ---------------------------------------------------------------------------
// 8) v2.22 保守边界（防误放）：exit 2 / 143 / 复合链 / python / ls 仍照常记摩擦
// ---------------------------------------------------------------------------

#[test]
fn conservative_boundaries_still_land_friction() {
    let dir = tempdir().unwrap();
    let cases = [
        ("tu-1", "grep -无效参数 foo", 2i64),
        ("tu-2", "pkill victim_proc", 143),
        ("tu-3", "cd /no_such && grep foo bar", 1),
        ("tu-4", "python3 script.py", 1),
        ("tu-5", "ls /definitely/missing", 1),
    ];
    let mut lines = Vec::new();
    for (id, cmd, ec) in cases {
        lines.push(assistant_line_cmd(id, "Bash", cmd));
        lines.push(user_result_line(
            id,
            json!(""),
            false,
            json!({ "exitCode": ec, "stderr": "" }),
        ));
    }
    // 命令缺失（无 tool_use 配对 → name=unknown）也必须 fail-closed 记摩擦
    lines.push(user_result_line(
        "tu-orphan",
        json!("boom"),
        true,
        json!({ "exitCode": 1 }),
    ));
    let session = write_session(dir.path(), &lines);
    let mut ing = QoderIngestor::open(dir.path()).unwrap();
    let stats = ing.ingest_file(&session, false).unwrap();

    assert_eq!(stats.benign_nonzero, 0, "任何边界情况都不得被误判假摩擦");
    assert_eq!(stats.tool_error, 6);
    assert_eq!(
        stats.friction_by_type.get("manual_workaround"),
        Some(&6),
        "5 边界 + 1 未配对全部照常入摩擦账本: {:?}",
        stats.friction_by_type
    );
    let f = friction_types(ing.trace_path());
    assert_eq!(f.len(), 6);
    // 复合链 exit1 首段失败 → FILE_NOT_FOUND 文本规则优先，仍记摩擦（白名单不接管）
    assert!(tags(ing.trace_path()).contains(&("friction.detected".to_string(), 6)));
}
