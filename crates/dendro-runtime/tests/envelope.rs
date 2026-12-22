//! 统一输入输出契约（H.9）离线测试：五态序列化、中文摘要硬截断、兜底落盘 + toc、
//! 无信封拦截、read_artifact 三模式与 sha256 不符拦截。

use dendro_runtime::artifact::{build_toc, read_artifact, ReadMode};
use dendro_runtime::envelope::{
    guardrail_response, truncate_chars, wrap_invalid_envelope, EnvelopeLimits, EnvelopeStatus,
    RequestEnvelope, ResponseEnvelope, TaskSpec, DEFAULT_INLINE_THRESHOLD_CHARS,
};
use serde_json::{json, Value};
use tempfile::tempdir;

fn ok_env(request_id: &str, data: Value) -> ResponseEnvelope {
    let mut env = ResponseEnvelope::new(request_id, EnvelopeStatus::Ok, "完成");
    env.data = data;
    env
}

// ---------------------------------------------------------------------------
// 1) 五种 EnvelopeStatus 的序列化 / 反序列化 + 信封 JSON 往返
// ---------------------------------------------------------------------------

#[test]
fn all_five_statuses_roundtrip_through_json() {
    let cases = [
        (EnvelopeStatus::Ok, "ok"),
        (EnvelopeStatus::Error, "error"),
        (EnvelopeStatus::Mismatch, "mismatch"),
        (EnvelopeStatus::Blocked, "blocked"),
        (EnvelopeStatus::Truncated, "truncated"),
    ];
    for (status, wire) in cases {
        let s = serde_json::to_string(&status).unwrap();
        assert_eq!(s, format!("\"{wire}\""));
        let back: EnvelopeStatus = serde_json::from_str(&s).unwrap();
        assert_eq!(back, status);
        assert_eq!(status.as_str(), wire);
    }
    // 完整请求信封往返：limits/trace 缺省时按 fail-closed 默认值补齐
    let req: RequestEnvelope = serde_json::from_value(json!({
        "request_id": "req-1",
        "target": "tool.text.sha256",
        "caller": "run-loop",
        "task": { "intent": "计算摘要" },
    }))
    .unwrap();
    assert_eq!(req.limits.max_summary_chars, 200);
    assert_eq!(
        req.limits.inline_threshold_chars,
        DEFAULT_INLINE_THRESHOLD_CHARS
    );
    assert!(!req.limits.allow_side_effects, "缺省必须 fail-closed");
    assert_eq!(req.task.params, Value::Null);
    assert_eq!(req.trace.parent_id, None);
    let wire = serde_json::to_value(&req).unwrap();
    let back: RequestEnvelope = serde_json::from_value(wire).unwrap();
    assert_eq!(back, req);
    // TaskSpec 默认实现
    assert_eq!(TaskSpec::default().intent, "");
}

// ---------------------------------------------------------------------------
// 2) 中文多字节摘要硬截断：不 panic、不切坏 UTF-8、不超限
// ---------------------------------------------------------------------------

#[test]
fn summary_truncation_is_char_safe_for_cjk() {
    let text = "年轮是一个自进化的外部大脑系统"; // 15 个 CJK 字符 = 45 字节
    assert_eq!(truncate_chars(text, 100), text, "未超限原样返回");
    let cut = truncate_chars(text, 10);
    assert_eq!(cut.chars().count(), 10, "硬上限按字符计");
    assert!(cut.ends_with('…'));
    assert_eq!(
        cut.chars().take(9).collect::<String>(),
        "年轮是一个自进化的"
    );
    assert_eq!(truncate_chars(text, 0), "");
    assert_eq!(truncate_chars(text, 1), "…");
    // 混合 emoji（4 字节字符）同样安全
    let mixed = "abc🌲年轮🌲def";
    let cut2 = truncate_chars(mixed, 6);
    assert_eq!(cut2.chars().count(), 6);
    assert!(String::from_utf8(cut2.into_bytes()).is_ok());
    // 护栏路径：超长 summary 过 guardrail 后被截到 max_summary_chars
    let dir = tempdir().unwrap();
    let mut env = ResponseEnvelope::new("req-cjk", EnvelopeStatus::Ok, &"长".repeat(500));
    let limits = EnvelopeLimits {
        max_summary_chars: 20,
        ..EnvelopeLimits::default()
    };
    guardrail_response(&mut env, &limits, dir.path()).unwrap();
    assert_eq!(env.summary.chars().count(), 20);
}

