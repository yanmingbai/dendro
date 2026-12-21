//! K1 中止 / K3 预算 / tools-import 的单元与端到端测试（docs/03 I）。

use std::time::Duration;

use dendro_proto::FactStatus;
use dendro_runtime::abort::AbortHandle;
use dendro_runtime::budget::{BudgetDimension, BudgetGuard, BudgetLimits, BudgetUsage};
use dendro_runtime::cycle::{probe, proposed_fact, FactCycle};
use dendro_runtime::probe::{ProbeRunner, ProbeVerdict};
use dendro_runtime::tools_import::{adapt_entry, import_json};
use dendro_store::{CapabilityStore, ToolRegistry, TraceStore};
use tempfile::tempdir;

// ---------- K3 预算计数器 ----------

#[test]
fn budget_dimensions_intercept_precisely_without_overdraft() {
    // steps 维度：限额 2
    let mut g = BudgetGuard::new(BudgetLimits {
        max_steps: Some(2),
        ..BudgetLimits::default()
    });
    let one_step = BudgetUsage {
        steps: 1,
        ..BudgetUsage::default()
    };
    g.consume(one_step).unwrap();
    let snap = g.consume(one_step).unwrap();
    assert_eq!(snap.usage.steps, 2);
    assert_eq!(snap.remaining.steps, Some(0));
    assert!(g.is_exhausted(), "used == limit 即耗尽（零成本预检口径）");
    let err = g.consume(one_step).unwrap_err();
    assert_eq!(err.dimension, BudgetDimension::Steps);
    assert_eq!(err.limit, 2);
    assert_eq!(err.current, 3, "current 是本次将达到的投影值");
    assert_eq!(g.usage().steps, 2, "拒绝后状态不变，不透支");
    assert!(g.precheck().is_err());

    // tokens 维度：限额 10，一次 consume 触顶
    let mut g = BudgetGuard::new(BudgetLimits {
        max_tokens: Some(10),
        ..BudgetLimits::default()
    });
    g.consume(BudgetUsage {
        tokens: 10,
        ..BudgetUsage::default()
    })
    .unwrap();
    let err = g
        .consume(BudgetUsage {
            tokens: 1,
            ..BudgetUsage::default()
        })
        .unwrap_err();
    assert_eq!(err.dimension, BudgetDimension::Tokens);
    assert_eq!(g.usage().tokens, 10);

    // calls 维度
    let mut g = BudgetGuard::new(BudgetLimits {
        max_calls: Some(1),
        ..BudgetLimits::default()
    });
    g.consume(BudgetUsage {
        calls: 1,
        ..BudgetUsage::default()
    })
    .unwrap();
    let err = g
        .consume(BudgetUsage {
            calls: 1,
            ..BudgetUsage::default()
        })
        .unwrap_err();
    assert_eq!(err.dimension, BudgetDimension::Calls);

    // wall 维度：真实时钟折叠
    let mut g = BudgetGuard::new(BudgetLimits {
        max_wall_ms: Some(20),
        ..BudgetLimits::default()
    });
    std::thread::sleep(Duration::from_millis(40));
    g.sync_wall();
    let err = g.precheck().unwrap_err();
    assert_eq!(err.dimension, BudgetDimension::WallMs);
    assert_eq!(err.limit, 20);
    assert!(err.current >= 40, "真实流逝被记账: {err}");

    // 全不限：永不触顶
    let mut g = BudgetGuard::new(BudgetLimits::default());
    for _ in 0..100 {
        g.consume(BudgetUsage {
            steps: 10,
            tokens: 1000,
            calls: 5,
            wall_ms: 0,
        })
        .unwrap();
    }
    assert!(!g.is_exhausted());
    assert_eq!(g.remaining().steps, None, "None = 不限");

    // 多维度同时申报：按固定顺序 steps 先触顶
    let mut g = BudgetGuard::new(BudgetLimits {
        max_steps: Some(1),
        max_tokens: Some(1),
        ..BudgetLimits::default()
    });
    let err = g
        .consume(BudgetUsage {
            steps: 5,
            tokens: 5,
            ..BudgetUsage::default()
        })
        .unwrap_err();
    assert_eq!(err.dimension, BudgetDimension::Steps);
    assert_eq!(g.usage().tokens, 0, "全有或全无：其余维度也不得记账");
}

