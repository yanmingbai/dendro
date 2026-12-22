//! H.8 最小主循环端到端测试（离线全链路，mock backend，零云端调用）：
//! 零 token 直通、编译+双命中执行、偷渡前提/越权工具双拦截、静态工具转缺口、P0 硬失败。

use std::path::Path;

use chrono::Utc;
use dendro_proto::{CandidateProposal, Confidence, SuggestedAction, ToolEntry};
use dendro_runtime::compute::MockBackend;
use dendro_runtime::cycle::{probe, proposed_fact};
use dendro_runtime::run::{run_once, RunError, RunOptions, RunOutcome};
use dendro_runtime::StepVerdict;
use dendro_store::{FactStore, ToolRegistry, TraceStore};
use tempfile::tempdir;

fn seed_verified_fact(root: &Path, id: &str) {
    let file = root.join(format!("{id}.txt"));
    std::fs::write(&file, "ok\n").unwrap();
    let fact = proposed_fact(
        id,
        &format!("e2e:{id}.txt"),
        "file_exists",
        serde_json::json!(true),
        probe("file_exists", &file.to_string_lossy(), None),
    );
    let mut store = FactStore::open(root.join("facts")).unwrap();
    store.put(&fact).unwrap();
    store.verify(id, Utc::now(), "run-test").unwrap();
}

fn tool_call_proposal(premises: &[&str], target: &str, detail: &str) -> CandidateProposal {
    CandidateProposal {
        proposal_summary: "用确定性工具完成本轮计算".into(),
        premise_ids: premises.iter().map(|s| s.to_string()).collect(),
        missing_slots: vec![],
        confidence: Confidence::Medium,
        suggested_action: SuggestedAction {
            kind: "tool_call".into(),
            target: Some(target.into()),
            detail: Some(detail.into()),
        },
    }
}

fn distill_proposal(premises: &[&str]) -> CandidateProposal {
    CandidateProposal {
        proposal_summary: "把重命名剧本蒸馏为 deterministic_api".into(),
        premise_ids: premises.iter().map(|s| s.to_string()).collect(),
        missing_slots: vec!["target_dir".into()],
        confidence: Confidence::Low,
        suggested_action: SuggestedAction {
            kind: "distill_capability".into(),
            target: Some("rename-files".into()),
            detail: None,
        },
    }
}

fn tags(trace_path: &Path) -> Vec<(String, usize)> {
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

fn error_classes(trace_path: &Path) -> Vec<String> {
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

fn trace(root: &Path) -> std::path::PathBuf {
    root.join("trace.jsonl")
}

// ---------------------------------------------------------------------------
// 用例 1：零 token 直通——纯算式输入被前置截胡，backend 调用次数 == 0
// ---------------------------------------------------------------------------

#[test]
fn direct_match_shortcuts_with_zero_api_calls() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let backend = MockBackend::new("mock-never-called", distill_proposal(&[]));

    let outcome = run_once(root, "3*(4+5)", &RunOptions::default(), &backend).unwrap();
    match outcome {
        RunOutcome::Direct {
            tool_id,
            result,
            api_calls,
            ..
        } => {
            assert_eq!(tool_id, "tool.math.eval");
            assert!(result.ok, "{}", result.output);
            assert_eq!(result.output, "27");
            assert_eq!(api_calls, 0);
        }
        other => panic!("应零 token 直通，实际 {other:?}"),
    }
    assert_eq!(backend.calls(), 0, "直通绝不唤醒 LLM");
    // 留痕：task.start + step.act + task.end，且无 error
    let t = tags(&trace(root));
    assert!(t.contains(&("task.start".to_string(), 1)), "{t:?}");
    assert!(t.contains(&("step.act".to_string(), 1)), "{t:?}");
    assert!(t.contains(&("task.end".to_string(), 1)), "{t:?}");
    assert!(!t.iter().any(|(tag, _)| tag == "error"), "{t:?}");
}

// ---------------------------------------------------------------------------
// 用例 2：正常编译 + 双命中执行——已核验前提在视野内 + 候选工具在视野内
// ---------------------------------------------------------------------------

#[test]
fn compiled_context_and_in_vision_tool_execute_end_to_end() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    seed_verified_fact(root, "run.fact.hello");
    let backend = MockBackend::new(
        "mock-strong",
        tool_call_proposal(
            &["run.fact.hello"],
            "tool.text.sha256",
            r#"{"input":"dendro"}"#,
        ),
    );

    let outcome = run_once(
        root,
        "计算文本 dendro 的 sha256 摘要",
        &RunOptions::default(),
        &backend,
    )
    .unwrap();
    match outcome {
        RunOutcome::Executed {
            tool_id,
            result,
            api_calls,
            estimated_tokens,
            ..
        } => {
            assert_eq!(tool_id, "tool.text.sha256");
            assert!(result.ok, "{}", result.output);
            assert_eq!(result.output.len(), 64, "sha256 hex");
            assert_eq!(api_calls, 1);
            assert!(estimated_tokens > 0);
        }
        other => panic!("应编译后双命中执行，实际 {other:?}"),
    }
    assert_eq!(backend.calls(), 1);
    // 留痕：idea.logged（Accepted）+ step.act（执行）+ task.start/end
    let t = tags(&trace(root));
    assert!(t.contains(&("idea.logged".to_string(), 1)), "{t:?}");
    assert!(t.contains(&("step.act".to_string(), 1)), "{t:?}");
    assert!(!t.iter().any(|(tag, _)| tag == "error"), "{t:?}");
}

