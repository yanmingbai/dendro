//! `demo-loop`：临时目录下的一次完整闭环演示（也是集成测试的载体）。
//!
//! 流程：3 条真实本机事实（文件 / 命令 / 环境变量）+ 1 条依赖文件事实的 active 能力
//! → 首轮探针全部 verified → 删除目标文件 → 再探 → 事实 stale + 能力自动 suspect + trace 完整留痕。

use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::Utc;
use dendro_proto::{
    AssetClass, CapStats, Capability, CapabilityKind, CapabilityStatus, Confidence, Cost, Entry,
    EnvFingerprint, Fallback, Lineage, Param, Risk, RiskLevel, Step, Verification,
};
use dendro_store::Result;

use crate::cycle::{probe, proposed_fact, FactCycle};
use crate::probe::ProbeRunner;

pub const DEMO_ENV_VAR: &str = "DENDRO_DEMO_ENV";

#[derive(Debug)]
pub struct DemoSummary {
    pub round1: Vec<crate::cycle::CycleReport>,
    pub round2: Vec<crate::cycle::CycleReport>,
    pub trace_events: usize,
    pub trace_tags: Vec<(String, usize)>,
    pub trace_path: PathBuf,
    pub stale_event_json: Option<String>,
}

/// 演示 / 测试用的合法 active 能力构造器（22 个契约字段填齐）。
pub fn demo_capability(id: &str, intent: &str, depends_on_facts: Vec<String>) -> Capability {
    Capability {
        id: id.to_string(),
        version: "v1".into(),
        kind: CapabilityKind::Playbook,
        asset_class: Some(AssetClass::DeclarativePlaybook),
        name: format!("演示能力 {id}"),
        description: "演示闭环用的一行说明".into(),
        intent: vec![intent.to_string()],
        triggers: vec![],
        params: vec![Param {
            name: "target".into(),
            param_type: "string".into(),
            default: None,
            required: false,
            constraints: None,
        }],
        preconditions: vec!["file.exists(demo)".into()],
        steps: vec![Step {
            action: "read".into(),
            target: Some("demo/hello.txt".into()),
            channel: Some("cli".into()),
            timeout_ms: Some(1000),
            retry: Some(0),
            verify: Some("file.read_ok == true".into()),
            model_in_loop: false,
        }],
        effects: vec![format!("demo.{id}.done == true")],
        postconditions: vec![format!("demo.{id}.done == true")],
        verification: Verification {
            method: "assert_file".into(),
            evidence: Some("state_hash".into()),
            confidence: Confidence::High,
        },
        fallback: Fallback {
            on: "step_failed".into(),
            action: "human_guide".into(),
            message: Some("请人工确认".into()),
        },
        cost: Cost::default(),
        risk: Risk {
            level: RiskLevel::R1,
            note: "只读演示".into(),
        },
        status: CapabilityStatus::Active,
        stats: CapStats::default(),
        lineage: Lineage::default(),
        env_fingerprint: EnvFingerprint::default(),
        entries: vec![Entry {
            id: "note-1".into(),
            kind: dendro_proto::EntryKind::Note,
            text: "演示条目".into(),
            source: None,
            last_verified: Some(Utc::now().date_naive()),
            weight: 1.0,
            pinned: false,
        }],
        depends_on_facts,
    }
}

