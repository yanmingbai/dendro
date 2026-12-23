//! dendro-runtime CLI：
//!
//! ```text
//! dendro-runtime probe --root <dir> --fact <id> [--allow-cmd <prog>]...
//!                       [--max-steps <n>] [--max-wall-ms <n>] [--max-tokens <n>] [--max-calls <n>]
//! dendro-runtime run --input "<task>" [--root <dir>] [--max-input-tokens <n>] [--top-k <k>]
//!                    [--dry-run] [--live] [--max-tokens <n>] [--max-calls <n>] [--envelope] [--no-apply]
//! dendro-runtime ingest-qoder --root <dir> --input <path/to/session.jsonl> [--dry-run]
//! dendro-runtime report --root <dir> [--format json|md|html] [--output <path>]
//! dendro-runtime propose-from-friction --root <dir> [--min-count 5] [--top-n 5] [--dry-run]
//! dendro-runtime demo-loop [--root <dir>]
//! dendro-runtime tools-import --root <dir> --input <path|->
//! dendro-runtime tools-scan --root <dir> [--prefs <path>] [--projection <path>]
//! dendro-runtime tools-note --root <dir> --id <id> --purpose <text>
//! dendro-runtime tools-render --root <dir> --projection <path> [--prefs <path>]
//! dendro-runtime ingest-friction --root <dir> --input <path|-> ...
//! dendro-runtime review --root <dir> [--auto-decision approve|reject] [--reviewer <name>]
//! dendro-runtime policies --root <dir> [--format json|md] [--max-lines <n>] [--emit-cache <path>]
//! ```
//!
//! policies：`--format json` = 全量审计投影（含 status / not_eligible 原因）；
//! `--format md` = H.15 注入渲染（仅 active，行格式同 H.14 编译块，`--max-lines` 整条截断，默认 40）；
//! `--emit-cache <path>` 写出当次注入文本供外部执行体 `cat`（派生缓存，投影永不回读；默认零文件写入）。
//!
//! probe 的退出码：0 = Passed，1 = Failed，2 = Error / 拦截 / 存储错误。

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use dendro_runtime::budget::{BudgetGuard, BudgetLimits};
use dendro_runtime::cycle::FactCycle;
use dendro_runtime::probe::{ProbeRunner, ProbeVerdict};
use dendro_runtime::ReasoningStep;

