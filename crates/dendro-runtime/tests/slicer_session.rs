//! H.10 输入切片器 + 会话水位线换窗 + artifacts 白名单联动（全离线，零 LLM）。

use std::path::Path;

use dendro_runtime::context::{ContextAllowlist, SessionTurnSummary};
use dendro_runtime::envelope::ArtifactRef;
use dendro_runtime::session::{RolloverOutcome, RolloverPolicy, SessionState};
use dendro_runtime::slicer::{slice_input, SliceKind, SliceResult, SlicerConfig};
use tempfile::tempdir;

fn turn(id: &str, intent: &str) -> SessionTurnSummary {
    SessionTurnSummary {
        turn_id: id.into(),
        intent_short: intent.into(),
        outcome: "完成".into(),
        digest_sha256: None,
    }
}

fn art(id: &str, sha: &str) -> ArtifactRef {
    ArtifactRef {
        id: id.into(),
        artifact_type: "text".into(),
        mime: "text/plain".into(),
        path: format!("/tmp/{id}"),
        char_count: 10,
        line_count: 2,
        sha256: sha.into(),
    }
}

fn dir_entries(dir: &Path) -> usize {
    std::fs::read_dir(dir).map(|r| r.count()).unwrap_or(0)
}

// ---------------------------------------------------------------------------
// 1) 短输入直通：Inline，零落盘
// ---------------------------------------------------------------------------

#[test]
fn short_input_passes_through_inline_without_spill() {
    let dir = tempdir().unwrap();
    let input = "把下载目录里的照片按日期重命名";
    let out = slice_input(input, dir.path(), &[], &SlicerConfig::default()).unwrap();
    assert_eq!(out, SliceResult::Inline(input.to_string()));
    assert_eq!(dir_entries(dir.path()), 0, "阈值内绝不落盘");
}

// ---------------------------------------------------------------------------
// 2) 策略矩阵：MarkdownToc / LogErrorAnchors / StructuredSample(JSON+CSV) / LineChunks
//    且 compact_input 完整保留末 tail_lines 行用户意图
// ---------------------------------------------------------------------------

fn assert_tail_preserved(compact: &str, input: &str, cfg: &SlicerConfig) {
    let lines: Vec<&str> = input.lines().collect();
    let tail = &lines[lines.len() - cfg.tail_lines..];
    for l in tail {
        assert!(compact.contains(l), "末行用户意图缺失: {l}");
    }
    // 末行必须出现在 compact 的「用户意图」段
    let seg = compact.split("--- 末").nth(1).expect("有末段");
    assert!(seg.contains(tail[0]), "{seg}");
}

