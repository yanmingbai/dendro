//! 端到端集成测试：真实本机探针的 propose–probe–commit 闭环、
//! stale → suspect 联动、trace / audit 留痕、untrusted 安全边界。

use std::path::Path;

use dendro_proto::{FactSource, FactStatus, Trust};
use dendro_runtime::cycle::{probe, proposed_fact, FactCycle};
use dendro_runtime::probe::ProbeRunner;
use dendro_store::TraceStore;
use tempfile::tempdir;

fn runner() -> ProbeRunner {
    ProbeRunner::new(vec!["true".into(), "uname".into()])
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

fn active_cap(id: &str, intent: &str, depends: Vec<String>) -> dendro_proto::Capability {
    dendro_runtime::demo::demo_capability(id, intent, depends)
}

#[test]
fn three_real_probes_close_the_loop_proposed_to_verified() {
    let dir = tempdir().unwrap();
    let root = dir.path();

    // 真实文件 / 命令 / 环境变量三条确定性探针
    let file_path = root.join("target.txt");
    std::fs::write(&file_path, "dendro\n").unwrap();
    std::env::set_var("DENDRO_E2E_ENV_A", "42");

    let mut cycle = FactCycle::open(root, runner()).unwrap();
    cycle
        .propose(&proposed_fact(
            "e2e.file",
            "e2e:target.txt",
            "file_exists",
            serde_json::json!(true),
            probe("file_exists", &file_path.to_string_lossy(), None),
        ))
        .unwrap();
    cycle
        .propose(&proposed_fact(
            "e2e.cmd",
            "host:os",
            "uname_is_linux",
            serde_json::json!("Linux"),
            probe("cmd_stdout_contains", "uname -s", Some("Linux")),
        ))
        .unwrap();
    cycle
        .propose(&proposed_fact(
            "e2e.env",
            "env:DENDRO_E2E_ENV_A",
            "equals",
            serde_json::json!("42"),
            probe("env_equals", "DENDRO_E2E_ENV_A", Some("42")),
        ))
        .unwrap();

    for id in ["e2e.file", "e2e.cmd", "e2e.env"] {
        let report = cycle.run_probe(id).unwrap();
        assert_eq!(report.before, FactStatus::Proposed);
        assert!(
            report.outcome.passed(),
            "{id} 探针应通过: {:?}",
            report.outcome.verdict
        );
        assert_eq!(report.after, FactStatus::Verified, "{id} 应转 verified");
        assert!(report.suspects.is_empty());
        assert_eq!(report.trace_event_ids.len(), 2, "probed + committed");
    }

    // verified 后再探：NOOP 保鲜，只刷 last_verified，不产生新版本
    let before_history = cycle.facts().history("e2e.file").unwrap().len();
    let again = cycle.run_probe("e2e.file").unwrap();
    assert_eq!(again.before, FactStatus::Verified);
    assert_eq!(again.after, FactStatus::Verified);
    assert_eq!(
        cycle.facts().history("e2e.file").unwrap().len(),
        before_history,
        "NOOP 不产生新版本（docs/03 E.1）"
    );
    assert!(cycle
        .facts()
        .current("e2e.file")
        .unwrap()
        .last_verified
        .is_some());

    // trace 落盘：3 proposed + 4 probed + 4 committed
    let t = tags(cycle.trace_path());
    assert!(t.contains(&("fact.committed".to_string(), 4)), "{t:?}");
    assert!(t.contains(&("fact.probed".to_string(), 4)), "{t:?}");
    assert!(t.contains(&("fact.proposed".to_string(), 3)), "{t:?}");

    // 事实 audit.jsonl 可溯源
    let audit = std::fs::read_to_string(cycle.facts().audit_path("e2e.file")).unwrap();
    assert!(audit.contains("\"op\":\"put\""), "{audit}");
    assert!(audit.contains("\"op\":\"verify\""), "{audit}");
    assert!(audit.contains("\"op\":\"noop\""), "{audit}");
}

#[test]
fn broken_precondition_stales_fact_and_suspects_dependent_capability() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let file_path = root.join("precondition.txt");
    std::fs::write(&file_path, "ok\n").unwrap();

    let mut cycle = FactCycle::open(root, runner()).unwrap();
    cycle
        .propose(&proposed_fact(
            "e2e.precondition",
            "e2e:precondition.txt",
            "file_exists",
            serde_json::json!(true),
            probe("file_exists", &file_path.to_string_lossy(), None),
        ))
        .unwrap();
    cycle
        .register_capability(&active_cap(
            "e2e-dependent",
            "依赖前置文件",
            vec!["e2e.precondition".into()],
        ))
        .unwrap();
    cycle
        .register_capability(&active_cap("e2e-independent", "无依赖能力", vec![]))
        .unwrap();

    assert_eq!(
        cycle.run_probe("e2e.precondition").unwrap().after,
        FactStatus::Verified
    );

    // 人为破坏前置条件
    std::fs::remove_file(&file_path).unwrap();

    let report = cycle.run_probe("e2e.precondition").unwrap();
    assert!(!report.outcome.passed());
    assert_eq!(report.before, FactStatus::Verified);
    assert_eq!(report.after, FactStatus::Stale);
    assert_eq!(report.suspects, vec!["e2e-dependent".to_string()]);

    // 能力状态联动：依赖者 suspect，无依赖者不受影响
    assert_eq!(
        cycle.caps().current("e2e-dependent").unwrap().status,
        dendro_proto::CapabilityStatus::Suspect
    );
    assert_eq!(
        cycle.caps().current("e2e-independent").unwrap().status,
        dendro_proto::CapabilityStatus::Active
    );

    // 能力 audit.jsonl 留痕：op=suspect + 原因 + fact 来源
    let cap_audit = std::fs::read_to_string(cycle.caps().audit_path("e2e-dependent")).unwrap();
    assert!(cap_audit.contains("\"op\":\"suspect\""), "{cap_audit}");
    assert!(cap_audit.contains("fact:e2e.precondition"), "{cap_audit}");

    // trace: fact.stale 带 dependent[]
    let store = TraceStore::open(cycle.trace_path()).unwrap();
    let stale = store
        .all()
        .iter()
        .find(|e| e.kind.tag() == "fact.stale")
        .expect("应有 fact.stale 事件");
    let json = serde_json::to_value(stale).unwrap();
    assert_eq!(
        json["dependent"].as_array().unwrap(),
        &vec![serde_json::json!("e2e-dependent")]
    );
    let t = tags(cycle.trace_path());
    assert!(t.contains(&("fact.probed".to_string(), 2)), "{t:?}");
    assert!(t.contains(&("fact.stale".to_string(), 1)), "{t:?}");
}