const DEFAULT_WHITELIST: &[&str] = &["true", "false", "uname", "rustc", "cat", "ls"];

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("probe") => probe_cmd(&args[1..]),
        Some("run") => run_cmd(&args[1..]),
        Some("ingest-qoder") => ingest_qoder_cmd(&args[1..]),
        Some("report") => report_cmd(&args[1..]),
        Some("propose-from-friction") => propose_from_friction_cmd(&args[1..]),
        Some("demo-loop") => demo_cmd(&args[1..]),
        Some("tools-import") => tools_import_cmd(&args[1..]),
        Some("tools-scan") => tools_scan_cmd(&args[1..]),
        Some("tools-note") => tools_note_cmd(&args[1..]),
        Some("tools-render") => tools_render_cmd(&args[1..]),
        Some("self-model") => self_model_cmd(&args[1..]),
        Some("ingest-friction") => ingest_friction_cmd(&args[1..]),
        Some("review") => review_cmd(&args[1..]),
        Some("policies") => policies_cmd(&args[1..]),
        _ => {
            eprintln!(
                "用法:\n  dendro-runtime probe --root <dir> --fact <id> [--allow-cmd <prog>]... [--max-steps <n>] [--max-wall-ms <n>] [--max-tokens <n>] [--max-calls <n>]\n  dendro-runtime run --input \"<task>\" [--root <dir>] [--max-input-tokens <n>] [--top-k <k>] [--dry-run] [--live] [--max-tokens <n>] [--max-calls <n>] [--envelope] [--no-apply]\n  dendro-runtime ingest-qoder --root <dir> --input <path/to/session.jsonl> [--dry-run]\n  dendro-runtime report --root <dir> [--format json|md|html] [--output <path>]\n  dendro-runtime propose-from-friction --root <dir> [--min-count 5] [--top-n 5] [--dry-run]\n  dendro-runtime demo-loop [--root <dir>]\n  dendro-runtime tools-import --root <dir> --input <path|->\n  dendro-runtime tools-scan --root <dir> [--prefs <path>] [--projection <path>]\n  dendro-runtime tools-note --root <dir> --id <id> --purpose <text>\n  dendro-runtime tools-render --root <dir> --projection <path> [--prefs <path>]\n  dendro-runtime self-model --root <dir> --window <label>\n  dendro-runtime ingest-friction --root <dir> --input <path|-> [--limit <n>] [--backend mock|dashscope] [--token-budget <n>] [--max-steps <n>] [--max-wall-ms <n>] [--max-tokens <n>] [--max-calls <n>]\n  dendro-runtime review --root <dir> [--auto-decision approve|reject] [--reviewer <name>]\n  dendro-runtime policies --root <dir> [--format json|md] [--max-lines <n>] [--emit-cache <path>]"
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

fn run_cmd(args: &[String]) -> ExitCode {
    let Some(input) = parse_flag(args, "--input") else {
        eprintln!("缺少 --input \"<task>\"");
        return ExitCode::from(2);
    };
    let root: PathBuf = parse_flag(args, "--root")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join(format!("dendro-run-{}", std::process::id())));
    let dry_run = args.iter().any(|a| a == "--dry-run");
    let live = args.iter().any(|a| a == "--live");

    let mut opts = dendro_runtime::RunOptions {
        max_input_tokens: parse_flag(args, "--max-input-tokens")
            .and_then(|v| v.parse().ok())
            .unwrap_or(4096),
        top_k: parse_flag(args, "--top-k")
            .and_then(|v| v.parse().ok())
            .unwrap_or(8),
        dry_run,
        apply_policies: !args.iter().any(|a| a == "--no-apply"),
        ..Default::default()
    };
    // --live 受预算硬上限保护：默认 1 次调用 / 4000 tokens（K3 熔断，不透支）
    if live {
        opts.budget.max_calls = parse_flag(args, "--max-calls")
            .and_then(|v| v.parse().ok())
            .or(Some(1));
        opts.budget.max_tokens = parse_flag(args, "--max-tokens")
            .and_then(|v| v.parse().ok())
            .or(Some(4000));
    }

    let mock = dendro_runtime::MockBackend::new("mock", conservative_mock_proposal());
    let subproc;
    let backend: &dyn dendro_runtime::ComputeBackend = if live && !dry_run {
        let script =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/dashscope_backend.py");
        subproc = dendro_runtime::SubprocessJsonBackend::new(
            "dashscope",
            "python3",
            vec![script.to_string_lossy().into_owned()],
        )
        .with_timeout(std::time::Duration::from_secs(90));
        &subproc
    } else {
        &mock
    };

    // --envelope：输出标准 JSON ResponseEnvelope（H.9 五态信封），不带则保持可读文本摘要
    if args.iter().any(|a| a == "--envelope") {
        return match dendro_runtime::run_once_envelope(&root, &input, &opts, backend) {
            Ok(env) => {
                let code = match env.status {
                    dendro_runtime::EnvelopeStatus::Ok
                    | dendro_runtime::EnvelopeStatus::Truncated => ExitCode::SUCCESS,
                    dendro_runtime::EnvelopeStatus::Blocked => ExitCode::from(1),
                    dendro_runtime::EnvelopeStatus::Error
                    | dendro_runtime::EnvelopeStatus::Mismatch => ExitCode::from(2),
                };
                println!("{}", serde_json::to_string_pretty(&env).unwrap_or_default());
                code
            }
            Err(e) => {
                eprintln!("运行失败: {e}");
                ExitCode::from(2)
            }
        };
    }

    match dendro_runtime::run_once_cli(&root, &input, &opts, backend) {
        Ok(outcome) => {
            println!("路径: {}", outcome.path_label());
            println!("api_calls: {}", outcome.api_calls());
            match &outcome {
                dendro_runtime::RunOutcome::Direct {
                    tool_id, result, ..
                } => {
                    println!("直通工具: {tool_id}（ok={}）", result.ok);
                    println!("输出: {}", result.output);
                }
                dendro_runtime::RunOutcome::Compiled { context, .. } => {
                    println!("estimated_tokens: {}", context.estimated_tokens);
                    println!("入选 facts: {:?}", context.included_fact_ids);
                    println!("入选 tools: {:?}", context.included_tool_ids);
                    println!("--- prompt_text ---");
                    println!("{}", context.prompt_text);
                    println!("--- dropped_report ---");
                    for e in &context.dropped_report.entries {
                        println!("  [{}] {} → {}", e.layer, e.id, e.reason.as_str());
                    }
                    println!(
                        "  counts_by_layer = {:?}",
                        context.dropped_report.counts_by_layer
                    );
                }
                dendro_runtime::RunOutcome::Executed {
                    tool_id,
                    result,
                    estimated_tokens,
                    ..
                } => {
                    println!("estimated_tokens: {estimated_tokens}");
                    println!("执行工具: {tool_id}（ok={}）", result.ok);
                    println!("输出: {}", result.output);
                }
                dendro_runtime::RunOutcome::Proposed {
                    proposal_id,
                    proposal_summary,
                    estimated_tokens,
                    ..
                } => {
                    println!("estimated_tokens: {estimated_tokens}");
                    println!(
                        "proposal_id: {proposal_id}（待审: dendro-runtime review --root {}）",
                        root.display()
                    );
                    println!("摘要: {proposal_summary}");
                }
                dendro_runtime::RunOutcome::Rejected {
                    tool_id, reason, ..
                } => {
                    println!("拒绝工具: {}", tool_id.as_deref().unwrap_or("<无>"));
                    println!("原因: {reason}");
                }
                dendro_runtime::RunOutcome::Blocked { verdict, .. } => {
                    println!("拦截: {verdict:?}");
                }
            }
            println!("trace 事件: {:?}", outcome.trace_event_ids());
            println!("trace: {}", root.join("trace.jsonl").display());
            match &outcome {
                dendro_runtime::RunOutcome::Direct { result, .. }
                | dendro_runtime::RunOutcome::Executed { result, .. }
                    if !result.ok =>
                {
                    ExitCode::from(1)
                }
                dendro_runtime::RunOutcome::Rejected { .. }
                | dendro_runtime::RunOutcome::Blocked { .. } => ExitCode::from(1),
                _ => ExitCode::SUCCESS,
            }
        }
        Err(dendro_runtime::RunError::P0ExceedsBudget { required, limit }) => {
            eprintln!("P0 编译预算不足: required={required} limit={limit}（未调用任何 API）");
            eprintln!("trace: {}", root.join("trace.jsonl").display());
            ExitCode::from(2)
        }
        Err(e) => {
            eprintln!("运行失败: {e}");
            ExitCode::from(2)
        }
    }
}

fn ingest_qoder_cmd(args: &[String]) -> ExitCode {
    let Some(root) = parse_flag(args, "--root") else {
        eprintln!("缺少 --root <dir>");
        return ExitCode::from(2);
    };
    let Some(input) = parse_flag(args, "--input") else {
        eprintln!("缺少 --input <path/to/session.jsonl>");
        return ExitCode::from(2);
    };
    let dry_run = args.iter().any(|a| a == "--dry-run");
    let root_path = PathBuf::from(&root);
    if let Err(e) = std::fs::create_dir_all(&root_path) {
        eprintln!("创建审计根目录失败: {e}");
        return ExitCode::from(2);
    }
    let mut ingestor = match dendro_runtime::QoderIngestor::open(&root_path) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("打开审计器失败: {e}");
            return ExitCode::from(2);
        }
    };
    let stats = match ingestor.ingest_file(std::path::Path::new(&input), dry_run) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("摄入失败: {e}");
            return ExitCode::from(2);
        }
    };

    println!(
        "== Qoder 会话审计简报{} ==",
        if dry_run {
            "（dry-run，零写入）"
        } else {
            ""
        }
    );
    println!("源文件: {input}（只读）");
    println!(
        "解析总行数: {}｜工具闭环 ok={} error={} blocked={}｜畸形={}｜无关行={}｜悬空 tool_use={}",
        stats.lines_total,
        stats.tool_ok,
        stats.tool_error,
        stats.tool_blocked,
        stats.malformed,
        stats.ignored,
        stats.pending_unmatched
    );
    if stats.rewound {
        println!(
            "幂等增量: 检测到源文件被截断/重写 → 已显式回退全量重扫（确定性 event_id 逐事件去重，不静默丢数据）"
        );
    }
    println!(
        "幂等增量: 跳过已入库 {} 行（游标+指纹去重，skipped_duplicates）",
        stats.skipped_duplicates
    );
    if stats.friction_by_type.is_empty() {
        println!("摩擦事件: 无");
    } else {
        println!("摩擦事件（friction.detected，按类型汇总）:");
        for (t, n) in &stats.friction_by_type {
            println!("  {t}: {n}");
        }
    }
    if stats.benign_nonzero > 0 {
        println!(
            "假摩擦排除: {} 条 Bash 单段探测命令正常 exit 1（benign_nonzero；闭环与 error 照记，不产 friction）",
            stats.benign_nonzero
        );
    }
    match stats.token_unknown_ratio() {
        Some(r) => println!(
            "usage 盲区: token_source=unknown 占比 {:.1}%（{} / {} 条 usage；credits 累计 {:.2} 仅审计参考）",
            r * 100.0,
            stats.usage.token_source_unknown,
            stats.usage.records,
            stats.usage.credits_total
        ),
        None => println!("usage 盲区: 源文件无 usage 记录（token_source 全部按 unknown 处理）"),
    }
    println!(
        "护栏落盘产物: {} 个（<root>/artifacts）",
        stats.artifacts_spilled
    );
    if !dry_run {
        println!("trace: {}", ingestor.trace_path().display());
    }
    ExitCode::SUCCESS
}