#[test]
fn budget_exceeded_produces_error_trace_data() {
    let mut g = BudgetGuard::new(BudgetLimits {
        max_steps: Some(1),
        ..BudgetLimits::default()
    });
    let err = g
        .consume(BudgetUsage {
            steps: 2,
            ..BudgetUsage::default()
        })
        .unwrap_err();
    let data = BudgetGuard::exceeded_error_data(&err);
    assert_eq!(data.class, "budget.exceeded");
    assert!(data.message.contains("steps"), "{data:?}");
}

// ---------- K1 中止原语 ----------

#[test]
fn abort_handle_first_reason_wins_and_check_propagates() {
    let h = AbortHandle::new();
    assert!(!h.is_aborted());
    assert!(h.check().is_ok());
    h.abort("人类热键 Ctrl+Alt+Esc");
    h.abort("第二次中止不覆盖");
    assert!(h.is_aborted());
    assert_eq!(h.reason().unwrap(), "人类热键 Ctrl+Alt+Esc");
    let err = h.check().unwrap_err();
    assert!(err.to_string().contains("Ctrl+Alt+Esc"));

    // 跨线程可见（协作式中止的基本前提）
    let clone = h.clone();
    let joined = std::thread::spawn(move || clone.is_aborted())
        .join()
        .unwrap();
    assert!(joined);
}

#[test]
fn aborted_cycle_intercepts_before_probe_and_leaves_trace() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("f.txt");
    std::fs::write(&file_path, "x").unwrap();

    let abort = AbortHandle::new();
    let mut cycle = FactCycle::open_with_guards(
        dir.path(),
        ProbeRunner::new(vec!["true".into()]),
        abort.clone(),
        BudgetGuard::new(BudgetLimits::default()),
    )
    .unwrap();
    cycle
        .propose(&proposed_fact(
            "k1.file",
            "k1:f.txt",
            "file_exists",
            serde_json::json!(true),
            probe("file_exists", &file_path.to_string_lossy(), None),
        ))
        .unwrap();

    abort.abort("测试中止");
    let err = cycle.run_probe("k1.file").unwrap_err();
    assert!(err.to_string().contains("K1"), "{err}");

    // 探针未执行：无 fact.probed；拦截写 error(class=aborted)
    let store = TraceStore::open(cycle.trace_path()).unwrap();
    let mut probed = 0;
    let mut aborted_errors = 0;
    for ev in store.all() {
        match ev.kind.tag() {
            "fact.probed" => probed += 1,
            "error" => {
                let json = serde_json::to_value(ev).unwrap();
                if json["class"] == "aborted" {
                    aborted_errors += 1;
                }
            }
            _ => {}
        }
    }
    assert_eq!(probed, 0, "拦截后不得执行探针");
    assert_eq!(aborted_errors, 1, "拦截必须留 error(class=aborted)");
    assert_eq!(
        cycle.facts().current("k1.file").unwrap().status,
        FactStatus::Proposed,
        "状态不得迁移"
    );
}

#[test]
fn abort_kills_running_subprocess_promptly() {
    let abort = AbortHandle::new();
    let killer = abort.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(150));
        killer.abort("测试：执行中中止");
    });

    let runner = ProbeRunner::new(vec!["sleep".into()]);
    let p = dendro_proto::Probe {
        kind: "cmd_exit_zero".into(),
        spec: "sleep 30".into(),
        timeout_ms: Some(60_000), // 超时远大于中止时限，证明是 K1 而非超时生效
        parse: None,
    };
    let outcome = runner.run_with_abort(&p, &abort);
    assert!(
        outcome.duration_ms < 5_000,
        "中止须立即终止子进程，实际 {} ms",
        outcome.duration_ms
    );
    match &outcome.verdict {
        ProbeVerdict::Error { message } => {
            assert!(message.contains("中止"), "{message}");
            assert!(message.contains("测试：执行中中止"), "{message}");
        }
        other => panic!("应为显式 Error，实际 {other:?}"),
    }

    // 已中止句柄上的后续探针直接拒绝执行（不再 spawn）
    let after = runner.run_with_abort(&p, &abort);
    assert!(matches!(after.verdict, ProbeVerdict::Error { .. }));
    assert!(
        after.detail().unwrap().contains("探针未执行"),
        "{:?}",
        after.verdict
    );
}