// ---------------------------------------------------------------------------
// 3) 超过 inline_threshold_chars 的强制落盘 + Markdown toc 提取
// ---------------------------------------------------------------------------

#[test]
fn oversize_data_is_spilled_to_artifact_with_toc() {
    let dir = tempdir().unwrap();
    let art_dir = dir.path().join("artifacts");
    let mut doc = String::from("# 总览\n\n年轮系统的第一节内容。\n\n## 契约\n\n");
    for i in 0..60 {
        doc.push_str(&format!("第 {i} 行：契约条款正文填充，确保超过阈值。\n"));
    }
    doc.push_str("# 附录\n\n结尾。\n");
    assert!(doc.chars().count() > DEFAULT_INLINE_THRESHOLD_CHARS);

    let mut env = ok_env("req-spill", Value::String(doc.clone()));
    let spilled = guardrail_response(&mut env, &EnvelopeLimits::default(), &art_dir).unwrap();
    assert!(spilled, "超阈值且无 artifacts 必须落盘");

    // data 改写为 { inline: false, toc, chars, sha256 }
    assert_eq!(env.data["inline"], json!(false));
    assert_eq!(
        env.data["chars"].as_u64().unwrap(),
        doc.chars().count() as u64
    );
    let toc: Vec<dendro_runtime::TocEntry> =
        serde_json::from_value(env.data["toc"].clone()).unwrap();
    assert_eq!(toc.len(), 3, "三个 # 标题");
    assert_eq!(toc[0].section, "总览");
    assert_eq!(toc[0].lines[0], 1);
    assert_eq!(toc[1].section, "契约");
    assert_eq!(toc[2].section, "附录");
    assert_eq!(toc[2].lines[1], doc.lines().count(), "末节到文件尾");
    assert!(toc[0].chars > 0);

    // ArtifactRef 元数据可复算：文件真实存在、sha256 一致、mime=markdown
    assert_eq!(env.artifacts.len(), 1);
    let a = &env.artifacts[0];
    assert_eq!(a.mime, "text/markdown");
    assert_eq!(a.char_count, doc.chars().count());
    assert_eq!(a.line_count, doc.lines().count());
    let on_disk = std::fs::read_to_string(&a.path).unwrap();
    assert_eq!(on_disk, doc);
    assert_eq!(a.sha256, dendro_runtime::probe::sha256_hex(&doc));
    assert!(a.path.contains(".md"), "{}", a.path);

    // 幂等护栏：已有 artifacts → 不再重复落盘；未超阈值 → 不动
    let mut env2 = ok_env("req-small", json!({"k": "v"}));
    assert!(!guardrail_response(&mut env2, &EnvelopeLimits::default(), &art_dir).unwrap());
    assert_eq!(env2.data, json!({"k": "v"}));
    assert!(env2.artifacts.is_empty());
}

// ---------------------------------------------------------------------------
// 4) 无信封拦截：wrap_invalid_envelope → mismatch + INVALID_ENVELOPE
// ---------------------------------------------------------------------------