/// H.14 生效规程投影（只读，不写 <root> 内任何账本）。
fn policies_cmd(args: &[String]) -> ExitCode {
    let Some(root) = parse_flag(args, "--root") else {
        eprintln!("缺少 --root <dir>");
        return ExitCode::from(2);
    };
    let format = parse_flag(args, "--format").unwrap_or_else(|| "md".into());
    let max_lines = match parse_flag(args, "--max-lines") {
        Some(v) => match v.parse::<usize>() {
            Ok(n) if n > 0 => n,
            _ => {
                eprintln!("--max-lines 需为正整数，收到: {v}");
                return ExitCode::from(2);
            }
        },
        None => dendro_runtime::apply::DEFAULT_MAX_LINES,
    };
    let proj = match dendro_runtime::apply::active_policy_rules(std::path::Path::new(&root)) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("投影失败: {e}");
            return ExitCode::from(2);
        }
    };
    // H.15 派生缓存：只在显式 --emit-cache 时写该文件，内容为当次注入渲染；
    // 投影永不回读缓存（防自摄入），失败路径不写（绝不伪造规程）。
    if let Some(cache) = parse_flag(args, "--emit-cache") {
        let text = dendro_runtime::apply::injection_text(&proj, max_lines);
        if let Err(e) = std::fs::write(&cache, &text) {
            eprintln!("缓存写出失败: {e}");
            return ExitCode::from(2);
        }
        let n = proj.rules.iter().filter(|r| r.status == "active").count();
        println!(
            "缓存已写出: {cache}（active {n} 条，注入文本 {} 字节，上限 {max_lines} 行）",
            text.len()
        );
        return ExitCode::SUCCESS;
    }
    match format.as_str() {
        "json" => println!(
            "{}",
            serde_json::to_string_pretty(&proj)
                .unwrap_or_else(|e| format!("{{\"render_error\": \"{e}\"}}"))
        ),
        "md" => {
            // H.15 约定：`--format md` = 注入渲染（仅 active、行格式同 H.14 编译块、
            // 受 --max-lines 整条截断）；全量审计（含 status / not_eligible）走 `--format json`。
            let text = dendro_runtime::apply::injection_text(&proj, max_lines);
            if text.is_empty() {
                println!("（无生效规程：active 为空——注入文本为空，绝不伪造规程）");
            } else {
                print!("{text}");
            }
            println!(
                "\n口径：H.15 注入渲染（root={root}，仅 active，上限 {max_lines} 行）；全量审计用 `--format json`；挂起判据 after_calls≥{}；本命令只读，默认零文件写入。",
                dendro_runtime::apply::REGRESSION_MIN_CALLS
            );
        }
        other => {
            eprintln!("未知 --format {other}（可选 json / md）");
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}

fn report_cmd(args: &[String]) -> ExitCode {
    let Some(root) = parse_flag(args, "--root") else {
        eprintln!("缺少 --root <dir>");
        return ExitCode::from(2);
    };
    let format = parse_flag(args, "--format").unwrap_or_else(|| "md".into());
    let root_path = PathBuf::from(&root);
    let report = match dendro_runtime::build_report(&root_path, 10) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("构建报表失败: {e}");
            return ExitCode::from(2);
        }
    };
    let content = match format.as_str() {
        "json" => dendro_runtime::render_json(&report),
        "md" => dendro_runtime::render_md(&report),
        "html" => dendro_runtime::render_html(&report),
        other => {
            eprintln!("未知 --format {other}（可选 json / md / html）");
            return ExitCode::from(2);
        }
    };
    match parse_flag(args, "--output") {
        Some(out) => {
            // 只写报告文件，绝不触碰 <root> 内账本
            if let Err(e) = dendro_runtime::write_output(std::path::Path::new(&out), &content) {
                eprintln!("写入 {out} 失败: {e}");
                return ExitCode::from(2);
            }
            println!("报表已写入: {out}（format={format}，只读派生，未改动 {root} 内任何账本）");
        }
        None => println!("{content}"),
    }
    ExitCode::SUCCESS
}

