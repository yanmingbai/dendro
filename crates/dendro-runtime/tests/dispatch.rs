//! H.6 工具分发与动态发现测试（`dispatch.rs` / `finder.rs`）：
//! 动态注册零路由改动、内置算子精度、零 token 直通断言、委派闭环留痕、未知目标 fail-closed。

use dendro_proto::{CandidateProposal, Confidence, SuggestedAction, ToolEntry};
use dendro_runtime::compute::MockBackend;
use dendro_runtime::finder::dispatch_from_proposal;
use dendro_runtime::{
    find_candidates, parse_friction_lines, try_dispatch_direct, AbortHandle, BudgetGuard,
    BudgetLimits, CandidateSource, DispatchStatus, FrictionIngestor, ReasoningStep, StepVerdict,
    ToolCallRequest, ToolDispatch, ToolSpec, TraceSink,
};
use dendro_store::{ToolRegistry, TraceStore};
use serde_json::{json, Value};
use tempfile::tempdir;

fn tool_candidate(kind: &str, target: Option<&str>, detail: Option<&str>) -> CandidateProposal {
    CandidateProposal {
        proposal_summary: "用确定性工具直接完成本次换算或计算".into(),
        premise_ids: vec![],
        missing_slots: vec![],
        confidence: Confidence::Medium,
        suggested_action: SuggestedAction {
            kind: kind.into(),
            target: target.map(str::to_string),
            detail: detail.map(str::to_string),
        },
    }
}

// ---------------------------------------------------------------------------
// 场景 1：运行中新注册 tool.unit.c_to_f —— 发现 + 直通 + 委派全可用，路由代码零改动
// ---------------------------------------------------------------------------

fn c_to_f_matcher(input: &str) -> Option<Value> {
    let s = input.trim();
    let head = s
        .strip_suffix(" to F")
        .or_else(|| s.strip_suffix("转华氏"))?
        .trim();
    let c = head.strip_suffix('C').or_else(|| head.strip_suffix('℃'))?;
    c.trim().parse::<f64>().ok().map(|v| json!({ "c": v }))
}

fn c_to_f_handler(args: &Value) -> Result<String, String> {
    let c = match args.get("c").and_then(Value::as_f64) {
        Some(v) => v,
        None => {
            let input = args
                .get("input")
                .and_then(Value::as_str)
                .ok_or_else(|| "缺少 c 或 input 参数".to_string())?;
            let num: String = input
                .chars()
                .filter(|ch| ch.is_ascii_digit() || matches!(ch, '.' | '-'))
                .collect();
            num.parse::<f64>()
                .map_err(|_| format!("无法从 \"{input}\" 提取摄氏数"))?
        }
    };
    Ok(format!("{}°F", c * 9.0 / 5.0 + 32.0))
}

#[test]
fn dynamic_registration_is_discovered_and_callable_without_router_changes() {
    let mut dispatch = ToolDispatch::with_builtins();
    dispatch
        .register(
            ToolSpec {
                tool_id: "tool.unit.c_to_f".into(),
                summary: "摄氏度换算华氏温度".into(),
                tags: ["温度", "单位", "摄氏", "华氏", "celsius", "fahrenheit"]
                    .map(str::to_string)
                    .to_vec(),
                input_hint: "c: 摄氏数值；或 input 形如 100C to F".into(),
                deterministic: true,
                direct_matcher: Some(c_to_f_matcher),
            },
            c_to_f_handler,
        )
        .expect("运行中注册新工具应成功");
    // 重复注册必须被拒（不改工具表语义）
    assert!(dispatch
        .register(
            ToolSpec {
                tool_id: "tool.unit.c_to_f".into(),
                summary: "重复注册".into(),
                tags: vec![],
                input_hint: String::new(),
                deterministic: false,
                direct_matcher: None,
            },
            c_to_f_handler,
        )
        .is_err());

    let cands = find_candidates("帮我换算摄氏度到华氏温度", &dispatch, None, 5);
    assert!(!cands.is_empty(), "基于元数据的打分发现必须命中新工具");
    assert_eq!(cands[0].tool_id, "tool.unit.c_to_f", "{cands:?}");
    assert_eq!(cands[0].source, CandidateSource::Dispatch);
    assert!(!cands[0].reasons.is_empty(), "候选必须带命中理由");

    // 前置直通：注册即生效，无任何路由分支
    let direct = try_dispatch_direct("100C to F", &mut dispatch).expect("唯一命中应直通");
    assert!(direct.ok, "{}", direct.output);
    assert_eq!(direct.output, "212°F");

    // 后置委派：新工具同样按 detail 执行
    let proposal = tool_candidate("tool_call", Some("tool.unit.c_to_f"), Some("37C to F"));
    let outcome = dispatch_from_proposal(&proposal, &mut dispatch, None);
    assert_eq!(outcome.status, DispatchStatus::Executed);
    assert_eq!(outcome.result.unwrap().output, "98.6°F");
}

