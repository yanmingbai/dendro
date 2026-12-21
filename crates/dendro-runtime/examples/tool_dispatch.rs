//! H.6 工具分发示例：动态自发现（新工具零路由改动）+ 零 token 前置直通 + 后置委派。
//!
//! 运行：`cargo run -p dendro-runtime --example tool_dispatch -- <输出目录>`
//! 不接任何真实模型：MockBackend 只演示「模型转写参数 → 确定性工具执行」的分工。

use dendro_proto::{CandidateProposal, Confidence, SuggestedAction, WorkspaceSnapshot};
use dendro_runtime::{
    dispatch_from_proposal, find_candidates, parse_friction_lines, try_dispatch_direct,
    AbortHandle, BudgetGuard, BudgetLimits, DispatchStatus, FrictionIngestor, MockBackend,
    ReasoningStep, ToolCallRequest, ToolDispatch, ToolSpec, TraceSink,
};
use serde_json::{json, Value};

fn c_to_f_matcher(input: &str) -> Option<Value> {
    let s = input.trim();
    let head = s.strip_suffix(" to F")?.trim();
    let c = head.strip_suffix('C')?;
    c.trim().parse::<f64>().ok().map(|v| json!({ "c": v }))
}

fn c_to_f_handler(args: &Value) -> Result<String, String> {
    let c = args
        .get("c")
        .and_then(Value::as_f64)
        .ok_or_else(|| "缺少 c 参数".to_string())?;
    Ok(format!("{}°F", c * 9.0 / 5.0 + 32.0))
}

fn main() {
    let dir = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/tmp/dendro-dispatch-demo".into());
    std::fs::create_dir_all(&dir).expect("创建输出目录");
    let root = std::path::Path::new(&dir);

    let mut dispatch = ToolDispatch::with_builtins();

    // ① 动态自发现：运行中注册摄氏→华氏换算器，路由与发现代码零改动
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
        .expect("注册新工具");
    println!("—— ① 动态自发现（新工具注册后直接查询）——");
    for c in find_candidates("帮我换算摄氏度到华氏温度", &dispatch, None, 3) {
        println!(
            "{} (score={}, {:?})",
            c.tool_id,
            c.score,
            c.reasons.join(" / ")
        );
    }
    let direct = try_dispatch_direct("100C to F", &mut dispatch).expect("唯一命中直通");
    println!(
        "新工具直通执行: {}（ok={}, tokens=0, L4 未参与）",
        direct.output, direct.ok
    );

    // ② 零 token 前置直通：纯算式不经 ComputeBackend
    let backend = MockBackend::new(
        "mock",
        CandidateProposal {
            proposal_summary: "用确定性工具直接解方程".into(),
            premise_ids: vec![],
            missing_slots: vec![],
            confidence: Confidence::Medium,
            suggested_action: SuggestedAction {
                kind: "tool_call".into(),
                target: Some("tool.math.eval".into()),
                detail: Some("2*x + 3 = 11".into()),
            },
        },
    );
    println!("\n—— ② 前置直通（零 token）——");
    let hit = try_dispatch_direct("3*(x - 2) + 4 = 19", &mut dispatch).expect("算式直通");
    println!(
        "3*(x - 2) + 4 = 19 → {}（后端调用计数={}，token 消耗=0）",
        hit.output,
        backend.calls()
    );

    // ③ 后置委派：模型只转写参数，确定性工具负责计算
    let records = parse_friction_lines("[calc] error: 2*x + 3 = 11 解不出来");
    let mut ingestor = FrictionIngestor::open(root).expect("打开摄入器");
    let snapshot: WorkspaceSnapshot = ingestor
        .record_friction(&records[0], 1024)
        .expect("编译快照");
    let mut step = ReasoningStep::open(
        root.join("trace.jsonl"),
        AbortHandle::new(),
        BudgetGuard::new(BudgetLimits::default()),
    )
    .expect("打开编排器");
    let report = step.run(&snapshot, &backend).expect("闭环执行");
    let response = report.response.expect("Accepted 响应");
    let mut sink = TraceSink::open(root.join("dispatch-trace.jsonl"), "dispatch").expect("留痕");
    let outcome = dispatch_from_proposal(&response.proposal, &mut dispatch, Some(&mut sink));
    println!("\n—— ③ 后置委派（Accepted → tool_call 执行 + 留痕）——");
    println!(
        "模型转写: kind={} target={:?} detail={:?}",
        response.proposal.suggested_action.kind,
        response.proposal.suggested_action.target,
        response.proposal.suggested_action.detail
    );
    let result = outcome.result.expect("已执行");
    println!(
        "{:?}: {}（duration={}ms, sha256={}…）",
        outcome.status,
        result.output,
        result.duration_ms,
        &result.observed_sha256[..12]
    );
    assert_eq!(outcome.status, DispatchStatus::Executed);
    assert_eq!(backend.calls(), 1, "委派执行阶段不再调用后端");

    // ④ fail-closed：未登记工具显式拒绝 + 留痕，绝不编造
    let ghost = CandidateProposal {
        proposal_summary: "调用一个不存在的量子求解器".into(),
        premise_ids: vec![],
        missing_slots: vec![],
        confidence: Confidence::Low,
        suggested_action: SuggestedAction {
            kind: "tool_call".into(),
            target: Some("tool.quantum.solve".into()),
            detail: None,
        },
    };
    let outcome = dispatch_from_proposal(&ghost, &mut dispatch, Some(&mut sink));
    println!("\n—— ④ 未登记工具 fail-closed ——");
    println!(
        "{:?}: {}（结果={:?}）",
        outcome.status,
        outcome.reject_reason.expect("显式拒绝理由"),
        outcome.result
    );

    // 另证：显式 args 走 handler 的精度口径
    let r = dispatch.call(&ToolCallRequest {
        tool_id: "tool.time.diff".into(),
        args: json!({
            "from": "2024-02-28T00:00:00+00:00",
            "to": "2024-03-01T12:30:00+00:00"
        }),
    });
    println!("\n跨闰月时间差: {}", r.output);
    println!(
        "留痕文件: {} / {}",
        root.join("trace.jsonl").display(),
        root.join("dispatch-trace.jsonl").display()
    );
}