fn propose_from_friction_cmd(args: &[String]) -> ExitCode {
    let Some(root) = parse_flag(args, "--root") else {
        eprintln!("缺少 --root <dir>");
        return ExitCode::from(2);
    };
    let parse_usize = |name: &str, default: usize| -> Option<usize> {
        match parse_flag(args, name) {
            Some(v) => v.parse::<usize>().ok(),
            None => Some(default),
        }
    };
    let Some(min_count) = parse_usize("--min-count", 5) else {
        eprintln!("--min-count 需为非负整数");
        return ExitCode::from(2);
    };
    let Some(top_n) = parse_usize("--top-n", 5) else {
        eprintln!("--top-n 需为正整数");
        return ExitCode::from(2);
    };
    let Some(top_n) = (top_n > 0).then_some(top_n) else {
        eprintln!("--top-n 需为正整数（>0）");
        return ExitCode::from(2);
    };
    let dry_run = args.iter().any(|a| a == "--dry-run");
    let outcome = match dendro_runtime::propose_from_friction(
        std::path::Path::new(&root),
        min_count,
        top_n,
        dry_run,
    ) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("派生失败: {e}");
            return ExitCode::from(2);
        }
    };

    println!(
        "== 摩擦→待审草稿{} ==",
        if dry_run {
            "（dry-run，零写入）"
        } else {
            ""
        }
    );
    println!(
        "摩擦总数: {}｜达阈值组（count ≥ {min_count}，取前 {top_n}）: {}",
        outcome.friction_total,
        outcome.drafts.len()
    );
    for d in &outcome.drafts {
        let mark = if d.already_exists {
            "已存在（跳过）"
        } else if dry_run {
            "拟新建"
        } else {
            "已建草稿"
        };
        println!("  [{mark}] {}", d.title);
        println!(
            "        id={}｜evidence={} 条真实事件｜审批=人工（pending_review，绝不自动生效）",
            d.proposal_id,
            d.evidence_ids.len()
        );
        println!("        建议: {}", d.action_detail);
    }
    if outcome.drafts.is_empty() {
        println!("  （无达阈值摩擦组，零草稿）");
    }
    if dry_run {
        println!(
            "拟新建 {} 条｜已存在 {} 条（正式跑将 skipped_existing）",
            outcome.drafts.len() - outcome.skipped_existing.len(),
            outcome.skipped_existing.len()
        );
    } else {
        println!(
            "新落库 {} 条｜skipped_existing {} 条｜容量拒绝 {} 条",
            outcome.created.len(),
            outcome.skipped_existing.len(),
            outcome.capacity_blocked.len()
        );
        for msg in &outcome.capacity_blocked {
            eprintln!("容量拒绝: {msg}");
        }
    }
    println!("复核入口: dendro-runtime review --root {root}（一提案一裁决，草稿不批不生效）");
    if !outcome.capacity_blocked.is_empty() {
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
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

fn tools_scan_cmd(args: &[String]) -> ExitCode {
    let Some(root) = parse_flag(args, "--root") else {
        eprintln!("缺少 --root <dir>");
        return ExitCode::from(2);
    };
    let root_path = PathBuf::from(&root);
    let prefs_path = match parse_flag(args, "--prefs") {
        Some(p) => Some(PathBuf::from(p)),
        None => std::env::var("HOME")
            .map(|h| PathBuf::from(h).join(".qoder-cn/prefs/prefs.toml"))
            .ok()
            .filter(|p| p.exists()),
    };
    let meta = match prefs_path {
        Some(path) => match dendro_runtime::load_prefs_meta(&path) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(2);
            }
        },
        None => dendro_runtime::PrefsMeta::default(),
    };
    let registry_path = root_path.join("tools.json");
    let mut registry = match dendro_store::ToolRegistry::open(&registry_path) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("打开工具登记表失败: {e}");
            return ExitCode::from(2);
        }
    };
    let now = chrono::Utc::now();
    let report = dendro_runtime::scan_host(&meta, now);
    let stats =
        match dendro_runtime::upsert_scanned(&mut registry, &report.entries, &report.missing) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("写入工具登记表失败: {e}");
                return ExitCode::from(2);
            }
        };
    println!(
        "扫描统计: scanned={} added={} updated={} duplicate={} rejected={} unannotated={} missing={}",
        report.entries.len(),
        stats.added,
        stats.updated,
        stats.duplicate,
        stats.rejected.len(),
        registry
            .list()
            .iter()
            .filter(|e| {
                e.purpose.is_none() && e.provider != "flatpak" && e.provider != "opt"
            })
            .count(),
        stats.missing.len()
    );
    for r in &stats.rejected {
        println!(
            "  rejected[{}] {}: {}",
            r.index,
            r.id.as_deref().unwrap_or("<无 id>"),
            r.reason
        );
    }
    for m in &stats.missing {
        println!("  已消失: {} ({})", m.name, m.id);
    }
    for e in registry.list() {
        if e.purpose.is_none() && e.provider != "flatpak" && e.provider != "opt" {
            println!("  待注释: {} ({})", e.id, e.path);
        }
    }
    println!(
        "登记表: {}（共 {} 条）",
        registry_path.display(),
        registry.len()
    );

    if let Some(proj) = parse_flag(args, "--projection") {
        let md =
            dendro_runtime::render_projection_md(&registry, &meta, &stats.missing, now, &root_path);
        let path = PathBuf::from(&proj);
        if let Some(dir) = path.parent() {
            if !dir.as_os_str().is_empty() {
                if let Err(e) = std::fs::create_dir_all(dir) {
                    eprintln!("创建投影目录失败: {e}");
                    return ExitCode::from(2);
                }
            }
        }
        if let Err(e) = std::fs::write(&path, md) {
            eprintln!("写入投影失败: {e}");
            return ExitCode::from(2);
        }
        println!("投影: {}（{} 条）", path.display(), registry.len());
    }
    ExitCode::SUCCESS
}