#[test]
fn untrusted_fact_probe_pass_does_not_auto_verify() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let file_path = root.join("external.txt");
    std::fs::write(&file_path, "x\n").unwrap();

    let mut cycle = FactCycle::open(root, runner()).unwrap();
    let mut fact = proposed_fact(
        "e2e.untrusted",
        "external:feed",
        "file_exists",
        serde_json::json!(true),
        probe("file_exists", &file_path.to_string_lossy(), None),
    );
    fact.source = FactSource::External;
    fact.trust = Trust::Untrusted;
    cycle.propose(&fact).unwrap();

    let report = cycle.run_probe("e2e.untrusted").unwrap();
    assert!(report.outcome.passed(), "探针本身通过");
    assert_eq!(
        report.after,
        FactStatus::Proposed,
        "untrusted 探针通过也不得自动 verify（宪法 A11）"
    );
    assert!(
        report
            .note
            .as_deref()
            .unwrap_or_default()
            .contains("confirm_by_human"),
        "{:?}",
        report.note
    );
    // 只留 fact.probed，不写 committed
    let t = tags(cycle.trace_path());
    assert!(t.contains(&("fact.probed".to_string(), 1)), "{t:?}");
    assert!(!t.iter().any(|(tag, _)| tag == "fact.committed"), "{t:?}");
}

#[test]
fn probe_runner_is_deterministic_and_never_panics() {
    let r = runner();

    // 未知 kind / 空白名单 / 缺 parse：显式 Error，不 panic
    let unknown = r.run(&probe("no_such_kind", "x", None));
    assert!(matches!(
        unknown.verdict,
        dendro_runtime::ProbeVerdict::Error { .. }
    ));
    let not_allowed = r.run(&probe("cmd_exit_zero", "rm -rf /tmp/whatever", None));
    assert!(matches!(
        not_allowed.verdict,
        dendro_runtime::ProbeVerdict::Error { .. }
    ));
    assert!(
        not_allowed.detail().unwrap().contains("白名单"),
        "{not_allowed:?}"
    );
    let no_parse = r.run(&probe("env_equals", "PATH", None));
    assert!(matches!(
        no_parse.verdict,
        dendro_runtime::ProbeVerdict::Error { .. }
    ));

    // 白名单命令：退出码非 0 → Failed；true → Passed
    let ok = r.run(&probe("cmd_exit_zero", "true", None));
    assert!(ok.passed(), "{ok:?}");
    let whitelist_false = ProbeRunner::new(vec!["false".into()]);
    let failed = whitelist_false.run(&probe("cmd_exit_zero", "false", None));
    assert!(matches!(
        failed.verdict,
        dendro_runtime::ProbeVerdict::Failed { .. }
    ));
}

#[test]
fn demo_loop_runs_end_to_end() {
    let dir = tempdir().unwrap();
    let mut log: Vec<u8> = Vec::new();
    let summary = dendro_runtime::run_demo(dir.path(), &mut log).unwrap();
    let log_text = String::from_utf8(log).unwrap();

    // 首轮：3 条事实全部 verified
    assert_eq!(summary.round1.len(), 3);
    for r in &summary.round1 {
        assert_eq!(r.after, FactStatus::Verified, "{}", r.fact_id);
    }

    // 次轮：文件事实 stale + 依赖能力 suspect；其余 NOOP 保鲜
    let stale = &summary.round2[0];
    assert_eq!(stale.fact_id, "demo.file.hello");
    assert_eq!(stale.after, FactStatus::Stale);
    assert_eq!(stale.suspects, vec!["demo-read-hello".to_string()]);
    for r in &summary.round2[1..] {
        assert_eq!(
            r.after,
            FactStatus::Verified,
            "{} 应保持 verified",
            r.fact_id
        );
    }

    // trace 完整留痕
    assert!(summary.trace_events >= 15, "{}", summary.trace_events);
    assert!(
        summary.trace_tags.contains(&("fact.stale".to_string(), 1)),
        "{:?}",
        summary.trace_tags
    );
    let stale_json = summary.stale_event_json.expect("fact.stale 事件");
    assert!(stale_json.contains("demo-read-hello"), "{stale_json}");
    assert!(log_text.contains("联动 suspect"), "{log_text}");

    // trace 文件真实落盘且可重开
    let reopened = TraceStore::open(&summary.trace_path).unwrap();
    assert_eq!(reopened.len(), summary.trace_events);
}

#[test]
fn demo_capability_helper_is_valid_active_contract() {
    let cap = dendro_runtime::demo::demo_capability("x-demo", "演示", vec!["some.fact".into()]);
    assert!(cap.validate().is_empty(), "{:?}", cap.validate());
    assert_eq!(cap.status, dendro_proto::CapabilityStatus::Active);
}