#[test]
fn invalid_envelope_is_wrapped_as_mismatch_and_spilled() {
    let dir = tempdir().unwrap();
    let raw = "这不是 JSON，是一段裸文本。\n".repeat(80); // 远超 500 字符
    let env = wrap_invalid_envelope("req-bad", &raw, Some(dir.path()));
    assert_eq!(env.status, EnvelopeStatus::Mismatch);
    assert_eq!(env.meta.error_code.as_deref(), Some("INVALID_ENVELOPE"));
    assert!(!env.meta.retryable);
    assert_eq!(env.summary.chars().count(), 200, "摘要硬截断");
    assert_eq!(env.data["inline"], json!(false));
    assert_eq!(env.artifacts.len(), 1, "超长原文必须落盘，不污染上下文");
    let on_disk = std::fs::read_to_string(&env.artifacts[0].path).unwrap();
    assert_eq!(on_disk, raw);
    // data 里绝不整段回填原文
    assert!(!env
        .data
        .to_string()
        .contains("这不是 JSON，是一段裸文本。\\n这不是"));

    // 短原文：不落盘，mismatch 语义不变
    let short = wrap_invalid_envelope("req-short", "oops", None);
    assert_eq!(short.status, EnvelopeStatus::Mismatch);
    assert_eq!(short.meta.error_code.as_deref(), Some("INVALID_ENVELOPE"));
    assert!(short.artifacts.is_empty());
    assert_eq!(short.data["raw"], json!("oops"));
}

// ---------------------------------------------------------------------------
// 5) read_artifact：lines / section / grep 三模式 + sha256 不符拦截
// ---------------------------------------------------------------------------

fn sample_doc() -> String {
    let mut doc = String::from("# 契约规范\n\n第一节的正文。\n\n## 附录 A\n\n附录内容甲。\n附录内容乙。\n\n## 附录 B\n\nbeta 行。\n");
    for i in 0..30 {
        doc.push_str(&format!("填充行 {i}\n"));
    }
    doc
}