fn tools_note_cmd(args: &[String]) -> ExitCode {
    let Some(root) = parse_flag(args, "--root") else {
        eprintln!("缺少 --root <dir>");
        return ExitCode::from(2);
    };
    let Some(id) = parse_flag(args, "--id") else {
        eprintln!("缺少 --id <id>");
        return ExitCode::from(2);
    };
    let Some(purpose) = parse_flag(args, "--purpose") else {
        eprintln!("缺少 --purpose <text>");
        return ExitCode::from(2);
    };
    let registry_path = PathBuf::from(&root).join("tools.json");
    let mut registry = match dendro_store::ToolRegistry::open(&registry_path) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("打开工具登记表失败: {e}");
            return ExitCode::from(2);
        }
    };
    match dendro_runtime::set_tool_purpose(&mut registry, &id, &purpose) {
        Ok(outcome) => {
            println!("已写入用途: {id} = {purpose}（{outcome:?}）");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("写入用途失败: {e}");
            ExitCode::from(2)
        }
    }
}

fn tools_render_cmd(args: &[String]) -> ExitCode {
    let Some(root) = parse_flag(args, "--root") else {
        eprintln!("缺少 --root <dir>");
        return ExitCode::from(2);
    };
    let Some(proj) = parse_flag(args, "--projection") else {
        eprintln!("缺少 --projection <path>");
        return ExitCode::from(2);
    };
    let root_path = PathBuf::from(&root);
    let prefs_path = match parse_flag(args, "--prefs") {
        Some(p) => Some(PathBuf::from(p)),
        None => std::env::var("HOME")
            .map(|h| PathBuf::from(h).join(".qoder-cn/prefs/prefs.toml"))
            .ok()
            .filter(|p| p.exists()),
    };
    let meta = match prefs_path {
        Some(path) => match dendro_runtime::load_prefs_meta(&path) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(2);
            }
        },
        None => dendro_runtime::PrefsMeta::default(),
    };
    let registry_path = root_path.join("tools.json");
    let registry = match dendro_store::ToolRegistry::open(&registry_path) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("打开工具登记表失败: {e}");
            return ExitCode::from(2);
        }
    };
    let md =
        dendro_runtime::render_projection_md(&registry, &meta, &[], chrono::Utc::now(), &root_path);
    let path = PathBuf::from(&proj);
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            if let Err(e) = std::fs::create_dir_all(dir) {
                eprintln!("创建投影目录失败: {e}");
                return ExitCode::from(2);
            }
        }
    }
    if let Err(e) = std::fs::write(&path, md) {
        eprintln!("写入投影失败: {e}");
        return ExitCode::from(2);
    }
    println!("投影: {}（{} 条）", path.display(), registry.len());
    ExitCode::SUCCESS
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