#[test]
fn probe_error_is_indeterminate_and_does_not_stale_verified_fact() {
    // 真实语义边界：Error（超时/中止/白名单拒绝）≠ Mismatch，不得触发 stale 传播
    let dir = tempdir().unwrap();

    // 先人工把一条 cmd 事实 verify（探针 spec 用 sleep，稍后由白名单拒绝制造 Error）
    {
        let mut facts = dendro_store::FactStore::open(dir.path().join("facts")).unwrap();
        facts
            .put(&proposed_fact(
                "k1.cmd",
                "host:sleep",
                "exit_zero",
                serde_json::json!(true),
                probe("cmd_exit_zero", "sleep 30", None),
            ))
            .unwrap();
        facts.verify("k1.cmd", chrono::Utc::now(), "human").unwrap();
    }

    // cycle 以不含 sleep 的白名单打开同一 root → 探针 Error
    let mut cycle = FactCycle::open_with_guards(
        dir.path(),
        ProbeRunner::new(vec!["true".into()]),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits::default()),
    )
    .unwrap();
    let report = cycle.run_probe("k1.cmd").unwrap();
    assert!(matches!(report.outcome.verdict, ProbeVerdict::Error { .. }));
    let note = report.note.clone().unwrap_or_default();
    assert!(note.contains("不确定"), "{note}");
    assert_eq!(report.before, FactStatus::Verified);
    assert_eq!(
        report.after,
        FactStatus::Verified,
        "Error 不得把 verified 打成 stale"
    );
    assert!(report.suspects.is_empty());
    let store = TraceStore::open(cycle.trace_path()).unwrap();
    assert!(
        !store.all().iter().any(|e| e.kind.tag() == "fact.stale"),
        "Error 不得触发 fact.stale"
    );
}

// ---------- K3 与 FactCycle 的联动 ----------

#[test]
fn budget_blocks_second_probe_and_records_error_event() {
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("f.txt");
    std::fs::write(&file_path, "x").unwrap();

    let mut cycle = FactCycle::open_with_guards(
        dir.path(),
        ProbeRunner::new(vec!["true".into()]),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits {
            max_steps: Some(1),
            ..BudgetLimits::default()
        }),
    )
    .unwrap();
    for id in ["k3.a", "k3.b"] {
        cycle
            .propose(&proposed_fact(
                id,
                "k3:f.txt",
                "file_exists",
                serde_json::json!(true),
                probe("file_exists", &file_path.to_string_lossy(), None),
            ))
            .unwrap();
    }

    let first = cycle.run_probe("k3.a").unwrap();
    assert_eq!(first.after, FactStatus::Verified);
    assert_eq!(first.budget.usage.steps, 1);
    assert_eq!(first.budget.remaining.steps, Some(0));

    let err = cycle.run_probe("k3.b").unwrap_err();
    assert!(
        err.to_string().contains("K3") || err.to_string().contains("预算"),
        "{err}"
    );
    assert_eq!(
        cycle.facts().current("k3.b").unwrap().status,
        FactStatus::Proposed,
        "被拦截的探针不迁移状态"
    );
    let store = TraceStore::open(cycle.trace_path()).unwrap();
    let budget_errors = store
        .all()
        .iter()
        .filter(|e| {
            e.kind.tag() == "error"
                && serde_json::to_value(e).unwrap()["class"] == "budget.exceeded"
        })
        .count();
    // 2 条 budget.exceeded：第 1 次探针后的「耗尽预警」+ 第 2 次探针前的「拦截」
    assert_eq!(budget_errors, 2);
}

// ---------- tools-import ----------