// ---------------------------------------------------------------------------
// 场景 2：内置算子精度（复杂括号/方程、跨闰月差、精确 sha256、非法输入显式报错）
// ---------------------------------------------------------------------------

#[test]
fn builtin_operators_are_precise_and_reject_invalid_input() {
    let mut dispatch = ToolDispatch::with_builtins();
    let mut math = |expr: &str| -> (bool, String) {
        let r = dispatch.call(&ToolCallRequest {
            tool_id: "tool.math.eval".into(),
            args: json!({ "expr": expr }),
        });
        (r.ok, r.output)
    };

    let (ok, out) = math("2 + 3*4 - 6/2");
    assert!(ok && out == "11", "{out}");
    let (ok, out) = math("((2+3)*4-6)/7");
    assert!(ok && out == "2", "{out}");
    let (ok, out) = math("3*(x - 2) + 4 = 19");
    assert!(ok && out == "x = 7", "{out}");
    let (ok, out) = math("2*x + 1 = 0");
    assert!(ok && out == "x = -0.5", "{out}");

    // 非法输入全部显式失败，不 panic、不猜测
    for (bad, needle) in [
        ("5/0", "除以零"),
        ("3 + $ 4", "非法字符"),
        ("x*x = 4", "只允许一元一次"),
        ("x + 1 = x", "无解"),
        ("x + 1 = 1 + x", "无穷多解"),
        ("3x", "含未知数 x"),
        ("(1+2", "括号不配对"),
    ] {
        let (ok, out) = math(bad);
        assert!(!ok, "非法输入 {bad} 必须 ok=false");
        assert!(out.contains(needle), "{bad} → {out} 应含「{needle}」");
    }

    // 跨闰年/闰月时间差：2024-02-28 → 2024-03-01 = 2 天（闰年 2 月有 29 日）
    let r = dispatch.call(&ToolCallRequest {
        tool_id: "tool.time.diff".into(),
        args: json!({
            "from": "2024-02-28T00:00:00+00:00",
            "to": "2024-03-01T12:30:00+00:00"
        }),
    });
    assert!(r.ok, "{}", r.output);
    assert!(r.output.starts_with("2d 12h 30m"), "{}", r.output);
    assert!(
        r.output.contains("周三") && r.output.contains("周五"),
        "{}",
        r.output
    );

    // 纯日期 + input 分隔形态（tool_call detail 常见写法）
    let r = dispatch.call(&ToolCallRequest {
        tool_id: "tool.time.diff".into(),
        args: json!({ "input": "2024-03-01 → 2024-04-01" }),
    });
    assert!(r.ok && r.output.starts_with("31d "), "{}", r.output);

    // 精确 sha256（与公开测试向量一致）
    let r = dispatch.call(&ToolCallRequest {
        tool_id: "tool.text.sha256".into(),
        args: json!({ "text": "abc" }),
    });
    assert!(r.ok);
    assert_eq!(
        r.output,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    // observed_sha256 对自身输出可复算
    assert_eq!(
        r.observed_sha256,
        dendro_runtime::probe::sha256_hex(&r.output)
    );
}

// ---------------------------------------------------------------------------
// 场景 3：零 token 前置直通 —— MockBackend::calls()==0，且直通不吃 K3 之外的账
// ---------------------------------------------------------------------------

#[test]
fn direct_pre_path_never_touches_compute_backend() {
    let dir = tempdir().unwrap();
    let backend = MockBackend::new("mock", tool_candidate("log_friction", None, None));
    let mut dispatch = ToolDispatch::with_builtins();

    let hit = try_dispatch_direct("3*(x - 2) + 4 = 19", &mut dispatch).expect("算式应唯一命中直通");
    assert!(hit.ok && hit.output == "x = 7");
    assert_eq!(
        backend.calls(),
        0,
        "直通路径绝不经过 ComputeBackend → 零 token 消耗"
    );
    assert_eq!(dispatch.executed_calls(), 1);

    // 委派路径同样零 token（step.act 事件 tokens_est=0）
    let mut sink = TraceSink::open(dir.path().join("trace.jsonl"), "direct").unwrap();
    let proposal = tool_candidate("tool_call", Some("tool.math.eval"), Some("((2+3)*4-6)/7"));
    let outcome = dispatch_from_proposal(&proposal, &mut dispatch, Some(&mut sink));
    assert_eq!(outcome.status, DispatchStatus::Executed);
    assert_eq!(outcome.result.unwrap().output, "2");
    assert_eq!(backend.calls(), 0);
    let raw = std::fs::read_to_string(dir.path().join("trace.jsonl")).unwrap();
    assert!(raw.contains("\"tokens_est\":0"), "{raw}");
    assert!(raw.contains("\"event\":\"step.act\""), "{raw}");

    // 非算式文本必须不触发直通（不误拦正常链路）
    assert!(try_dispatch_direct("please check the config file", &mut dispatch).is_none());
    assert!(
        try_dispatch_direct("2024-01-31", &mut dispatch).is_none(),
        "纯日期不是算式"
    );
    // 日期差可直通；两个 matcher 同时命中的歧义输入不直通
    assert!(try_dispatch_direct("2024-03-01 -> 2024-03-05", &mut dispatch).is_some());

    // K3 挂接：预算触顶后 handler 不再执行、executed_calls 不涨
    dispatch.set_budget(BudgetGuard::new(BudgetLimits {
        max_calls: Some(0),
        ..BudgetLimits::default()
    }));
    let before = dispatch.executed_calls();
    let blocked =
        try_dispatch_direct("1+2", &mut dispatch).expect("仍命中直通（工具可被 K3 拦下）");
    assert!(
        !blocked.ok,
        "K3 触顶必须拦下 handler 执行: {}",
        blocked.output
    );
    assert!(blocked.output.contains("K3 预算触顶"));
    assert_eq!(
        dispatch.executed_calls(),
        before,
        "被拦调用不计入 executed_calls"
    );
    assert_eq!(backend.calls(), 0);
}

// ---------------------------------------------------------------------------
// 场景 4：委派闭环 —— 日志 → MockBackend 转写 tool_call → 确定性执行 x=4 + 留痕
// ---------------------------------------------------------------------------

#[test]
fn delegated_proposal_from_llm_step_executes_deterministically_with_trace() {
    let dir = tempdir().unwrap();
    let root = dir.path();

    let records = parse_friction_lines("[calc] error: 3*(x - 2) + 4 = 19 算不出来");
    let mut ingestor = FrictionIngestor::open(root).unwrap();
    let snapshot = ingestor.record_friction(&records[0], 1024).unwrap();

    let backend = MockBackend::new(
        "mock",
        tool_candidate("tool_call", Some("tool.math.eval"), Some("2*x + 3 = 11")),
    );
    let mut step = ReasoningStep::open(
        root.join("trace.jsonl"),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits::default()),
    )
    .unwrap();
    let report = step.run(&snapshot, &backend).unwrap();
    assert!(
        matches!(report.verdict, StepVerdict::Accepted),
        "{:?}",
        report.verdict
    );
    let response = report.response.expect("Accepted 必带响应");

    let mut dispatch = ToolDispatch::with_builtins();
    let mut sink = TraceSink::open(root.join("dispatch-trace.jsonl"), "dispatch").unwrap();
    let outcome = dispatch_from_proposal(&response.proposal, &mut dispatch, Some(&mut sink));

    assert_eq!(outcome.status, DispatchStatus::Executed);
    let result = outcome.result.clone().expect("已执行");
    assert!(result.ok && result.output == "x = 4", "{result:?}");
    assert_eq!(
        response.tokens_used, 100,
        "L4 只在转写参数时消耗（mock 记账值）"
    );
    assert_eq!(backend.calls(), 1, "执行阶段不再调用后端");
    assert_eq!(dispatch.executed_calls(), 1);

    // 留痕：1 条 step.act，复用现有标签，state_hash_after 带输出 sha256
    let trace = TraceStore::open(root.join("dispatch-trace.jsonl")).unwrap();
    assert_eq!(trace.len(), 1);
    let raw = std::fs::read_to_string(root.join("dispatch-trace.jsonl")).unwrap();
    assert!(raw.contains("\"event\":\"step.act\""), "{raw}");
    assert!(raw.contains(&result.observed_sha256), "留痕须可复算核对");
    assert!(raw.contains("tool.math.eval"));
}