/// mock 后端的保守提案：空前提 + 缺槽位 + low 置信（离线确定性，永远过硬校验）。
fn conservative_mock_proposal() -> dendro_proto::CandidateProposal {
    dendro_proto::CandidateProposal {
        proposal_summary: "记录摩擦并建议人工确认定位确定性兜底路径".into(),
        premise_ids: vec![],
        missing_slots: vec!["摩擦上下文与目标工具状态".into()],
        confidence: dendro_proto::Confidence::Low,
        suggested_action: dendro_proto::SuggestedAction {
            kind: "log_friction".into(),
            target: None,
            detail: None,
        },
    }
}

fn ingest_friction_cmd(args: &[String]) -> ExitCode {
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
    let text = String::from_utf8_lossy(&raw);
    let limit: usize = parse_flag(args, "--limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(usize::MAX);
    let token_budget: usize = parse_flag(args, "--token-budget")
        .and_then(|v| v.parse().ok())
        .unwrap_or(4096);
    let backend_name = parse_flag(args, "--backend");

    let mut records = dendro_runtime::parse_friction_lines(&text);
    records.truncate(limit);

    let root_path = PathBuf::from(&root);
    let mut ingestor = match dendro_runtime::FrictionIngestor::open(&root_path) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("打开摄入器失败: {e}");
            return ExitCode::from(2);
        }
    };

    // 可选 L4 后端（受 K1/K3 管控）；缺省只摄入不调模型
    let limits = BudgetLimits {
        max_steps: parse_flag(args, "--max-steps").and_then(|v| v.parse().ok()),
        max_wall_ms: parse_flag(args, "--max-wall-ms").and_then(|v| v.parse().ok()),
        max_tokens: parse_flag(args, "--max-tokens").and_then(|v| v.parse().ok()),
        max_calls: parse_flag(args, "--max-calls").and_then(|v| v.parse().ok()),
    };
    let mock;
    let subproc;
    let backend: Option<&dyn dendro_runtime::ComputeBackend> = match backend_name.as_deref() {
        None => None,
        Some("mock") => {
            mock = dendro_runtime::MockBackend::new("mock", conservative_mock_proposal());
            Some(&mock)
        }
        Some("dashscope") => {
            let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../scripts/dashscope_backend.py");
            subproc = dendro_runtime::SubprocessJsonBackend::new(
                "dashscope",
                "python3",
                vec![script.to_string_lossy().into_owned()],
            )
            .with_timeout(std::time::Duration::from_secs(90));
            Some(&subproc)
        }
        Some(other) => {
            eprintln!("未知 --backend {other}（可选 mock / dashscope，或缺省只摄入）");
            return ExitCode::from(2);
        }
    };

    let mut step = match ReasoningStep::open(
        root_path.join("trace.jsonl"),
        dendro_runtime::AbortHandle::new(),
        BudgetGuard::new(limits),
    ) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("打开编排器失败: {e}");
            return ExitCode::from(2);
        }
    };
    // docs/03 H.5：Accepted 候选落 ProposalStore；被拦截输出严禁落库
    let mut ledger = match dendro_runtime::ProposalLedger::open(&root_path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("打开提案登记表失败: {e}");
            return ExitCode::from(2);
        }
    };

    let mut stats = dendro_runtime::IngestStats {
        parsed: records.len(),
        ..Default::default()
    };
    let redacted_count = records.iter().filter(|r| r.redacted).count();
    for record in &records {
        let snapshot = match ingestor.record_friction(record, token_budget) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("摄入失败（{}）: {e}", record.trace_id());
                return ExitCode::from(2);
            }
        };
        stats.ingested += 1;
        if let Some(backend) = backend {
            match step.run(&snapshot, backend) {
                Ok(report) => {
                    stats.tally(&report.verdict);
                    if let Some(resp) = &report.response {
                        match ledger.record_accepted(
                            &resp.proposal,
                            &snapshot.trace_id,
                            &report.trace_event_ids,
                        ) {
                            Ok(dendro_runtime::LedgerOutcome::Stored(_)) => {
                                stats.proposals_stored += 1
                            }
                            Ok(dendro_runtime::LedgerOutcome::Duplicate(_)) => {
                                stats.proposals_duplicate += 1
                            }
                            Ok(dendro_runtime::LedgerOutcome::CapacityBlocked(msg)) => {
                                stats.proposals_capacity += 1;
                                eprintln!("提案落库被拒（队列已满，其余记录继续摄入）: {msg}");
                            }
                            Err(e) => {
                                eprintln!("提案落库存储失败: {e}");
                                return ExitCode::from(2);
                            }
                        }
                    }
                }
                Err(e) => {
                    eprintln!("编排器存储失败: {e}");
                    return ExitCode::from(2);
                }
            }
        }
    }

    println!(
        "摩擦摄入: parsed={} ingested={}（脱敏 {} 条）",
        stats.parsed, stats.ingested, redacted_count
    );
    if backend.is_some() {
        println!(
            "L4 裁决: accepted={} blocked={:?}（合计 {}）",
            stats.accepted,
            stats.blocked,
            stats.blocked_total()
        );
        println!(
            "提案落库: stored={} duplicate={} capacity_blocked={}（H.5）",
            stats.proposals_stored, stats.proposals_duplicate, stats.proposals_capacity
        );
        let b = step.budget();
        println!(
            "K3 预算: 已用 steps={} calls={} tokens={} wall_ms={}，余量 {:?}",
            b.usage().steps,
            b.usage().calls,
            b.usage().tokens,
            b.usage().wall_ms,
            b.remaining()
        );
    }
    println!(
        "trace: {}（下一步: dendro-runtime review --root {root} / self-model --root {root} --window <label>）",
        ingestor.trace_path().display(),
    );
    ExitCode::SUCCESS
}

