//! dendro-runtime CLI：
//!
//! ```text
//! dendro-runtime probe --root <dir> --fact <id> [--allow-cmd <prog>]...
//! dendro-runtime demo-loop [--root <dir>]
//! ```
//!
//! probe 的退出码：0 = Passed，1 = Failed，2 = Error / 存储错误。

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use dendro_runtime::cycle::FactCycle;
use dendro_runtime::probe::{ProbeRunner, ProbeVerdict};

const DEFAULT_WHITELIST: &[&str] = &["true", "false", "uname", "rustc", "cat", "ls"];

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("probe") => probe_cmd(&args[1..]),
        Some("demo-loop") => demo_cmd(&args[1..]),
        _ => {
            eprintln!(
                "用法:\n  dendro-runtime probe --root <dir> --fact <id> [--allow-cmd <prog>]...\n  dendro-runtime demo-loop [--root <dir>]"
            );
            ExitCode::from(2)
        }
    }
}

fn parse_flag(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn parse_multi(args: &[String], name: &str) -> Vec<String> {
    args.iter()
        .enumerate()
        .filter(|(_, a)| a.as_str() == name)
        .filter_map(|(i, _)| args.get(i + 1))
        .cloned()
        .collect()
}

fn probe_cmd(args: &[String]) -> ExitCode {
    let Some(root) = parse_flag(args, "--root") else {
        eprintln!("缺少 --root <dir>");
        return ExitCode::from(2);
    };
    let Some(fact_id) = parse_flag(args, "--fact") else {
        eprintln!("缺少 --fact <id>");
        return ExitCode::from(2);
    };
    let allowed = parse_multi(args, "--allow-cmd");
    let whitelist: Vec<String> = if allowed.is_empty() {
        DEFAULT_WHITELIST.iter().map(|s| s.to_string()).collect()
    } else {
        allowed
    };

    let runner = ProbeRunner::new(whitelist.clone());
    let mut cycle = match FactCycle::open(&root, runner) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("打开 store 失败: {e}");
            return ExitCode::from(2);
        }
    };
    println!("命令白名单: {whitelist:?}");
    let report = match cycle.run_probe(&fact_id) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("探针闭环失败: {e}");
            return ExitCode::from(2);
        }
    };
    println!("事实: {}", report.fact_id);
    println!("探针判定: {:?}", report.outcome.verdict);
    println!(
        "耗时: {} ms｜观测摘要: {}｜观测哈希: {}",
        report.outcome.duration_ms, report.outcome.observed_summary, report.outcome.observed_sha256
    );
    println!("状态迁移: {:?} -> {:?}", report.before, report.after);
    if !report.suspects.is_empty() {
        println!("联动 suspect 能力: {:?}", report.suspects);
    }
    if let Some(note) = &report.note {
        println!("note: {note}");
    }
    println!("trace 事件: {:?}", report.trace_event_ids);
    println!("trace 文件: {}", cycle.trace_path().display());

    match report.outcome.verdict {
        ProbeVerdict::Passed => ExitCode::SUCCESS,
        ProbeVerdict::Failed { .. } => ExitCode::from(1),
        ProbeVerdict::Error { .. } => ExitCode::from(2),
    }
}

fn demo_cmd(args: &[String]) -> ExitCode {
    let root: PathBuf = parse_flag(args, "--root")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::temp_dir().join(format!("dendro-demo-{}", std::process::id()))
        });
    if let Err(e) = std::fs::create_dir_all(&root) {
        eprintln!("创建 demo 根目录失败: {e}");
        return ExitCode::from(2);
    }
    let mut out = std::io::stdout();
    match dendro_runtime::run_demo(&root, &mut out) {
        Ok(summary) => {
            let _ = out.flush();
            println!(
                "\n[demo] 完成：trace {} 条，文件 {}",
                summary.trace_events,
                summary.trace_path.display()
            );
            println!("[demo] demo 根目录保留供检查: {}", root.display());
            let stale_ok = summary
                .round2
                .first()
                .map(|r| r.suspects == vec!["demo-read-hello".to_string()])
                .unwrap_or(false);
            if stale_ok {
                ExitCode::SUCCESS
            } else {
                eprintln!("[demo] 联动 suspect 未按预期发生");
                ExitCode::from(1)
            }
        }
        Err(e) => {
            eprintln!("demo 失败: {e}");
            ExitCode::from(2)
        }
    }
}