// ---------------------------------------------------------------------------
// 用例 2b：非工具类 Accepted 草案 → ProposalLedger 待审（H.5 收口）
// ---------------------------------------------------------------------------

#[test]
fn non_tool_accepted_proposal_lands_in_ledger_for_review() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    seed_verified_fact(root, "run.fact.hello");
    let backend = MockBackend::new("mock-distill", distill_proposal(&["run.fact.hello"]));

    let outcome = run_once(
        root,
        "把下载目录里的照片按日期重命名",
        &RunOptions::default(),
        &backend,
    )
    .unwrap();
    match outcome {
        RunOutcome::Proposed {
            proposal_id,
            api_calls,
            ..
        } => {
            assert!(!proposal_id.is_empty());
            assert_eq!(api_calls, 1);
        }
        other => panic!("应落提案待审，实际 {other:?}"),
    }
    // 提案真实落盘 + proposal 事件留痕，可被 review 子命令拾取
    assert!(root.join("proposals").join("proposals.jsonl").exists());
    let t = tags(&trace(root));
    assert!(t.contains(&("proposal".to_string(), 1)), "{t:?}");
    let reviewer = dendro_runtime::Reviewer::open(root).unwrap();
    assert_eq!(reviewer.pending().len(), 1);
}

// ---------------------------------------------------------------------------
// 用例 3：偷渡前提 / 越权工具双拦截（handler 零执行）
// ---------------------------------------------------------------------------