#[test]
fn strategy_matrix_picks_deterministic_kind_and_keeps_tail() {
    let cfg = SlicerConfig::default();

    // (a) MarkdownToc：ATX 标题优先
    let dir = tempdir().unwrap();
    let md = format!(
        "# 总览\n\n{}\n\n## 契约\n\n{}\n请对照以上两节核查条款。\n",
        "第一节正文填充。".repeat(80),
        "第二节正文填充。".repeat(80)
    );
    let out = slice_input(&md, dir.path(), &[], &cfg).unwrap();
    match out {
        SliceResult::Sliced {
            kind,
            ref toc,
            ref artifact,
            ref compact_input,
            deduplicated,
        } => {
            assert_eq!(kind, SliceKind::MarkdownToc);
            assert!(!deduplicated);
            assert_eq!(toc.len(), 2);
            assert_eq!(toc[0].section, "总览");
            assert!(artifact.path.ends_with(".md"), "{}", artifact.path);
            assert_eq!(artifact.mime, "text/markdown");
            assert!(compact_input.contains("- "), "{compact_input}");
            assert_tail_preserved(compact_input, &md, &cfg);
        }
        other => panic!("应 MarkdownToc，实际 {other:?}"),
    }

    // (b) LogErrorAnchors：无标题、报错行密度达标
    let dir = tempdir().unwrap();
    let mut log = String::from("system boot sequence started\n");
    for i in 0..30 {
        log.push_str(&format!("normal operation line {i} padding text\n"));
        if i == 5 {
            log.push_str("kernel: error: disk read failure at sector 42\n");
        }
        if i == 20 {
            log.push_str("worker thread panic at pool-3\n");
        }
    }
    log.push_str("请根据以上日志定位故障根因。\n");
    let out = slice_input(&log, dir.path(), &[], &cfg).unwrap();
    match out {
        SliceResult::Sliced {
            kind,
            ref compact_input,
            ref artifact,
            ..
        } => {
            assert_eq!(kind, SliceKind::LogErrorAnchors);
            assert!(
                compact_input.contains("error: disk read failure"),
                "{compact_input}"
            );
            assert!(compact_input.contains("panic at pool-3"));
            assert!(artifact.path.ends_with(".txt"));
            assert_tail_preserved(compact_input, &log, &cfg);
        }
        other => panic!("应 LogErrorAnchors，实际 {other:?}"),
    }

    // (c) StructuredSample：CSV 表头 + 总行数 + 前 3 行样例
    let dir = tempdir().unwrap();
    let mut csv = String::from("name,size,kind\n");
    for i in 0..60 {
        csv.push_str(&format!("file{i},{i},doc\n"));
    }
    csv.push_str("请汇总以上清单的总大小。\n");
    let out = slice_input(&csv, dir.path(), &[], &cfg).unwrap();
    match out {
        SliceResult::Sliced {
            kind,
            ref compact_input,
            ..
        } => {
            assert_eq!(kind, SliceKind::StructuredSample);
            assert!(
                compact_input.contains("CSV 表头: name,size,kind"),
                "{compact_input}"
            );
            assert!(compact_input.contains("总行数: 62"));
            assert!(compact_input.contains("file0,0,doc"));
            assert_tail_preserved(compact_input, &csv, &cfg);
        }
        other => panic!("应 StructuredSample(CSV)，实际 {other:?}"),
    }

    // (d) StructuredSample：JSON 对象顶层键
    let dir = tempdir().unwrap();
    let obj = serde_json::json!({
        "alpha": "甲".repeat(500),
        "beta": "乙".repeat(500),
        "gamma": [1, 2, 3],
    });
    let js = serde_json::to_string_pretty(&obj).unwrap();
    let out = slice_input(&js, dir.path(), &[], &cfg).unwrap();
    match out {
        SliceResult::Sliced {
            kind,
            ref compact_input,
            ..
        } => {
            assert_eq!(kind, SliceKind::StructuredSample);
            assert!(
                compact_input.contains("JSON 顶层键: alpha, beta, gamma"),
                "{compact_input}"
            );
            assert_tail_preserved(compact_input, &js, &cfg);
        }
        other => panic!("应 StructuredSample(JSON)，实际 {other:?}"),
    }

    // (e) LineChunks 兜底：无标题/无报错/无结构的纯长文
    let dir = tempdir().unwrap();
    let mut plain = String::new();
    for i in 0..250 {
        plain.push_str(&format!("第 {i} 行普通叙述文本没有特殊结构\n"));
    }
    plain.push_str("请通读全文后回答末尾的问题。\n");
    let out = slice_input(&plain, dir.path(), &[], &cfg).unwrap();
    match out {
        SliceResult::Sliced {
            kind,
            ref toc,
            ref compact_input,
            ..
        } => {
            assert_eq!(kind, SliceKind::LineChunks);
            assert_eq!(toc.len(), 3, "251 行 / 100 = 3 段");
            assert_eq!(toc[0].section, "lines 1-100");
            assert_eq!(toc[2].lines, [201, 251]);
            assert!(compact_input.contains("chunk-001"));
            assert_tail_preserved(compact_input, &plain, &cfg);
        }
        other => panic!("应 LineChunks，实际 {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// 3) sha256 去重：第二次 deduplicated=true、复用引用、盘上仅 1 个文件
// ---------------------------------------------------------------------------

#[test]
fn identical_input_is_deduplicated_by_sha256() {
    let dir = tempdir().unwrap();
    let long = "重复内容行。\n".repeat(120); // > 800 字符
    let first = slice_input(&long, dir.path(), &[], &SlicerConfig::default()).unwrap();
    let SliceResult::Sliced {
        artifact: a1,
        deduplicated: d1,
        ..
    } = first
    else {
        panic!("应切片");
    };
    assert!(!d1);
    assert_eq!(dir_entries(dir.path()), 1);

    let second = slice_input(
        &long,
        dir.path(),
        std::slice::from_ref(&a1),
        &SlicerConfig::default(),
    )
    .unwrap();
    let SliceResult::Sliced {
        artifact: a2,
        deduplicated: d2,
        ..
    } = second
    else {
        panic!("应切片");
    };
    assert!(d2, "同 sha256 必须命中去重");
    assert_eq!(a2, a1, "复用同一 ArtifactRef");
    assert_eq!(dir_entries(dir.path()), 1, "零重复落盘");
}

// ---------------------------------------------------------------------------
// 4) 冻结前缀不变性：未达水位连追 2 轮 → Kept，checkpoint JSON 逐字节一致
// ---------------------------------------------------------------------------

#[test]
fn checkpoint_is_byte_frozen_below_watermark() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let mut state = SessionState::load_or_new(root, "s-frozen").unwrap();
    assert_eq!(state.checkpoint.epoch, 0);

    let policy = RolloverPolicy::default();
    state.recent_turns.push(turn("t-1", "第一轮意图"));
    let r1 = state
        .maybe_rollover(root, 100, 4096, &policy, &["f.a".into()], &[])
        .unwrap();
    assert_eq!(r1, RolloverOutcome::Kept);
    let frozen = serde_json::to_vec(&state.checkpoint).unwrap();
    // Kept 时绝不写盘（session.json 不存在）
    assert!(!root.join("session.json").exists(), "Kept 零写入");

    state.recent_turns.push(turn("t-2", "第二轮意图"));
    let r2 = state
        .maybe_rollover(root, 200, 4096, &policy, &["f.b".into()], &[])
        .unwrap();
    assert_eq!(r2, RolloverOutcome::Kept);
    let frozen2 = serde_json::to_vec(&state.checkpoint).unwrap();
    assert_eq!(frozen, frozen2, "同 epoch 内 checkpoint 字节级冻结");
    assert!(
        state.checkpoint.confirmed_fact_ids.is_empty(),
        "Kept 不合并"
    );
}

// ---------------------------------------------------------------------------
// 5) 双水位滞回换窗：token 高水位 / 轮次上限分别触发 + still_over_target 告警
// ---------------------------------------------------------------------------

#[test]
fn dual_watermark_rollover_archives_and_advances_epoch() {
    // (a) token 高水位触发：900 > 0.75*1000；轮次少 → 回落有限 → still_over_target=true
    let dir = tempdir().unwrap();
    let root = dir.path();
    let mut state = SessionState::load_or_new(root, "s-token").unwrap();
    state.recent_turns.push(turn("t-1", "短"));
    state.recent_turns.push(turn("t-2", "短"));
    let outcome = state
        .maybe_rollover(
            root,
            900,
            1000,
            &RolloverPolicy::default(),
            &["f.b".into(), "f.a".into(), "f.a".into()],
            &["p-1".into()],
        )
        .unwrap();
    match outcome {
        RolloverOutcome::RolledOver {
            old_epoch,
            new_epoch,
            archived_turns,
            still_over_target,
        } => {
            assert_eq!((old_epoch, new_epoch, archived_turns), (0, 1, 2));
            assert!(still_over_target, "回落估算 900-小额 < 仍高于 400");
        }
        other => panic!("应 RolledOver，实际 {other:?}"),
    }
    // 归档完整：session-0.jsonl 两行、逐行可解析回原轮次
    let archive = std::fs::read_to_string(root.join("session-0.jsonl")).unwrap();
    let rows: Vec<SessionTurnSummary> = archive
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(rows, vec![turn("t-1", "短"), turn("t-2", "短")]);
    // epoch 递增、热窗清空、合并去重（有序）、session.json 已重写
    assert_eq!(state.checkpoint.epoch, 1);
    assert!(state.recent_turns.is_empty());
    assert_eq!(state.checkpoint.confirmed_fact_ids, ["f.a", "f.b"]);
    assert_eq!(state.checkpoint.pending_proposal_ids, ["p-1"]);
    let reloaded = SessionState::load_or_new(root, "s-token").unwrap();
    assert_eq!(reloaded.checkpoint.epoch, 1, "换窗后持久化可回读");

    // (b) 轮次上限触发：est 低于高水位，6 轮 >= max_recent_turns；轮次占比大 → 回落到目标以下
    let dir = tempdir().unwrap();
    let root = dir.path();
    let mut state = SessionState::load_or_new(root, "s-turns").unwrap();
    for i in 0..6 {
        state.recent_turns.push(turn(
            &format!("t-{i}"),
            &format!("第 {i} 轮反复确认批量重命名的目标目录与命名规则细节"),
        ));
    }
    let outcome = state
        .maybe_rollover(root, 700, 2000, &RolloverPolicy::default(), &[], &[])
        .unwrap();
    match outcome {
        RolloverOutcome::RolledOver {
            old_epoch,
            new_epoch,
            archived_turns,
            still_over_target,
        } => {
            assert_eq!((old_epoch, new_epoch, archived_turns), (0, 1, 6));
            assert!(!still_over_target, "6 轮长摘要释放后应回落到目标水位以下");
        }
        other => panic!("应 RolledOver，实际 {other:?}"),
    }
    assert_eq!(
        std::fs::read_to_string(root.join("session-0.jsonl"))
            .unwrap()
            .lines()
            .count(),
        6
    );
    // 二次换窗：epoch 继续递增，归档按 epoch 分文件
    for i in 0..6 {
        state.recent_turns.push(turn(&format!("u-{i}"), "又一轮"));
    }
    let outcome = state
        .maybe_rollover(root, 100, 2000, &RolloverPolicy::default(), &[], &[])
        .unwrap();
    assert_eq!(
        outcome,
        RolloverOutcome::RolledOver {
            old_epoch: 1,
            new_epoch: 2,
            archived_turns: 6,
            still_over_target: false
        }
    );
    assert!(root.join("session-1.jsonl").exists());
}

// ---------------------------------------------------------------------------
// 6) ContextAllowlist.artifacts 隔离：会话内注册 true / 伪造 id false
// ---------------------------------------------------------------------------

#[test]
fn allowlist_artifacts_only_contains_session_registered_ids() {
    let mut state = SessionState {
        session_id: "s-art".into(),
        checkpoint: dendro_runtime::SessionCheckpoint {
            epoch: 0,
            active_goal: None,
            confirmed_fact_ids: vec![],
            pending_proposal_ids: vec![],
            cold_artifact_refs: vec![],
        },
        recent_turns: vec![],
    };
    state.register_artifact(art("art-aaaa1111", "aa11"));
    // 同 sha256 去重：不重复注册
    state.register_artifact(art("art-dup", "aa11"));
    state.register_artifact(art("art-bbbb2222", "bb22"));
    assert_eq!(state.checkpoint.cold_artifact_refs.len(), 2);

    let ids = state.allowed_artifact_ids();
    assert_eq!(ids, ["art-aaaa1111", "art-bbbb2222"]);

    // 默认 allowlist 的 artifacts 为空；with_artifacts 注入后才放行
    let empty = ContextAllowlist::default();
    assert!(!empty.contains_artifact("art-aaaa1111"));
    let allow = empty.with_artifacts(ids);
    assert!(allow.contains_artifact("art-aaaa1111"));
    assert!(allow.contains_artifact("art-bbbb2222"));
    assert!(
        !allow.contains_artifact("art-forged9999"),
        "外部伪造 id 必须拒绝"
    );
    assert!(!allow.contains_artifact("art-dup"), "去重引用不在白名单");
}
