//! H.7 演示：确定性上下文编译的跨轮前缀稳定性与防丢闭环。
//!
//! 运行：`cargo run -p dendro-runtime --example context_compile`

use dendro_runtime::{
    CandidateSource, CandidateTool, CompileError, ContextBudget, ContextCompileRequest,
    ContextCompiler, ContextFactInput, SessionTurnSummary,
};

fn main() {
    let req = ContextCompileRequest {
        system_contract: "你是年轮运行时，只引用已核验事实。".into(),
        output_schema_hint: "返回 JSON：{proposal, premise_ids}".into(),
        core_tool_signatures: vec![
            "tool.text.sha256(input)".into(),
            "tool.math.eval(input)".into(),
        ],
        user_input: "把下载目录里的照片按日期重命名".into(),
        facts: vec![
            ContextFactInput {
                fact_id: "fact.whitelist".into(),
                text: "宿主提供 mv 批量改名，目标目录在白名单内".into(),
                verified: true,
                status_note: None,
                pinned: true,
                depends_on_facts: vec![],
                relevance_score: 1,
                updated_at_ms: 1000,
            },
            ContextFactInput {
                fact_id: "fact.nautilus".into(),
                text: "nautilus 不支持命令行批量改名".into(),
                verified: false,
                status_note: None,
                pinned: false,
                depends_on_facts: vec![],
                relevance_score: 9,
                updated_at_ms: 1000,
            },
        ],
        candidates: vec![
            CandidateTool {
                tool_id: "cli-mv".into(),
                summary: "移动/重命名文件".into(),
                score: 40,
                reasons: vec![],
                source: CandidateSource::Dispatch,
                executable: true,
            },
            CandidateTool {
                tool_id: "opt-ncdu".into(),
                summary: "磁盘占用浏览".into(),
                score: 0,
                reasons: vec![],
                source: CandidateSource::Registry,
                executable: false,
            },
        ],
        policy_rules: vec![],
        recent_turns: vec![SessionTurnSummary {
            turn_id: "turn-9".into(),
            intent_short: "列举下载目录".into(),
            outcome: "成功".into(),
            digest_sha256: Some("a1b2c3d4".into()),
        }],
        budget: ContextBudget {
            max_input_tokens: 4000,
            max_facts: 20,
            max_tools: 20,
            max_recent_turns: 20,
        },
    };

    let out = ContextCompiler::compile(&req).unwrap();
    let cut = out.prompt_text.find("## 候选工具").unwrap();
    println!(
        "=== 第 1 轮 prompt_text（静态+半静态前缀，共 {} tokens）===",
        out.estimated_tokens
    );
    println!("{}", &out.prompt_text[..cut]);
    println!("=== dropped_report ===");
    for e in &out.dropped_report.entries {
        println!("  [{}] {} → {}", e.layer, e.id, e.reason.as_str());
    }
    println!(
        "  counts_by_layer = {:?}",
        out.dropped_report.counts_by_layer
    );
    println!(
        "  入选 facts={} tools={} turns={}",
        out.included_fact_ids.join(","),
        out.included_tool_ids.join(","),
        out.included_turn_ids.join(",")
    );

    // 仅替换用户输入 → 前缀逐字节稳定（缓存友好）
    let mut req2 = req;
    req2.user_input = "把下载目录里的照片按日期重命名 —— 换一个说法再问一次".into();
    let out2 = ContextCompiler::compile(&req2).unwrap();
    let cut2 = out2.prompt_text.find("## 候选工具").unwrap();
    println!(
        "\n=== 第 2 轮（仅 user_input 变化）前缀对比：{:?} ===",
        out.prompt_text[..cut] == out2.prompt_text[..cut2]
    );

    // P0 超预算 → 硬失败，绝不静默截断
    req2.budget.max_input_tokens = 30;
    let err = ContextCompiler::compile(&req2).unwrap_err();
    match &err {
        CompileError::P0ExceedsBudget { required, limit } => {
            println!("\nP0 硬失败: required={required} limit={limit}");
        }
    }
    println!("  {err}");
}
