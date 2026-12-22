//! H.7 确定性上下文编译器测试（docs/03 v2.11）：P0 硬失败、依赖闭包整组进退、
//! pinned 硬保护、缓存友好物理顺序与跨轮前缀稳定、预算上限 + 防丢报告完整性、逐字节可复算。

use dendro_runtime::{
    estimate_tokens, CandidateSource, CandidateTool, CompileError, CompiledContext, ContextBudget,
    ContextCompileRequest, ContextCompiler, ContextFactInput, DropReason, SessionTurnSummary,
};

fn fact(
    id: &str,
    text: &str,
    verified: bool,
    pinned: bool,
    relevance: i32,
    deps: &[&str],
    note: Option<&str>,
) -> ContextFactInput {
    ContextFactInput {
        fact_id: id.into(),
        text: text.into(),
        verified,
        status_note: note.map(str::to_string),
        pinned,
        depends_on_facts: deps.iter().map(|s| s.to_string()).collect(),
        relevance_score: relevance,
        updated_at_ms: 1000,
    }
}

fn cand(id: &str, score: i32, executable: bool) -> CandidateTool {
    CandidateTool {
        tool_id: id.into(),
        summary: format!("{id} 的确定性摘要"),
        score,
        reasons: vec![],
        source: if executable {
            CandidateSource::Dispatch
        } else {
            CandidateSource::Registry
        },
        executable,
    }
}

fn turn(id: &str) -> SessionTurnSummary {
    SessionTurnSummary {
        turn_id: id.into(),
        intent_short: "重命名".into(),
        outcome: "完成".into(),
        digest_sha256: None,
    }
}

fn budget(max_input: usize) -> ContextBudget {
    ContextBudget {
        max_input_tokens: max_input,
        max_facts: 20,
        max_tools: 20,
        max_recent_turns: 20,
    }
}

fn request(facts: Vec<ContextFactInput>) -> ContextCompileRequest {
    ContextCompileRequest {
        system_contract: "你是年轮运行时，只引用已核验事实。".into(),
        output_schema_hint: "返回 JSON：{proposal, premise_ids}".into(),
        core_tool_signatures: vec![
            "tool.text.sha256(input)".into(),
            "tool.math.eval(input)".into(),
        ],
        user_input: "把下载目录里的照片按日期重命名".into(),
        facts,
        candidates: vec![],
        recent_turns: vec![],
        budget: budget(4000),
    }
}

// ---------------------------------------------------------------------------
// 场景 1：P0 超预算硬失败（绝不静默截断）
// ---------------------------------------------------------------------------

#[test]
fn p0_over_budget_fails_hard_without_truncation() {
    let mut req = request(vec![]);
    req.budget.max_input_tokens = 30; // 连契约头都装不下
    let err = ContextCompiler::compile(&req).unwrap_err();
    match &err {
        CompileError::P0ExceedsBudget { required, limit } => {
            assert!(*required > *limit, "{required} > {limit}");
        }
    }
    assert!(err.to_string().contains("拒绝静默截断"));
}

// ---------------------------------------------------------------------------
// 场景 2：依赖闭包整组进退（不留结论裁前提）
// ---------------------------------------------------------------------------

#[test]
fn dependency_closure_enters_and_exits_as_a_group() {
    // a 未验证 → b（依赖 a）绝不单独入选
    let req = request(vec![
        fact("fact.a", "宿主有批量重命名命令", false, false, 9, &[], None),
        fact(
            "fact.b",
            "重命名结果可按 sha256 校验",
            true,
            false,
            8,
            &["fact.a"],
            None,
        ),
    ]);
    let out = ContextCompiler::compile(&req).unwrap();
    assert!(out.included_fact_ids.is_empty(), "{out:?}");
    let reasons: Vec<(&str, DropReason)> = out
        .dropped_report
        .entries
        .iter()
        .map(|e| (e.id.as_str(), e.reason))
        .collect();
    assert_eq!(
        reasons,
        vec![
            ("fact.a", DropReason::Unverified),
            ("fact.b", DropReason::MissingDependency),
        ]
    );

    // 两者均验证且预算充足 → 同时入选（id 升序）
    let req2 = request(vec![
        fact("fact.a", "宿主有批量重命名命令", true, false, 9, &[], None),
        fact(
            "fact.b",
            "重命名结果可按 sha256 校验",
            true,
            false,
            8,
            &["fact.a"],
            None,
        ),
    ]);
    let out2 = ContextCompiler::compile(&req2).unwrap();
    assert_eq!(out2.included_fact_ids, vec!["fact.a", "fact.b"]);
    assert!(out2.dropped_report.entries.is_empty());
}

// ---------------------------------------------------------------------------
// 场景 3：pinned 硬保护优先于高相关普通事实
// ---------------------------------------------------------------------------