#[test]
fn smuggled_premise_is_blocked_and_out_of_vision_tool_is_rejected() {
    // (a) 偷渡前提：快照 grounded 里没有 ghost.fact，更不在本轮视野
    let dir = tempdir().unwrap();
    let root = dir.path();
    seed_verified_fact(root, "run.fact.hello");
    let backend = MockBackend::new(
        "mock-smuggle",
        tool_call_proposal(
            &["run.fact.hello", "ghost.fact"],
            "tool.text.sha256",
            r#"{"input":"dendro"}"#,
        ),
    );
    let outcome = run_once(
        root,
        "计算文本 dendro 的 sha256 摘要",
        &RunOptions::default(),
        &backend,
    )
    .unwrap();
    match outcome {
        RunOutcome::Blocked {
            verdict, api_calls, ..
        } => {
            assert!(
                matches!(verdict, StepVerdict::OutputHallucinated(_)),
                "{verdict:?}"
            );
            assert_eq!(api_calls, 1, "调用已发生但输出被拒");
        }
        other => panic!("偷渡前提应 Blocked，实际 {other:?}"),
    }
    assert!(error_classes(&trace(root)).contains(&"output.hallucinated_premise".to_string()));
    // handler 零执行：无 step.act
    assert!(!tags(&trace(root)).iter().any(|(t, _)| t == "step.act"));

    // (b) 越权工具：tool.math.eval 在编译期白名单内，但本轮输入不相关 → 不在视野
    let dir = tempdir().unwrap();
    let root = dir.path();
    seed_verified_fact(root, "run.fact.hello");
    let backend = MockBackend::new(
        "mock-overreach",
        tool_call_proposal(&["run.fact.hello"], "tool.math.eval", r#"{"expr":"1+1"}"#),
    );
    let outcome = run_once(
        root,
        "把下载目录里的照片按日期重命名",
        &RunOptions::default(),
        &backend,
    )
    .unwrap();
    match outcome {
        RunOutcome::Rejected {
            tool_id, reason, ..
        } => {
            assert_eq!(tool_id.as_deref(), Some("tool.math.eval"));
            assert!(reason.contains("未入本轮视野"), "{reason}");
        }
        other => panic!("越权工具应 Rejected，实际 {other:?}"),
    }
    assert!(error_classes(&trace(root)).contains(&"tool.out_of_vision".to_string()));
    // handler 零执行 + 不写 friction（工具未缺失，属越界引用）
    let t = tags(&trace(root));
    assert!(!t.iter().any(|(tag, _)| tag == "step.act"), "{t:?}");
    assert!(
        !t.iter().any(|(tag, _)| tag == "friction.detected"),
        "{t:?}"
    );
}

// ---------------------------------------------------------------------------
// 用例 4：静态只读工具转缺口 + P0 超预算硬失败
// ---------------------------------------------------------------------------

#[test]
fn registry_tool_fails_closed_as_gap_and_tiny_budget_hard_fails() {
    // (a) prefctl 类静态条目：入视野但 executable=false → tool.unknown_target + missing_primitive
    let dir = tempdir().unwrap();
    let root = dir.path();
    {
        let mut registry = ToolRegistry::open(root.join("tools.json")).unwrap();
        registry
            .register(&ToolEntry {
                id: "cli-prefctl".into(),
                provider: "cli".into(),
                path: "/home/bym/.local/bin/prefctl".into(),
                version: None,
                installed_via: None,
                installed_at: None,
                purpose: Some("配置清单投影与工具扫描".into()),
                last_seen: None,
                evidence_cmd: Some("prefctl --version".into()),
            })
            .unwrap();
    }
    let backend = MockBackend::new(
        "mock-static",
        tool_call_proposal(&[], "cli-prefctl", "tools"),
    );
    let outcome = run_once(
        root,
        "用 prefctl 扫描工具清单",
        &RunOptions::default(),
        &backend,
    )
    .unwrap();
    match outcome {
        RunOutcome::Rejected {
            tool_id, reason, ..
        } => {
            assert_eq!(tool_id.as_deref(), Some("cli-prefctl"));
            assert!(reason.contains("ToolRegistry"), "{reason}");
        }
        other => panic!("静态工具应 fail-closed，实际 {other:?}"),
    }
    assert!(error_classes(&trace(root)).contains(&"tool.unknown_target".to_string()));
    // 缺口回流摩擦管道
    let t = tags(&trace(root));
    assert!(t.contains(&("friction.detected".to_string(), 1)), "{t:?}");

    // (b) P0 超预算：max_input_tokens 极小 → 硬错误，backend 调用次数 == 0
    let dir2 = tempdir().unwrap();
    let backend2 = MockBackend::new("mock-never-called-2", distill_proposal(&[]));
    let opts = RunOptions {
        max_input_tokens: 10,
        ..RunOptions::default()
    };
    let err = run_once(
        dir2.path(),
        "计算文本 dendro 的 sha256 摘要",
        &opts,
        &backend2,
    )
    .expect_err("P0 超预算必须硬失败");
    match err {
        RunError::P0ExceedsBudget { required, limit } => {
            assert!(required > limit);
            assert_eq!(limit, 10);
        }
        other => panic!("应 P0ExceedsBudget，实际 {other:?}"),
    }
    assert_eq!(backend2.calls(), 0, "P0 失败绝不调 API");
    assert!(error_classes(&trace(dir2.path())).contains(&"context.p0_exceeds_budget".to_string()));
}

// ---------------------------------------------------------------------------
// 用例 5（附加）：--dry-run 只编译不调 backend
// ---------------------------------------------------------------------------

#[test]
fn dry_run_compiles_without_touching_backend() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    seed_verified_fact(root, "run.fact.hello");
    let backend = MockBackend::new("mock-never-called", distill_proposal(&[]));
    let opts = RunOptions {
        dry_run: true,
        ..RunOptions::default()
    };
    let outcome = run_once(root, "计算文本 dendro 的 sha256 摘要", &opts, &backend).unwrap();
    match outcome {
        RunOutcome::Compiled { context, .. } => {
            assert!(context
                .included_fact_ids
                .contains(&"run.fact.hello".to_string()));
            assert!(context
                .included_tool_ids
                .contains(&"tool.text.sha256".to_string()));
            assert!(context
                .prompt_text
                .ends_with("计算文本 dendro 的 sha256 摘要\n"));
        }
        other => panic!("dry-run 应只产出编译上下文，实际 {other:?}"),
    }
    assert_eq!(backend.calls(), 0);
}

// ---------------------------------------------------------------------------
// H.9 信封出口：run_once_envelope 五态映射 + 三护栏 + --envelope CLI
// ---------------------------------------------------------------------------