// ---------------------------------------------------------------------------
// 场景 5：未知工具 id / 非 tool_call —— fail-closed 拒绝 + 留痕，不放行、不幻觉
// ---------------------------------------------------------------------------

#[test]
fn unknown_target_fails_closed_with_trace_and_no_fabricated_result() {
    let dir = tempdir().unwrap();
    let mut sink = TraceSink::open(dir.path().join("trace.jsonl"), "guard").unwrap();
    let mut dispatch = ToolDispatch::with_builtins();

    let proposal = tool_candidate(
        "tool_call",
        Some("tool.quantum.solve"),
        Some("x = ? 帮我解量子方程"),
    );
    let outcome = dispatch_from_proposal(&proposal, &mut dispatch, Some(&mut sink));
    assert_eq!(outcome.status, DispatchStatus::Rejected);
    assert!(outcome.result.is_none(), "未登记工具绝不产出（编造的）结果");
    assert!(outcome.tool_id.as_deref() == Some("tool.quantum.solve"));
    let reason = outcome.reject_reason.expect("显式拒绝理由");
    assert!(reason.contains("fail-closed"), "{reason}");
    assert_eq!(dispatch.executed_calls(), 0, "被拒提案不得触达任何 handler");

    // 留痕两条：error(tool.unknown_target / missing_tool) + friction.detected(missing_primitive)
    let trace = TraceStore::open(dir.path().join("trace.jsonl")).unwrap();
    assert_eq!(trace.len(), 2);
    let raw = std::fs::read_to_string(dir.path().join("trace.jsonl")).unwrap();
    assert!(raw.contains("tool.unknown_target"), "{raw}");
    assert!(raw.contains("missing_tool"), "{raw}");
    assert!(raw.contains("friction.detected"), "{raw}");
    assert!(raw.contains("missing_primitive"), "{raw}");

    // target 为空同样 fail-closed
    let no_target = tool_candidate("tool_call", Some("  "), None);
    let outcome = dispatch_from_proposal(&no_target, &mut dispatch, None);
    assert_eq!(outcome.status, DispatchStatus::Rejected);
    assert!(outcome.result.is_none());

    // 非 tool_call 动作：不动作、不留痕（由原有链路处理）
    let other = tool_candidate("log_friction", None, None);
    let outcome = dispatch_from_proposal(&other, &mut dispatch, None);
    assert_eq!(outcome.status, DispatchStatus::NotToolCall);
    assert!(outcome.trace_event_ids.is_empty());
    assert_eq!(
        TraceStore::open(dir.path().join("trace.jsonl"))
            .unwrap()
            .len(),
        2
    );
}