#[test]
fn pinned_fact_wins_over_higher_relevance_normal_fact() {
    let long = "x".repeat(400);
    // 预算恰好只容 P0 + pinned，装不下 400 字的普通高分事实
    let mut req = request(vec![
        fact(
            "fact.pin",
            "关键前提：目标目录白名单",
            true,
            true,
            1,
            &[],
            None,
        ),
        fact("fact.hot", &long, true, false, 99, &[], None),
    ]);
    req.budget.max_input_tokens = 220;
    let out = ContextCompiler::compile(&req).unwrap();
    assert!(
        out.included_fact_ids.contains(&"fact.pin".to_string()),
        "{out:?}"
    );
    assert!(!out.included_fact_ids.contains(&"fact.hot".to_string()));
    assert!(out
        .dropped_report
        .entries
        .iter()
        .any(|e| e.id == "fact.hot" && e.reason == DropReason::BudgetExceeded));
    // pinned 不占 max_facts 名额：quota=1 时 pinned 仍进
    let mut req2 = request(vec![
        fact("fact.pin", "关键前提", true, true, 1, &[], None),
        fact("fact.other", "普通事实", true, false, 50, &[], None),
    ]);
    req2.budget = ContextBudget {
        max_facts: 1,
        ..budget(4000)
    };
    let out2 = ContextCompiler::compile(&req2).unwrap();
    assert_eq!(out2.included_fact_ids, vec!["fact.other", "fact.pin"]);
}

// ---------------------------------------------------------------------------
// 场景 4：缓存友好物理顺序 + 仅改 user_input 时前缀逐字节稳定
// ---------------------------------------------------------------------------

#[test]
fn physical_layout_is_cache_friendly_and_prefix_stable() {
    let mut req = request(vec![
        fact("fact.z", "zeta", true, false, 5, &[], None),
        fact("fact.a", "alpha", true, false, 9, &[], None),
    ]);
    req.core_tool_signatures
        .push("tool.time.diff(from,to)".into());
    req.candidates = vec![cand("cli.rg", 40, true), cand("cli.fd", 30, false)];
    req.recent_turns = vec![turn("turn-1"), turn("turn-2")];
    let out = ContextCompiler::compile(&req).unwrap();
    let t = &out.prompt_text;

    let order = [
        "## 系统契约",
        "## 输出结构约束",
        "## 核心工具签名",
        "## 已核验事实",
        "## 候选工具",
        "## 近期轮次摘要",
        "## 本轮用户输入",
    ];
    let mut last = 0usize;
    for head in order {
        let at = t.find(head).unwrap_or_else(|| panic!("缺区块 {head}"));
        assert!(at >= last, "区块顺序错乱: {head}");
        last = at;
    }
    // Static Prefix：签名按字典序
    let sig_block = &t[t.find("## 核心工具签名").unwrap()..t.find("## 已核验事实").unwrap()];
    let math = sig_block.find("tool.math.eval").unwrap();
    let diff = sig_block.find("tool.time.diff").unwrap();
    let sha = sig_block.find("tool.text.sha256").unwrap();
    assert!(math < sha && sha < diff, "签名字典序: {sig_block}");
    // Semi-Static：事实按 fact_id 升序
    let alpha = t.find("[fact.a] alpha").unwrap();
    let zeta = t.find("[fact.z] zeta").unwrap();
    assert!(alpha < zeta);
    // Dynamic Tail：user_input 在最尾
    assert!(t.ends_with("把下载目录里的照片按日期重命名\n"));
    // 轮次时间正序
    assert!(t.find("turn-1").unwrap() < t.find("turn-2").unwrap());

    // 仅替换 user_input → Static + Semi-Static 前缀逐字节不变
    let mut req2 = req.clone();
    req2.user_input = "换一个完全不同的任务描述".into();
    let out2 = ContextCompiler::compile(&req2).unwrap();
    let cut = out.prompt_text.find("## 候选工具").unwrap();
    assert_eq!(
        &out.prompt_text[..cut],
        &out2.prompt_text[..out2.prompt_text.find("## 候选工具").unwrap()],
        "静态+半静态前缀必须逐字节一致"
    );
    assert!(out2.prompt_text.ends_with("换一个完全不同的任务描述\n"));
}

// ---------------------------------------------------------------------------
// 场景 5：预算硬上限、P1>P2>P3 优先序与 dropped_report 完整性
// ---------------------------------------------------------------------------