#[test]
fn read_artifact_lines_section_grep_and_sha_guard() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("doc.md");
    let doc = sample_doc();
    std::fs::write(&path, &doc).unwrap();
    let sha = dendro_runtime::probe::sha256_hex(&doc);
    let total = doc.lines().count();

    // (a) lines：1-based 闭区间
    let env = read_artifact("req-l", &path, &ReadMode::Lines(1, 3), 4000, None);
    assert_eq!(env.status, EnvelopeStatus::Ok);
    assert_eq!(env.data["mode"], json!("lines"));
    assert_eq!(env.data["range"], json!([1, 3]));
    assert_eq!(env.data["has_more"], json!(false));
    assert_eq!(
        env.data["content"].as_str().unwrap(),
        "# 契约规范\n\n第一节的正文。"
    );
    assert_eq!(env.data["total_lines"].as_u64().unwrap(), total as u64);
    // 越界 end 自动收敛到文件尾，不报错
    let env = read_artifact("req-l2", &path, &ReadMode::Lines(1, 9999), usize::MAX, None);
    assert_eq!(env.data["range"], json!([1, total]));
    // 非法区间 → mismatch（不是 error）
    let env = read_artifact("req-l3", &path, &ReadMode::Lines(5, 2), 100, None);
    assert_eq!(env.status, EnvelopeStatus::Mismatch);
    assert_eq!(env.meta.error_code.as_deref(), Some("INVALID_RANGE"));

    // (b) section：按 toc id 读整节
    let toc = build_toc(&doc);
    assert_eq!(
        toc.iter().map(|e| e.section.as_str()).collect::<Vec<_>>(),
        ["契约规范", "附录 A", "附录 B"]
    );
    let id_a = &toc[1].id;
    let env = read_artifact("req-s", &path, &ReadMode::Section(id_a.clone()), 4000, None);
    assert_eq!(env.status, EnvelopeStatus::Ok);
    assert_eq!(env.data["mode"], json!("section"));
    let content = env.data["content"].as_str().unwrap();
    assert!(content.starts_with("## 附录 A"), "{content}");
    assert!(content.contains("附录内容乙。"));
    assert!(!content.contains("beta 行"), "不得越节取到附录 B");
    assert_eq!(
        env.data["range"].as_array().unwrap()[0].as_u64().unwrap(),
        toc[1].lines[0] as u64
    );
    // 未知节 id → mismatch + 可用 id 清单
    let env = read_artifact(
        "req-s2",
        &path,
        &ReadMode::Section("no-such".into()),
        100,
        None,
    );
    assert_eq!(env.status, EnvelopeStatus::Mismatch);
    assert_eq!(env.meta.error_code.as_deref(), Some("SECTION_NOT_FOUND"));
    assert!(env.data["available_ids"].as_array().unwrap().len() == 3);

    // (c) grep：命中行带原始行号
    let env = read_artifact(
        "req-g",
        &path,
        &ReadMode::Grep("附录内容".into()),
        4000,
        None,
    );
    assert_eq!(env.status, EnvelopeStatus::Ok);
    assert_eq!(env.data["mode"], json!("grep"));
    let content = env.data["content"].as_str().unwrap();
    assert_eq!(content.lines().count(), 2);
    assert!(
        content.lines().all(|l| l.contains(": 附录内容")),
        "{content}"
    );
    // 无命中 → Ok + 空内容（不是错误）
    let env = read_artifact(
        "req-g2",
        &path,
        &ReadMode::Grep("不存在的词".into()),
        100,
        None,
    );
    assert_eq!(env.status, EnvelopeStatus::Ok);
    assert_eq!(env.data["content"], json!(""));
    assert_eq!(env.data["range"], Value::Null);

    // (d) max_chars 硬上限 → truncated + 行级游标可续读
    let env = read_artifact("req-t", &path, &ReadMode::Lines(1, total), 30, None);
    assert_eq!(env.status, EnvelopeStatus::Truncated);
    assert_eq!(env.data["has_more"], json!(true));
    assert!(env.data["content"].as_str().unwrap().chars().count() <= 30);
    let cursor = env.data["next_cursor"]
        .as_str()
        .unwrap()
        .parse::<usize>()
        .unwrap();
    assert!(cursor > 1, "游标指向未读的第一行: {cursor}");
    // 续读不重叠
    let env2 = read_artifact("req-t2", &path, &ReadMode::Lines(cursor, total), 4000, None);
    assert_eq!(
        env2.data["range"].as_array().unwrap()[0].as_u64().unwrap(),
        cursor as u64
    );

    // (e) expected_sha256：匹配放行，不匹配 → mismatch + SHA256_MISMATCH（零内容返回）
    let env = read_artifact("req-ok", &path, &ReadMode::Lines(1, 2), 100, Some(&sha));
    assert_eq!(env.status, EnvelopeStatus::Ok);
    let env = read_artifact(
        "req-bad",
        &path,
        &ReadMode::Lines(1, 2),
        100,
        Some(&"0".repeat(64)),
    );
    assert_eq!(env.status, EnvelopeStatus::Mismatch);
    assert_eq!(env.meta.error_code.as_deref(), Some("SHA256_MISMATCH"));
    assert!(!env.meta.retryable);
    assert_eq!(env.data["actual_sha256"], json!(sha));
    assert!(env.data.get("content").is_none(), "哈希不符不得返回内容");

    // (f) IO 故障 = error（可重试），与 mismatch 严格区分
    let env = read_artifact(
        "req-io",
        &dir.path().join("missing.md"),
        &ReadMode::Lines(1, 1),
        100,
        None,
    );
    assert_eq!(env.status, EnvelopeStatus::Error);
    assert_eq!(env.meta.error_code.as_deref(), Some("IO_ERROR"));
    assert!(env.meta.retryable);

    // (g) meta 恒为只读语义：side_effects=false
    let env = read_artifact("req-ro", &path, &ReadMode::Lines(1, 1), 100, None);
    assert!(!env.meta.side_effects);
    assert_eq!(env.artifacts.len(), 1, "附源文件引用供复算");
    assert_eq!(env.artifacts[0].sha256, sha);
}