// ---------------------------------------------------------------------------
// 附加：registry 候选提示（G 节静态登记只提示、不执行）
// ---------------------------------------------------------------------------

#[test]
fn registry_entries_surface_as_hint_candidates_only() {
    let dir = tempdir().unwrap();
    let mut registry = ToolRegistry::open(dir.path().join("tools.jsonl")).unwrap();
    registry
        .register(&ToolEntry {
            id: "cli-ncdc".into(),
            provider: "cli".into(),
            path: "/usr/bin/ncdc".into(),
            version: None,
            installed_via: None,
            installed_at: None,
            purpose: Some("ncurses 磁盘用量计算器".into()),
            last_seen: None,
            evidence_cmd: Some("ncdc --version".into()),
        })
        .unwrap();

    let dispatch = ToolDispatch::with_builtins();
    let cands = find_candidates("磁盘用量计算", &dispatch, Some(&registry), 5);
    let hit = cands
        .iter()
        .find(|c| c.tool_id == "cli-ncdc")
        .expect("registry 条目应作为候选出现");
    assert_eq!(hit.source, CandidateSource::Registry);
    assert!(!hit.executable, "静态条目可被发现，不可执行（H.6.1）");
    assert!(
        hit.reasons.iter().any(|r| r.contains("仅静态登记")),
        "{:?}",
        hit.reasons
    );
    // registry 候选不在 dispatch 表内 → 直接委派必然 fail-closed
    let mut dispatch = ToolDispatch::with_builtins();
    let proposal = tool_candidate("tool_call", Some("cli-ncdc"), None);
    let outcome = dispatch_from_proposal(&proposal, &mut dispatch, None);
    assert_eq!(outcome.status, DispatchStatus::Rejected);
}

