//! H.6.1 桥接示例：静态清单（tools-import 导入的 prefctl 条目）自动召回 → fail-closed 拦截留痕。
//!
//! 运行：
//! 1. `prefctl tools --json > /tmp/prefctl-tools.json`
//! 2. `cargo run -p dendro-runtime --bin dendro-runtime -- tools-import --root <目录> --input /tmp/prefctl-tools.json`
//! 3. `cargo run -p dendro-runtime --example registry_bridge -- <目录> [查询词]`
//!
//! 演示铁律：registry 条目**可被发现 ≠ 允许执行**——召回只给候选提示，
//! 委派与直通全被闸门拦下，绝不派生子进程，全程 error + friction.detected 留痕。

use dendro_proto::{CandidateProposal, Confidence, SuggestedAction};
use dendro_runtime::{
    dispatch_from_proposal, find_candidates, try_dispatch_direct, CandidateSource, DispatchStatus,
    ToolDispatch, TraceSink,
};
use dendro_store::ToolRegistry;

fn main() {
    let mut argv = std::env::args().skip(1);
    let dir = argv
        .next()
        .unwrap_or_else(|| "/tmp/dendro-bridge-live".into());
    let query = argv
        .next()
        .unwrap_or_else(|| "哪个目录占的空间最大，帮我看看磁盘用量".into());
    let root = std::path::Path::new(&dir);
    let registry_path = root.join("tools.json");
    let registry = ToolRegistry::open(&registry_path)
        .unwrap_or_else(|e| panic!("先运行 tools-import 生成 {}: {e}", registry_path.display()));

    let mut dispatch = ToolDispatch::with_builtins();
    let hinted = dispatch.load_registry_hint(&registry);
    println!(
        "静态清单: {} 条已登记（可执行白名单仍只有编译期注册的 {} 个 handler）",
        hinted,
        dispatch.len()
    );

    // ① 自动召回：无任何按工具写死的路由规则，纯元数据打分
    println!("\n—— ① find_candidates(query={query:?}) ——");
    let cands = find_candidates(&query, &dispatch, Some(&registry), 5);
    for c in &cands {
        println!(
            "{}: score={} executable={} source={:?}（{}）",
            c.tool_id,
            c.score,
            c.executable,
            c.source,
            c.reasons.join(" / ")
        );
    }
    let recalled = cands
        .iter()
        .find(|c| c.source == CandidateSource::Registry)
        .expect("静态条目应被召回");

    // ② 直通隔离：静态条目的命令行形态输入不会获得零 token 直通
    let evidence = registry
        .get(&recalled.tool_id)
        .and_then(|e| e.evidence_cmd.clone())
        .unwrap_or_default();
    let direct = try_dispatch_direct(&evidence, &mut dispatch);
    println!(
        "\n—— ② 直通隔离 ——\n对 {:?} 尝试前置直通 → {:?}",
        evidence,
        direct.map(|r| r.tool_id)
    );

    // ③ 委派 fail-closed：召回的静态条目被模型提案执行 → 显式拒绝 + 留痕，绝不编造
    let proposal = CandidateProposal {
        proposal_summary: format!("调用召回的静态工具 {}", recalled.tool_id),
        premise_ids: vec![],
        missing_slots: vec![],
        confidence: Confidence::Medium,
        suggested_action: SuggestedAction {
            kind: "tool_call".into(),
            target: Some(recalled.tool_id.clone()),
            detail: Some(evidence.clone()),
        },
    };
    let trace_path = root.join("dispatch-trace.jsonl");
    let mut sink = TraceSink::open(&trace_path, "bridge").expect("留痕");
    let outcome = dispatch_from_proposal(&proposal, &mut dispatch, Some(&mut sink));
    println!("\n—— ③ 委派 fail-closed ——");
    println!(
        "{:?}: {}（result={:?}, executed_calls={}）",
        outcome.status,
        outcome.reject_reason.expect("显式拒绝理由"),
        outcome.result,
        dispatch.executed_calls()
    );
    assert_eq!(outcome.status, DispatchStatus::Rejected);
    assert_eq!(dispatch.executed_calls(), 0, "静态条目不存在任何执行通道");

    // 对照：白名单内的编译期工具照常委派执行
    let ok = CandidateProposal {
        proposal_summary: "用已注册确定性工具解方程".into(),
        premise_ids: vec![],
        missing_slots: vec![],
        confidence: Confidence::Medium,
        suggested_action: SuggestedAction {
            kind: "tool_call".into(),
            target: Some("tool.math.eval".into()),
            detail: Some("2*x + 3 = 11".into()),
        },
    };
    let ok_outcome = dispatch_from_proposal(&ok, &mut dispatch, Some(&mut sink));
    println!(
        "对照（白名单内）: {:?} {}",
        ok_outcome.status,
        ok_outcome.result.expect("已执行").output
    );

    println!("\n留痕文件: {}", trace_path.display());
    for line in std::fs::read_to_string(&trace_path)
        .expect("读留痕")
        .lines()
    {
        println!("{line}");
    }
}