fn prefctl_style_entry(name: &str) -> serde_json::Value {
    serde_json::json!({
        "id": format!("cli:{name}"),
        "provider": "cli",
        "name": name,
        "path": format!("/usr/bin/{name}"),
        "version": "1.0.0",
        "installed_via": format!("apt:{name}"),
        "installed_at": "2026-12-21 14:57:07",
        "purpose": format!("{name} 的用途说明"),
        "status": "active",
        "evidence_cmd": format!("command -v {name}"),
        "last_seen": "2026-12-21 22:35"
    })
}

#[test]
fn tools_import_adapts_prefctl_shape() {
    let entry = adapt_entry(&prefctl_style_entry("sqlite3")).unwrap();
    assert_eq!(entry.id, "cli.sqlite3", "冒号 → 点分（docs/03 I.3）");
    assert_eq!(entry.provider, "cli");
    assert_eq!(entry.path, "/usr/bin/sqlite3");
    assert_eq!(
        entry.installed_at,
        chrono::NaiveDate::from_ymd_opt(2026, 12, 21)
    );
    assert_eq!(
        entry.last_seen.unwrap().to_rfc3339(),
        "2026-12-21T22:35:00+00:00",
        "本地时间无时区按 UTC 收录（仅排序用途）"
    );
    assert!(entry.validate().is_empty(), "{:?}", entry.validate());

    // 非法样本
    assert!(adapt_entry(&serde_json::json!({"provider": "cli"})).is_err()); // 缺 id
    assert!(adapt_entry(&serde_json::json!({"id": "cli:x"})).is_err()); // 缺 provider/path
    let mut bad_time = prefctl_style_entry("x");
    bad_time["installed_at"] = serde_json::json!("昨天");
    assert!(adapt_entry(&bad_time).is_err());
}

#[test]
fn tools_import_stats_capacity_and_idempotence() {
    let dir = tempdir().unwrap();
    let mut registry = ToolRegistry::open(dir.path().join("tools.json")).unwrap();

    // 41 条有效 + 1 条重复（同 id 同内容）+ 1 条非法（id 带空格）
    let mut items: Vec<serde_json::Value> = (0..41)
        .map(|i| prefctl_style_entry(&format!("tool-{i:02}")))
        .collect();
    items.push(prefctl_style_entry("tool-00"));
    items.push(serde_json::json!({
        "id": "cli:bad tool",
        "provider": "cli",
        "path": "/usr/bin/bad tool"
    }));
    let raw = serde_json::to_vec(&items).unwrap();

    let stats = import_json(&mut registry, &raw).unwrap();
    assert_eq!(stats.added, 41);
    assert_eq!(stats.updated, 0);
    assert_eq!(stats.duplicate, 1);
    assert_eq!(stats.rejected.len(), 1);
    assert_eq!(stats.rejected[0].index, 42);
    assert!(
        stats.rejected[0].reason.contains("id"),
        "{:?}",
        stats.rejected[0]
    );
    assert_eq!(registry.len(), 41);

    // 重跑幂等：41 条在册 + 输入里那条重复项都幂等命中 → 42 duplicate
    let again = import_json(&mut registry, &raw).unwrap();
    assert_eq!(again.added, 0);
    assert_eq!(again.updated, 0);
    assert_eq!(again.duplicate, 42);
    assert_eq!(again.rejected.len(), 1);

    // 内容变更 → updated
    let mut bumped = prefctl_style_entry("tool-00");
    bumped["version"] = serde_json::json!("2.0.0");
    let stats = import_json(&mut registry, &serde_json::to_vec(&[bumped]).unwrap()).unwrap();
    assert_eq!(stats.updated, 1);

    // 静态登记不占进化容量：能力库 capacity_used 仍为 0，active 能力照常入库
    let caps = CapabilityStore::open(dir.path().join("caps")).unwrap();
    assert_eq!(caps.capacity_used().unwrap(), 0);

    // 顶层 {"tools": [...]} 也接受
    let wrapped = serde_json::json!({ "tools": [prefctl_style_entry("wrapped-one")] });
    let stats = import_json(&mut registry, &serde_json::to_vec(&wrapped).unwrap()).unwrap();
    assert_eq!(stats.added, 1);
    assert!(registry.get("cli.wrapped-one").is_some());
}