// ---------------------------------------------------------------------------
// H.6.1 桥接场景 1：prefctl 风格的静态条目自动召回（零路由规则，executable=false）
// ---------------------------------------------------------------------------

fn entry(id: &str, purpose: &str) -> ToolEntry {
    ToolEntry {
        id: id.into(),
        provider: "cli".into(),
        path: format!("/usr/bin/{id}"),
        version: None,
        installed_via: Some("apt".into()),
        installed_at: None,
        purpose: Some(purpose.into()),
        last_seen: None,
        evidence_cmd: Some(format!("{id} --version")),
    }
}

fn prefctl_like_registry(dir: &std::path::Path) -> ToolRegistry {
    let mut reg = ToolRegistry::open(dir.join("tools.json")).unwrap();
    reg.register(&entry(
        "cli-ncdu",
        "交互式磁盘用量分析器，浏览各目录占用空间，找出最占地的文件夹",
    ))
    .unwrap();
    reg.register(&entry(
        "cli-hyperfine",
        "命令行性能基准测试工具，多次运行程序测量执行耗时",
    ))
    .unwrap();
    reg.register(&entry(
        "cli-sqlite3",
        "SQLite 数据库命令行，查询和修改数据库文件",
    ))
    .unwrap();
    reg.register(&entry("cli-fd-find", "快速文件查找器，按名字模式定位文件"))
        .unwrap();
    reg
}

#[test]
fn prefctl_style_entries_are_recalled_as_discoverable_only() {
    let dir = tempdir().unwrap();
    let registry = prefctl_like_registry(dir.path());
    let dispatch = ToolDispatch::with_builtins();

    let cands = find_candidates(
        "哪个目录占的空间最大，帮我看看磁盘用量",
        &dispatch,
        Some(&registry),
        6,
    );
    let ncdu = cands
        .iter()
        .find(|c| c.tool_id == "cli-ncdu")
        .expect("purpose 词元命中应自动召回 ncdu，无任何写死路由规则");
    assert_eq!(ncdu.source, CandidateSource::Registry);
    assert!(!ncdu.executable);
    assert!(ncdu.score > 0 && !ncdu.reasons.is_empty(), "{ncdu:?}");

    let cands = find_candidates(
        "给这条命令做性能基准，测执行耗时",
        &dispatch,
        Some(&registry),
        6,
    );
    assert!(
        cands
            .iter()
            .any(|c| c.tool_id == "cli-hyperfine" && !c.executable),
        "{cands:?}"
    );

    // 静态条目绝不因召回而获得执行通道：dispatch 表纹丝不动
    assert!(dispatch.spec("cli-ncdu").is_none());
    assert_eq!(
        dispatch.len(),
        3,
        "registry 不注入 handler，可执行白名单不变"
    );
}

// ---------------------------------------------------------------------------
// H.6.1 桥接场景 2：可执行优先 —— 同 id 去重保留 Dispatch；同分 executable 排前
// ---------------------------------------------------------------------------