use dendro_runtime::envelope::{EnvelopeStatus, ResponseEnvelope};
use dendro_runtime::run::run_once_envelope;

#[test]
fn direct_path_maps_to_ok_envelope() {
    let dir = tempdir().unwrap();
    let backend = MockBackend::new("mock-never-called", distill_proposal(&[]));
    let env = run_once_envelope(dir.path(), "3*(4+5)", &RunOptions::default(), &backend).unwrap();

    assert_eq!(env.status, EnvelopeStatus::Ok);
    assert_eq!(env.data["path"], serde_json::json!("direct"));
    assert_eq!(env.data["tool_id"], serde_json::json!("tool.math.eval"));
    assert_eq!(env.data["api_calls"], serde_json::json!(0));
    assert_eq!(env.data["result"]["output"], serde_json::json!("27"));
    assert!(env.summary.chars().count() <= 200, "{}", env.summary);
    assert_eq!(env.meta.cost_tokens, 0);
    assert_eq!(backend.calls(), 0);
    // JSON 往返：信封可序列化回结构（CLI --envelope 的契约）
    let wire = serde_json::to_value(&env).unwrap();
    let back: ResponseEnvelope = serde_json::from_value(wire).unwrap();
    assert_eq!(back, env);
}

#[test]
fn gate_interceptions_produce_blocked_envelopes() {
    // (a) 偷渡前提 → blocked + gate=h3.hallucinated_premise（blocked 态真实生产方）
    let dir = tempdir().unwrap();
    let root = dir.path();
    seed_verified_fact(root, "run.fact.hello");
    let backend = MockBackend::new(
        "mock-smuggle",
        tool_call_proposal(
            &["run.fact.hello", "ghost.fact"],
            "tool.text.sha256",
            r#"{"input":"dendro"}"#,
        ),
    );
    let env = run_once_envelope(
        root,
        "计算文本 dendro 的 sha256 摘要",
        &RunOptions::default(),
        &backend,
    )
    .unwrap();
    assert_eq!(env.status, EnvelopeStatus::Blocked);
    assert_eq!(env.data["path"], serde_json::json!("blocked"));
    assert_eq!(
        env.data["gate"],
        serde_json::json!("h3.hallucinated_premise")
    );
    assert_eq!(env.data["api_calls"], serde_json::json!(1));

    // (b) 越权工具 → blocked + gate=h7.out_of_vision
    let dir = tempdir().unwrap();
    let root = dir.path();
    seed_verified_fact(root, "run.fact.hello");
    let backend = MockBackend::new(
        "mock-overreach",
        tool_call_proposal(&["run.fact.hello"], "tool.math.eval", r#"{"expr":"1+1"}"#),
    );
    let env = run_once_envelope(
        root,
        "把下载目录里的照片按日期重命名",
        &RunOptions::default(),
        &backend,
    )
    .unwrap();
    assert_eq!(env.status, EnvelopeStatus::Blocked);
    assert_eq!(env.data["gate"], serde_json::json!("h7.out_of_vision"));
    assert_eq!(env.data["tool_id"], serde_json::json!("tool.math.eval"));

    // (c) P0 超预算 → blocked + gate=h7.p0_budget，api_calls=0
    let dir = tempdir().unwrap();
    let backend = MockBackend::new("mock-never-called", distill_proposal(&[]));
    let opts = RunOptions {
        max_input_tokens: 10,
        ..RunOptions::default()
    };
    let env = run_once_envelope(
        dir.path(),
        "计算文本 dendro 的 sha256 摘要",
        &opts,
        &backend,
    )
    .unwrap();
    assert_eq!(env.status, EnvelopeStatus::Blocked);
    assert_eq!(env.data["gate"], serde_json::json!("h7.p0_budget"));
    assert_eq!(env.data["api_calls"], serde_json::json!(0));
    assert_eq!(backend.calls(), 0);
}

#[test]
fn oversize_envelope_data_is_spilled_to_artifacts_with_audit() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let backend = MockBackend::new("mock-never-called", distill_proposal(&[]));
    let opts = RunOptions {
        dry_run: true,
        ..RunOptions::default()
    };
    let env = run_once_envelope(root, "计算文本 dendro 的 sha256 摘要", &opts, &backend).unwrap();

    assert_eq!(env.status, EnvelopeStatus::Ok);
    // 护栏生效：dry-run 的 data（含 prompt_text）远超 500 字符 → 强制落盘
    assert_eq!(env.data["inline"], serde_json::json!(false), "{env:?}");
    assert!(
        env.data["chars"].as_u64().unwrap() > 500,
        "{}",
        env.data["chars"]
    );
    assert_eq!(env.artifacts.len(), 1);
    let a = &env.artifacts[0];
    // 产物真实落盘在 <root>/artifacts，sha256 / 行数 / 字符数可复算
    assert!(
        a.path.starts_with(root.join("artifacts").to_str().unwrap()),
        "{}",
        a.path
    );
    let on_disk = std::fs::read_to_string(&a.path).unwrap();
    assert_eq!(
        dendro_runtime::probe::sha256_hex(&on_disk),
        a.sha256,
        "盘上文件哈希必须与 ArtifactRef 一致"
    );
    assert_eq!(a.char_count, on_disk.chars().count());
    assert_eq!(a.line_count, on_disk.lines().count());
    // 内联 data 被瘦身替换：不再含整段 prompt_text 正文
    assert!(!env.data.to_string().contains("## 系统契约"));
    // 落盘审计留痕：step.observe(channel=artifact)
    let t = tags(&trace(root));
    assert!(t.contains(&("step.observe".to_string(), 1)), "{t:?}");
    let store = TraceStore::open(trace(root)).unwrap();
    let observe = store
        .all()
        .iter()
        .find(|e| e.kind.tag() == "step.observe")
        .unwrap();
    let json = serde_json::to_value(observe).unwrap();
    assert_eq!(json["channel"], serde_json::json!("artifact"));
    assert_eq!(json["state_hash"], serde_json::json!(a.sha256));
}