pub fn run_demo(root: &Path, log: &mut dyn Write) -> Result<DemoSummary> {
    let demo_dir = root.join("demo");
    std::fs::create_dir_all(&demo_dir)?;
    let hello = demo_dir.join("hello.txt");
    std::fs::write(&hello, "dendro demo\n")?;
    std::env::set_var(DEMO_ENV_VAR, "1");
    writeln!(
        log,
        "[demo] 准备环境: {} + {DEMO_ENV_VAR}=1",
        hello.display()
    )?;

    let runner = ProbeRunner::new(vec!["uname".into(), "true".into()]);
    let mut cycle = FactCycle::open(root, runner)?;

    // 1) 三条真实本机事实（proposed 入库）
    let file_fact = proposed_fact(
        "demo.file.hello",
        "demo:hello.txt",
        "file_exists",
        serde_json::json!(true),
        probe("file_exists", &hello.to_string_lossy(), None),
    );
    let cmd_fact = proposed_fact(
        "demo.cmd.uname",
        "host:os",
        "uname_is_linux",
        serde_json::json!("Linux"),
        probe("cmd_stdout_contains", "uname -s", Some("Linux")),
    );
    let env_fact = proposed_fact(
        "demo.env.flag",
        "env:DENDRO_DEMO_ENV",
        "equals",
        serde_json::json!("1"),
        probe("env_equals", DEMO_ENV_VAR, Some("1")),
    );
    for fact in [&file_fact, &cmd_fact, &env_fact] {
        cycle.propose(fact)?;
        writeln!(log, "[demo] 事实入库(proposed): {}", fact.id)?;
    }

    // 2) 两条 active 能力：一条依赖文件事实，一条无依赖
    let dependent = demo_capability(
        "demo-read-hello",
        "读取演示文件",
        vec!["demo.file.hello".into()],
    );
    let independent = demo_capability("demo-standalone", "不依赖任何事实", vec![]);
    cycle.register_capability(&dependent)?;
    cycle.register_capability(&independent)?;
    writeln!(
        log,
        "[demo] 能力入库(active): {} (depends_on_facts=[demo.file.hello]) / {}",
        dependent.id, independent.id
    )?;

    // 3) 首轮探针：全部 proposed → verified
    writeln!(log, "[demo] —— 第 1 轮探针 ——")?;
    let mut round1 = Vec::new();
    for id in ["demo.file.hello", "demo.cmd.uname", "demo.env.flag"] {
        let report = cycle.run_probe(id)?;
        writeln!(
            log,
            "[demo] {}: {:?} -> {:?}（{} ms，观测: {}）",
            report.fact_id,
            report.before,
            report.after,
            report.outcome.duration_ms,
            report.outcome.observed_summary
        )?;
        round1.push(report);
    }

    // 4) 人为破坏前置条件：删除目标文件
    std::fs::remove_file(&hello)?;
    writeln!(log, "[demo] 人为破坏前置条件: 删除 {}", hello.display())?;

    // 5) 第二轮探针：文件事实 verified → stale，依赖能力自动 suspect
    writeln!(log, "[demo] —— 第 2 轮探针 ——")?;
    let mut round2 = Vec::new();
    for id in ["demo.file.hello", "demo.cmd.uname", "demo.env.flag"] {
        let report = cycle.run_probe(id)?;
        writeln!(
            log,
            "[demo] {}: {:?} -> {:?}（{} ms）",
            report.fact_id, report.before, report.after, report.outcome.duration_ms
        )?;
        if !report.suspects.is_empty() {
            writeln!(
                log,
                "[demo]   联动 suspect: {:?}（原因: {}）",
                report.suspects,
                report.outcome.detail().unwrap_or("")
            )?;
        }
        if let Some(note) = &report.note {
            writeln!(log, "[demo]   note: {note}")?;
        }
        round2.push(report);
    }

    let dep_status = cycle.caps().current("demo-read-hello")?.status;
    let indep_status = cycle.caps().current("demo-standalone")?.status;
    writeln!(
        log,
        "[demo] 能力终态: demo-read-hello={dep_status:?}, demo-standalone={indep_status:?}"
    )?;

    // 6) trace 汇总
    let trace_path = cycle.trace_path().to_path_buf();
    let mut tags: Vec<(String, usize)> = Vec::new();
    let mut stale_json = None;
    for ev in cycle.trace().all() {
        let tag = ev.kind.tag().to_string();
        if let Some((_, n)) = tags.iter_mut().find(|(t, _)| *t == tag) {
            *n += 1;
        } else {
            tags.push((tag, 1));
        }
        if ev.kind.tag() == "fact.stale" {
            stale_json = serde_json::to_string(ev).ok();
        }
    }
    let trace_events = cycle.trace().len();
    writeln!(log, "[demo] trace 共 {trace_events} 条: {tags:?}")?;
    if let Some(json) = &stale_json {
        let shown = if json.len() > 400 {
            format!("{}…", &json[..400])
        } else {
            json.clone()
        };
        writeln!(log, "[demo] fact.stale 事件: {shown}")?;
    }

    tags.sort();
    Ok(DemoSummary {
        round1,
        round2,
        trace_events,
        trace_tags: tags,
        trace_path,
        stale_event_json: stale_json,
    })
}