#[test]
fn executable_candidates_dedup_and_win_ordering() {
    let dir = tempdir().unwrap();
    let mut registry = ToolRegistry::open(dir.path().join("tools.json")).unwrap();
    // 与内置可执行工具同 id 的静态条目：合并后只应剩 Dispatch 版本
    registry
        .register(&entry(
            "tool.text.sha256",
            "静态清单里的哈希条目（应被去重）",
        ))
        .unwrap();
    let mut dispatch = ToolDispatch::with_builtins();

    let cands = find_candidates("sha256 文本哈希摘要计算", &dispatch, Some(&registry), 10);
    let dup: Vec<_> = cands
        .iter()
        .filter(|c| c.tool_id == "tool.text.sha256")
        .collect();
    assert_eq!(dup.len(), 1, "同 tool_id 双侧命中只保留 Dispatch 版本");
    assert!(dup[0].executable && dup[0].source == CandidateSource::Dispatch);

    // 同分对决：构造元数据完全等分的两侧，字母序不利的 Dispatch 仍须排前
    dispatch
        .register(
            ToolSpec {
                tool_id: "z-exec.tool".into(),
                summary: "查找文件器".into(),
                tags: vec![],
                input_hint: String::new(),
                deterministic: false,
                direct_matcher: None,
            },
            |_args| Ok("命中".into()),
        )
        .unwrap();
    registry
        .register(&entry("a-reg.tool", "查找文件器"))
        .unwrap();
    let cands = find_candidates("查找文件", &dispatch, Some(&registry), 10);
    let exec = cands
        .iter()
        .position(|c| c.tool_id == "z-exec.tool")
        .expect("dispatch 候选在场");
    let reg = cands
        .iter()
        .position(|c| c.tool_id == "a-reg.tool")
        .expect("registry 候选在场");
    assert_eq!(cands[exec].score, cands[reg].score, "同分前提成立");
    assert!(
        exec < reg,
        "同分必须 executable 优先，而非字母序: {cands:?}"
    );
}

// ---------------------------------------------------------------------------
// H.6.1 桥接场景 3：可召回 ≠ 可执行 —— 委派 fail-closed 拦截 + error/friction 留痕
// ---------------------------------------------------------------------------

#[test]
fn registry_recalled_tool_delegation_is_fail_closed_with_trace() {
    let dir = tempdir().unwrap();
    let registry = prefctl_like_registry(dir.path());
    let mut dispatch = ToolDispatch::with_builtins();
    assert_eq!(dispatch.load_registry_hint(&registry), 4);

    // 闸门三态：白名单内 OK；registry 命中给专属理由；完全未知给通用 fail-closed 理由
    assert!(dendro_runtime::resolve_dispatch_permission("tool.math.eval", &dispatch).is_ok());
    let rej = dendro_runtime::resolve_dispatch_permission("cli-ncdu", &dispatch).unwrap_err();
    assert!(
        rej.message.contains("ToolRegistry") && rej.message.contains("可执行白名单"),
        "{rej:?}"
    );
    let ghost =
        dendro_runtime::resolve_dispatch_permission("tool.quantum.solve", &dispatch).unwrap_err();
    assert!(ghost.message.contains("fail-closed"), "{ghost:?}");

    // 模型提案一个「可召回但未白名单」的工具：显式拒绝、零执行、留痕两条
    let mut sink = TraceSink::open(dir.path().join("trace.jsonl"), "bridge").unwrap();
    let proposal = tool_candidate("tool_call", Some("cli-ncdu"), Some("ncdu /home/bym"));
    let outcome = dispatch_from_proposal(&proposal, &mut dispatch, Some(&mut sink));
    assert_eq!(outcome.status, DispatchStatus::Rejected);
    assert!(outcome.result.is_none(), "绝不编造输出，更不派生子进程");
    let reason = outcome.reject_reason.expect("显式拒绝理由");
    assert!(
        reason.contains("静态清单") && reason.contains("可执行白名单"),
        "{reason}"
    );
    assert_eq!(
        dispatch.executed_calls(),
        0,
        "未白名单工具的 handler 通道根本不存在"
    );
    assert_eq!(outcome.trace_event_ids.len(), 2);

    let trace = TraceStore::open(dir.path().join("trace.jsonl")).unwrap();
    assert_eq!(trace.len(), 2);
    let raw = std::fs::read_to_string(dir.path().join("trace.jsonl")).unwrap();
    assert!(
        raw.contains("tool.unknown_target") && raw.contains("missing_tool"),
        "{raw}"
    );
    assert!(
        raw.contains("friction.detected") && raw.contains("missing_primitive"),
        "{raw}"
    );
    // SelfModel 可识别的高频缺口信号：friction 事件 wanted 直指待接入工具
    assert!(raw.contains("cli-ncdu"), "{raw}");
}