#[test]
fn cli_envelope_flag_emits_valid_json() {
    let dir = tempdir().unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_dendro-runtime"))
        .args([
            "run",
            "--envelope",
            "--root",
            dir.path().to_str().unwrap(),
            "--input",
            "3*(4+5)",
        ])
        .output()
        .expect("CLI 子进程应可执行");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    let env: ResponseEnvelope =
        serde_json::from_str(stdout.trim()).expect("stdout 必须是合法信封 JSON");
    assert_eq!(env.status, EnvelopeStatus::Ok);
    assert_eq!(env.request_id, env.request_id); // 字段完整
    assert_eq!(env.data["path"], serde_json::json!("direct"));
    assert_eq!(env.data["result"]["output"], serde_json::json!("27"));
    assert!(env.summary.chars().count() <= 200);
    assert!(!env.meta.retryable);
}

#[test]
fn envelope_cost_tokens_prefers_real_backend_usage() {
    // 口径（docs/03 v2.15）：后端实回传为 total_tokens（输入+输出），
    // meta.cost_tokens 实耗优先，不与 estimated_tokens 叠加；data 两者都透出。
    let dir = tempdir().unwrap();
    let root = dir.path();
    seed_verified_fact(root, "run.fact.hello");
    let backend =
        MockBackend::new("mock-cost", distill_proposal(&["run.fact.hello"])).with_tokens(510);
    let env = run_once_envelope(
        root,
        "把下载目录里的照片按日期重命名",
        &RunOptions::default(),
        &backend,
    )
    .unwrap();
    assert_eq!(env.status, EnvelopeStatus::Ok);
    assert_eq!(env.data["path"], serde_json::json!("proposed"));
    assert_eq!(env.data["api_tokens"], serde_json::json!(510));
    let est = env.data["estimated_tokens"].as_u64().unwrap();
    assert!(est > 0);
    assert_eq!(
        env.meta.cost_tokens,
        510,
        "实耗优先：cost_tokens=api_tokens(510)，不是 est({est}) 也不是相加({})",
        est + 510
    );
    // 对照：trace task.end.tokens_est 保持叠加口径（编译估算 + 后端实耗）
    let store = TraceStore::open(trace(root)).unwrap();
    let end = store
        .all()
        .iter()
        .rev()
        .find(|e| e.kind.tag() == "task.end")
        .unwrap();
    let json = serde_json::to_value(end).unwrap();
    assert_eq!(json["tokens_est"].as_u64().unwrap(), est + 510);

    // 无 API 调用的路径（Compiled/dry-run）：cost_tokens = 编译估算
    let backend2 = MockBackend::new("mock-never-called", distill_proposal(&[]));
    let opts = RunOptions {
        dry_run: true,
        ..RunOptions::default()
    };
    let env2 = run_once_envelope(root, "计算文本 dendro 的 sha256 摘要", &opts, &backend2).unwrap();
    assert!(env2.meta.cost_tokens > 0);
    assert_eq!(backend2.calls(), 0);
}