fn review_cmd(args: &[String]) -> ExitCode {
    let Some(root) = parse_flag(args, "--root") else {
        eprintln!("缺少 --root <dir>");
        return ExitCode::from(2);
    };
    let auto = match parse_flag(args, "--auto-decision").as_deref() {
        None => None,
        Some("approve") => Some(true),
        Some("reject") => Some(false),
        Some(other) => {
            eprintln!("未知 --auto-decision {other}（仅 approve / reject）");
            return ExitCode::from(2);
        }
    };
    let reviewer = parse_flag(args, "--reviewer")
        .unwrap_or_else(|| std::env::var("USER").unwrap_or_else(|_| "human".into()));
    let root_path = PathBuf::from(&root);
    let mut state = match dendro_runtime::Reviewer::open(&root_path) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("打开审批器失败: {e}");
            return ExitCode::from(2);
        }
    };
    let items = state.pending();
    if items.is_empty() {
        println!(
            "无待审提案（decisions: {}）",
            root_path
                .join("decisions")
                .join("decisions.jsonl")
                .display()
        );
        return ExitCode::SUCCESS;
    }
    println!(
        "待审提案 {} 条（审批人: {reviewer}，模式: {}）",
        items.len(),
        if auto.is_some() {
            "非交互"
        } else {
            "交互"
        }
    );
    let mut approved = 0usize;
    let mut rejected = 0usize;
    let mut skipped = 0usize;
    let stdin = std::io::stdin();
    for item in &items {
        println!("\n── {}", item.proposal_id);
        println!("  状态: {:?}｜摘要: {}", item.status, item.summary);
        println!(
            "  premise_ids: {:?}｜missing_slots: {:?}｜confidence: {}",
            item.premise_ids, item.missing_slots, item.confidence
        );
        println!(
            "  suggested_action: {}{}{}",
            item.action_kind,
            item.action_target
                .as_deref()
                .map(|t| format!(" → {t}"))
                .unwrap_or_default(),
            item.action_detail
                .as_deref()
                .map(|d| format!("（{d}）"))
                .unwrap_or_default()
        );
        let (approve, reason): (bool, Option<String>) = match auto {
            Some(a) => (
                a,
                Some("--auto-decision 非交互裁决（docs/03 H.5 冒烟）".into()),
            ),
            None => {
                print!("  裁决? y=批准 n=驳回 s=跳过 q=退出（y/n 后可跟一行内理由）: ");
                let _ = std::io::stdout().flush();
                let mut line = String::new();
                match stdin.read_line(&mut line) {
                    Ok(0) => {
                        println!("  (stdin EOF，退出交互)");
                        break;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        eprintln!("  读取输入失败: {e}");
                        return ExitCode::from(2);
                    }
                }
                let mut tokens = line.trim().splitn(2, char::is_whitespace);
                match tokens.next().unwrap_or("") {
                    "y" | "yes" => (true, tokens.next().map(str::to_string)),
                    "n" | "no" => (false, tokens.next().map(str::to_string)),
                    "s" | "skip" => {
                        println!("  跳过");
                        skipped += 1;
                        continue;
                    }
                    "q" | "quit" => {
                        println!("  退出交互");
                        break;
                    }
                    other => {
                        println!("  未知输入 {other:?}，按跳过处理");
                        skipped += 1;
                        continue;
                    }
                }
            }
        };
        match state.decide(&item.proposal_id, approve, reason.as_deref(), &reviewer) {
            Ok(rec) => {
                if approve {
                    approved += 1;
                } else {
                    rejected += 1;
                }
                println!(
                    "  已裁决: decision_id={} outcome={:?}（trace 留痕 proposal + decision.recorded）",
                    rec.decision_id, rec.outcome
                );
            }
            Err(e) => {
                eprintln!("  裁决失败: {e}");
                return ExitCode::from(2);
            }
        }
    }
    println!("\n审批完成: approved={approved} rejected={rejected} skipped={skipped}");
    println!(
        "decisions: {}",
        root_path
            .join("decisions")
            .join("decisions.jsonl")
            .display()
    );
    ExitCode::SUCCESS
}