// ---------------------------------------------------------------------------
// H.6.1 桥接场景 4：直通隔离 —— try_dispatch_direct 永远摸不到静态条目
// ---------------------------------------------------------------------------

#[test]
fn direct_path_is_isolated_from_registry_entries() {
    let dir = tempdir().unwrap();
    let registry = prefctl_like_registry(dir.path());
    let mut dispatch = ToolDispatch::with_builtins();
    dispatch.load_registry_hint(&registry);

    // 静态条目的 evidence_cmd / path 形态输入绝不获得直通执行
    assert!(try_dispatch_direct("ncdu --version", &mut dispatch).is_none());
    assert!(try_dispatch_direct("ncdu /home/bym", &mut dispatch).is_none());
    assert!(try_dispatch_direct("hyperfine 'sleep 1'", &mut dispatch).is_none());
    assert_eq!(dispatch.executed_calls(), 0);

    // 直通命中的 tool_id 永远出自编译期注册表（哪怕 registry 里有同名条目）
    let hit = try_dispatch_direct("sha256:abc", &mut dispatch).expect("内置直通仍在");
    assert_eq!(hit.tool_id, "tool.text.sha256");
    assert!(hit.ok && hit.output.starts_with("ba7816bf"));
    assert_eq!(dispatch.executed_calls(), 1);
}

// ---------------------------------------------------------------------------
// v2.10 任务 1：零相关不加基础分 —— 内置工具不得凭 deterministic+direct 白拿 8 分
// ---------------------------------------------------------------------------

#[test]
fn zero_relevance_tools_get_no_baseline_boost() {
    let dir = tempdir().unwrap();
    let registry = prefctl_like_registry(dir.path());
    let dispatch = ToolDispatch::with_builtins();

    // 查询只与 cli-ncdu 的 purpose 弱命中（summary 词元重叠），三个内置工具零命中
    let cands = find_candidates("磁盘空间占用浏览", &dispatch, Some(&registry), 5);
    assert!(
        cands.iter().any(|c| c.tool_id == "cli-ncdu"),
        "弱命中的静态条目必须出现在候选: {cands:?}"
    );
    for builtin in ["tool.math.eval", "tool.time.diff", "tool.text.sha256"] {
        assert!(
            !cands.iter().any(|c| c.tool_id == builtin),
            "{builtin} 与查询零相关，不得凭属性分（+5/+3）进入候选: {cands:?}"
        );
    }
    // 打分核心直接断言：零相关 = 0 分，即便属性齐全
    let spec = dispatch.spec("tool.math.eval").expect("内置在表");
    let view = dendro_runtime::view_from_spec(spec);
    let q_tokens: std::collections::HashSet<String> =
        dendro_runtime::finder::tokenize("磁盘空间占用浏览")
            .into_iter()
            .collect();
    let (score, reasons) = dendro_runtime::score_view(&view, &q_tokens, "磁盘空间占用浏览");
    assert_eq!(score, 0, "零相关强制 0 分（reasons={reasons:?}）");
    assert!(reasons.is_empty());

    // 命中后加权仍在：查询含 sha256 → 基础分 > 0 且 deterministic 加分保留
    let cands = find_candidates("用 sha256 算文本哈希", &dispatch, Some(&registry), 5);
    let sha = cands
        .iter()
        .find(|c| c.tool_id == "tool.text.sha256")
        .expect("命中查询词元的内置工具仍在候选");
    assert!(sha.executable && sha.score > 0);
}