#[test]
fn budget_cap_respects_priority_and_reports_every_drop() {
    let mut req = request(vec![
        fact("fact.p", "钉住的先决事实", true, true, 0, &[], None),
        fact("fact.g", "高相关事实", true, false, 9, &[], None),
        fact(
            "fact.s",
            "陈旧事实 已 stale",
            true,
            false,
            9,
            &[],
            Some("probe stale"),
        ),
        fact("fact.u", "未核验", false, false, 9, &[], None),
    ]);
    req.candidates = vec![
        cand("cli.exec", 50, true),
        cand("cli.reg", 40, false),
        cand("cli.zero", 0, true),
    ];
    req.recent_turns = (1..=5).map(|i| turn(&format!("turn-{i}"))).collect();
    req.budget = ContextBudget {
        max_input_tokens: 400,
        max_facts: 20,
        max_tools: 20,
        max_recent_turns: 3,
    };

    let out = ContextCompiler::compile(&req).unwrap();
    // 硬上限不变量
    assert!(out.estimated_tokens <= 400, "{}", out.estimated_tokens);
    // P1 保住：可核验事实全进；stale / 未核验被显式记弃
    assert_eq!(out.included_fact_ids, ["fact.g", "fact.p"]);
    let by_id: std::collections::BTreeMap<&str, DropReason> = out
        .dropped_report
        .entries
        .iter()
        .map(|e| (e.id.as_str(), e.reason))
        .collect();
    assert_eq!(by_id["fact.s"], DropReason::StaleOrSuspect);
    assert_eq!(by_id["fact.u"], DropReason::Unverified);
    assert_eq!(by_id["cli.zero"], DropReason::ZeroRelevance);
    // P2 排序：executable 优先（都进了预算则保序）
    if !out.included_tool_ids.is_empty() {
        assert_eq!(out.included_tool_ids[0], "cli.exec");
    }
    // P3 名额 3：最新 3 轮入选，最旧 2 轮 LimitExceeded
    assert_eq!(out.included_turn_ids, ["turn-3", "turn-4", "turn-5"]);
    assert_eq!(by_id["turn-1"], DropReason::LimitExceeded);
    assert_eq!(by_id["turn-2"], DropReason::LimitExceeded);
    // 防丢完整性：每个未入选输入 id 都能在 dropped_report 找到，且计数一致
    let counts = &out.dropped_report.counts_by_layer;
    assert_eq!(
        counts.values().sum::<usize>(),
        out.dropped_report.entries.len()
    );
    for e in &out.dropped_report.entries {
        assert!(counts.get(&e.layer).copied().unwrap_or(0) > 0, "{e:?}");
    }
    let all_in: usize =
        out.included_fact_ids.len() + out.included_tool_ids.len() + out.included_turn_ids.len();
    let all_dropped = out.dropped_report.entries.len();
    let all_input = 4 + 3 + 5; // 提交时要求全量对账：无静默丢失
    assert_eq!(all_in + all_dropped, all_input, "{out:?}");
}

// ---------------------------------------------------------------------------
// 场景 6：逐字节可复算 + 循环依赖不死循环
// ---------------------------------------------------------------------------

#[test]
fn compile_is_deterministic_and_survives_dependency_cycles() {
    let mut req = request(vec![
        fact("fact.x", "x 依赖 y", true, false, 7, &["fact.y"], None),
        fact("fact.y", "y 依赖 x", true, false, 6, &["fact.x"], None),
    ]);
    req.candidates = vec![cand("b.tool", 20, false), cand("a.tool", 20, true)];
    req.recent_turns = vec![turn("t1"), turn("t2")];

    let a = ContextCompiler::compile(&req).unwrap();
    let b = ContextCompiler::compile(&req).unwrap();
    fn snap(c: &CompiledContext) -> String {
        format!(
            "{}|{}|{:?}|{:?}|{:?}|{:?}",
            c.prompt_text,
            c.estimated_tokens,
            c.included_fact_ids,
            c.included_tool_ids,
            c.included_turn_ids,
            c.dropped_report
                .entries
                .iter()
                .map(|e| (e.layer.clone(), e.id.clone(), e.reason.as_str()))
                .collect::<Vec<_>>()
        )
    }
    assert_eq!(snap(&a), snap(&b), "同输入必逐字节一致");
    // 循环依赖折叠为一组整组进退（预算充足 → 双双入选）
    assert_eq!(a.included_fact_ids, ["fact.x", "fact.y"]);

    // 输入乱序不影响输出（确定性重排）
    req.facts.reverse();
    req.candidates.reverse();
    let c = ContextCompiler::compile(&req).unwrap();
    assert_eq!(snap(&a), snap(&c));

    // 估算口径自身：ASCII 4 字折 1、CJK 每字 2
    assert_eq!(estimate_tokens("abcd"), 1);
    assert_eq!(estimate_tokens("abcde"), 2, "ceil(5/4)");
    assert_eq!(estimate_tokens("年轮"), 4);
    assert_eq!(estimate_tokens(""), 0);
}
