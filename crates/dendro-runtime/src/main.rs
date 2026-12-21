//! dendro-runtime CLI：
//!
//! ```text
//! dendro-runtime probe --root <dir> --fact <id> [--allow-cmd <prog>]...
//!                       [--max-steps <n>] [--max-wall-ms <n>] [--max-tokens <n>] [--max-calls <n>]
//! dendro-runtime demo-loop [--root <dir>]
//! dendro-runtime tools-import --root <dir> --input <path|->
//! ```
//!
//! probe 的退出码：0 = Passed，1 = Failed，2 = Error / 拦截 / 存储错误。

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use dendro_runtime::budget::{BudgetGuard, BudgetLimits};
use dendro_runtime::cycle::FactCycle;
use dendro_runtime::probe::{ProbeRunner, ProbeVerdict};

const DEFAULT_WHITELIST: &[&str] = &["true", "false", "uname", "rustc", "cat", "ls"];

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("probe") => probe_cmd(&args[1..]),
        Some("demo-loop") => demo_cmd(&args[1..]),
        Some("tools-import") => tools_import_cmd(&args[1..]),
        Some("self-model") => self_model_cmd(&args[1..]),
        _ => {
            eprintln!(
                "用法:\n  dendro-runtime probe --root <dir> --fact <id> [--allow-cmd <prog>]... [--max-steps <n>] [--max-wall-ms <n>] [--max-tokens <n>] [--max-calls <n>]\n  dendro-runtime demo-loop [--root <dir>]\n  dendro-runtime tools-import --root <dir> --input <path|->\n  dendro-runtime self-model --root <dir> --window <label>"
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
    let limits = BudgetLimits {
        max_steps: parse_flag(args, "--max-steps").and_then(|v| v.parse().ok()),
        max_wall_ms: parse_flag(args, "--max-wall-ms").and_then(|v| v.parse().ok()),
        max_tokens: parse_flag(args, "--max-tokens").and_then(|v| v.parse().ok()),
        max_calls: parse_flag(args, "--max-calls").and_then(|v| v.parse().ok()),
    };
    let mut cycle = match FactCycle::open_with_guards(
        &root,
        runner,
        dendro_runtime::AbortHandle::new(),
        BudgetGuard::new(limits),
    ) {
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
            eprintln!("探针闭环被拦截或失败: {e}");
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
    println!(
        "K3 预算: 已用 steps={} calls={} wall_ms={} tokens={}，余量 {:?}",
        report.budget.usage.steps,
        report.budget.usage.calls,
        report.budget.usage.wall_ms,
        report.budget.usage.tokens,
        report.budget.remaining
    );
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

fn tools_import_cmd(args: &[String]) -> ExitCode {
    let Some(root) = parse_flag(args, "--root") else {
        eprintln!("缺少 --root <dir>");
        return ExitCode::from(2);
    };
    let Some(input) = parse_flag(args, "--input") else {
        eprintln!("缺少 --input <path|->");
        return ExitCode::from(2);
    };
    let raw = if input == "-" {
        let mut buf = Vec::new();
        if let Err(e) = std::io::stdin().read_to_end(&mut buf) {
            eprintln!("读取 stdin 失败: {e}");
            return ExitCode::from(2);
        }
        buf
    } else {
        match std::fs::read(&input) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("读取 {input} 失败: {e}");
                return ExitCode::from(2);
            }
        }
    };

    let registry_path = PathBuf::from(&root).join("tools.json");
    let mut registry = match dendro_store::ToolRegistry::open(&registry_path) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("打开工具登记表失败: {e}");
            return ExitCode::from(2);
        }
    };
    match dendro_runtime::import_json(&mut registry, &raw) {
        Ok(stats) => {
            println!(
                "导入统计: added={} updated={} duplicate={} rejected={}",
                stats.added,
                stats.updated,
                stats.duplicate,
                stats.rejected.len()
            );
            for r in &stats.rejected {
                println!(
                    "  rejected[{}] {}: {}",
                    r.index,
                    r.id.as_deref().unwrap_or("<无 id>"),
                    r.reason
                );
            }
            println!(
                "登记表: {}（共 {} 条）",
                registry_path.display(),
                registry.len()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("导入失败: {e}");
            ExitCode::from(2)
        }
    }
}

fn self_model_cmd(args: &[String]) -> ExitCode {
    let Some(root) = parse_flag(args, "--root") else {
        eprintln!("缺少 --root <dir>");
        return ExitCode::from(2);
    };
    let Some(label) = parse_flag(args, "--window") else {
        eprintln!("缺少 --window <label>（小写字母 / 数字 / - . _）");
        return ExitCode::from(2);
    };
    let root = PathBuf::from(&root);

    let trace = match dendro_store::TraceStore::open(root.join("trace.jsonl")) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("打开 trace 失败: {e}");
            return ExitCode::from(2);
        }
    };
    let report = match dendro_runtime::SelfModelBuilder::new()
        .derive(&trace, &dendro_runtime::WindowSpec::full_range(&label))
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("派生失败: {e}");
            return ExitCode::from(2);
        }
    };

    let store_path = root.join("self_model").join("models.jsonl");
    let mut store = match dendro_store::SelfModelStore::open(&store_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("打开 SelfModelStore 失败: {e}");
            return ExitCode::from(2);
        }
    };
    match store.put(&report.model) {
        Ok(outcome) => println!("落盘: {store_path:?}（{outcome:?}）"),
        Err(e) => {
            eprintln!("SelfModel 写入被拒（可复算冲突或校验失败）: {e}");
            return ExitCode::from(2);
        }
    }

    let w = &report.model.source_window;
    println!(
        "窗口: {} [{} .. {}] 事件总数 {}（样本充足: {}，阈值 {}）",
        report.model.id,
        w.from_ts,
        w.to_ts,
        report.total_events,
        if report.sample_sufficient {
            "是"
        } else {
            "否"
        },
        dendro_runtime::MIN_SAMPLES
    );
    println!(
        "fact 闭环: proposed={} probed={} committed={}(noop={}) stale={} pass_ratio={:?}",
        report.fact_cycle.proposed,
        report.fact_cycle.probed,
        report.fact_cycle.committed,
        report.fact_cycle.committed_noop,
        report.fact_cycle.stale,
        report.fact_cycle.pass_ratio
    );
    if !report.error_classes.is_empty() {
        println!("错误分类: {:?}", report.error_classes);
    }
    if !report.l4_calls.is_empty() || report.l4_unparsed > 0 {
        println!(
            "L4 调用: {:?}（解析失败显式忽略 {} 条）",
            report.l4_calls, report.l4_unparsed
        );
    }
    println!("标签计数: {:?}", report.tag_counts);
    println!(
        "SelfModel: capabilities={} channels={} coverage_gaps={} corruptions={}",
        report.model.capabilities.len(),
        report.model.channels.len(),
        report.model.coverage_gaps.len(),
        report.model.corruptions.len()
    );
    ExitCode::SUCCESS
}
