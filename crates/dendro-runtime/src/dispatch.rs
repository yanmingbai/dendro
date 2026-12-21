//! H.6 声明式工具分发（docs/03 H.6）：`ToolSpec` 注册表 + 三个内置确定性算子。
//!
//! 纪律：路由器零特判——本模块不含任何「按 tool_id 分支」的执行逻辑；
//! 处理器是编译期注册的纯进程函数（严禁 eval 任意 Shell / 任意代码）；
//! 每次 `call` 受 K1 `AbortHandle` 与（可选）K3 `BudgetGuard` 管控。

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use chrono::Datelike;
use dendro_store::ToolRegistry;
use serde_json::{json, Value};

use crate::abort::AbortHandle;
use crate::budget::{BudgetGuard, BudgetUsage};
use crate::probe::sha256_hex;

/// 零 token 直通的语法自证器：输入命中本工具的合法语法才返回参数。
pub type DirectMatcher = fn(&str) -> Option<Value>;
/// 工具处理器：args → 输出文本（Err 为显式失败原因，绝不 panic）。
pub type ToolHandler = fn(&Value) -> Result<String, String>;

#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub tool_id: String,
    pub summary: String,
    pub tags: Vec<String>,
    pub input_hint: String,
    pub deterministic: bool,
    pub direct_matcher: Option<DirectMatcher>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCallRequest {
    pub tool_id: String,
    pub args: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCallResult {
    pub tool_id: String,
    pub ok: bool,
    pub output: String,
    pub duration_ms: u64,
    pub observed_sha256: String,
}

struct RegisteredTool {
    spec: ToolSpec,
    handler: ToolHandler,
}

#[derive(Default)]
pub struct ToolDispatch {
    entries: BTreeMap<String, RegisteredTool>,
    abort: AbortHandle,
    budget: Option<BudgetGuard>,
    executed_calls: u64,
    /// H.6.1：ToolRegistry 的只读 id 快照，仅用于细化拒绝理由，不构成任何执行许可。
    registry_hint: BTreeSet<String>,
}

impl ToolDispatch {
    pub fn new() -> Self {
        Self::default()
    }

    /// 随库内置三个确定性算子（仅作形态验证：增删工具零路由改动）。
    pub fn with_builtins() -> Self {
        let mut d = Self::new();
        d.register(
            ToolSpec {
                tool_id: "tool.math.eval".into(),
                summary: "计算四则算术式并求解一元一次方程".into(),
                tags: ["数学", "计算", "算术", "方程", "math", "calc", "equation"]
                    .map(str::to_string)
                    .to_vec(),
                input_hint: "expr: 四则+括号算式或含单个 x 的等式，如 3*(4+5)、3*(x - 2) + 4 = 19"
                    .into(),
                deterministic: true,
                direct_matcher: Some(match_math),
            },
            math_handler,
        )
        .expect("内置 tool.math.eval 注册失败");
        d.register(
            ToolSpec {
                tool_id: "tool.time.diff".into(),
                summary: "计算两个时刻的时间差并给出两端星期".into(),
                tags: ["时间", "日期", "时间差", "time", "date", "diff"]
                    .map(str::to_string)
                    .to_vec(),
                input_hint: "from/to: RFC3339 或 YYYY-MM-DD；或 input: <起> → <止>".into(),
                deterministic: true,
                direct_matcher: Some(match_time),
            },
            time_diff_handler,
        )
        .expect("内置 tool.time.diff 注册失败");
        d.register(
            ToolSpec {
                tool_id: "tool.text.sha256".into(),
                summary: "对输入文本计算 sha256 十六进制摘要".into(),
                tags: ["哈希", "摘要", "sha256", "hash", "校验"]
                    .map(str::to_string)
                    .to_vec(),
                input_hint: "text: 任意文本；或以 sha256: 前缀直通".into(),
                deterministic: true,
                direct_matcher: Some(match_sha256),
            },
            sha256_handler,
        )
        .expect("内置 tool.text.sha256 注册失败");
        d
    }

    /// 注册工具：拒绝空 id、重复 id（覆盖注册禁止，H.6）。
    pub fn register(&mut self, spec: ToolSpec, handler: ToolHandler) -> Result<(), String> {
        if spec.tool_id.trim().is_empty() {
            return Err("tool_id 不能为空".into());
        }
        if self.entries.contains_key(&spec.tool_id) {
            return Err(format!("工具 {} 已注册，拒绝覆盖", spec.tool_id));
        }
        self.entries
            .insert(spec.tool_id.clone(), RegisteredTool { spec, handler });
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// BTreeMap 有序：遍历与发现结果不依赖注册顺序。
    pub fn specs(&self) -> Vec<&ToolSpec> {
        self.entries.values().map(|e| &e.spec).collect()
    }

    pub fn spec(&self, tool_id: &str) -> Option<&ToolSpec> {
        self.entries.get(tool_id).map(|e| &e.spec)
    }

    pub fn executed_calls(&self) -> u64 {
        self.executed_calls
    }

    pub fn abort_handle(&self) -> AbortHandle {
        self.abort.clone()
    }

    pub fn set_budget(&mut self, guard: BudgetGuard) {
        self.budget = Some(guard);
    }

    /// 载入 G 节静态清单的 id 快照（只读提示），返回快照条数。
    pub fn load_registry_hint(&mut self, registry: &ToolRegistry) -> usize {
        self.registry_hint = registry.ids().into_iter().collect();
        self.registry_hint.len()
    }

    pub fn in_registry_hint(&self, tool_id: &str) -> bool {
        self.registry_hint.contains(tool_id)
    }

    /// 唯一受控执行入口：K1 中止 → K3 记账 → 查表 → handler 执行 + 计时 + sha256。
    pub fn call(&mut self, req: &ToolCallRequest) -> ToolCallResult {
        if let Err(ab) = self.abort.check() {
            return self.fail(
                &req.tool_id,
                &format!("K1 已中止，handler 未执行: {}", ab.reason),
            );
        }
        if self.spec(&req.tool_id).is_none() {
            return self.fail(
                &req.tool_id,
                &format!("未登记工具 {}，fail-closed 拒绝执行", req.tool_id),
            );
        }
        if let Some(g) = self.budget.as_mut() {
            if g.consume(BudgetUsage {
                steps: 1,
                calls: 1,
                ..Default::default()
            })
            .is_err()
            {
                return self.fail(
                    &req.tool_id,
                    "K3 预算触顶，handler 未执行（budget.exceeded）",
                );
            }
        }
        let handler = self.entries[&req.tool_id].handler;
        let started = Instant::now();
        let (ok, output) = match handler(&req.args) {
            Ok(out) => (true, out),
            Err(msg) => (false, format!("工具显式失败: {msg}")),
        };
        let duration_ms = started.elapsed().as_millis() as u64;
        self.executed_calls += 1;
        ToolCallResult {
            tool_id: req.tool_id.clone(),
            ok,
            observed_sha256: sha256_hex(&output),
            output,
            duration_ms,
        }
    }

    fn fail(&self, tool_id: &str, msg: &str) -> ToolCallResult {
        ToolCallResult {
            tool_id: tool_id.to_string(),
            ok: false,
            output: msg.to_string(),
            duration_ms: 0,
            observed_sha256: sha256_hex(msg),
        }
    }
}

/// 从 args 里按候选键名取字符串（各工具在**自己内部**归一参数名，路由器无感）。
pub fn arg_str<'a>(args: &'a Value, keys: &[&str]) -> Result<&'a str, String> {
    if let Some(s) = args.as_str() {
        return Ok(s);
    }
    if let Value::Object(map) = args {
        for k in keys {
            if let Some(s) = map.get(*k).and_then(Value::as_str) {
                return Ok(s);
            }
        }
    }
    Err(format!("缺少字符串参数（候选键名 {}）", keys.join(" / ")))
}

// ---------------------------------------------------------------------------
// tool.math.eval：白名单字符 + 递归下降（a·x + b 线性表示），无 shell、无 eval
// ---------------------------------------------------------------------------

fn math_handler(args: &Value) -> Result<String, String> {
    eval_math(arg_str(args, &["expr", "input", "expression", "text"])?)
}

fn match_math(input: &str) -> Option<Value> {
    let s = input.trim();
    if s.is_empty() || s.chars().count() > 200 {
        return None;
    }
    if !s.chars().all(math_char_ok) || !s.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    // 必须含运算符或未知数，避免把普通数字行误判为算式
    if !s.contains(['+', '-', '*', '/', '=', 'x', 'X']) {
        return None;
    }
    if s.matches('=').count() > 1 {
        return None;
    }
    // 纯日期串（如 2024-01-31）只由合法算式字符组成，须让位给 tool.time.diff
    if chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok() {
        return None;
    }
    Some(json!({ "expr": s }))
}

fn math_char_ok(c: char) -> bool {
    matches!(
        c,
        '0'..='9' | '.' | '+' | '-' | '*' | '/' | '(' | ')' | 'x' | 'X' | '=' | ' '
    )
}

/// 线性表达式 a·x + b（f64 系数）。
#[derive(Clone, Copy)]
struct Lin {
    a: f64,
    b: f64,
}

struct LinParser {
    chars: Vec<char>,
    pos: usize,
}

impl LinParser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn parse_sum(&mut self) -> Result<Lin, String> {
        let mut acc = self.parse_term()?;
        while let Some(c) = self.peek() {
            if c == '+' {
                self.pos += 1;
                let r = self.parse_term()?;
                acc = Lin {
                    a: acc.a + r.a,
                    b: acc.b + r.b,
                };
            } else if c == '-' {
                self.pos += 1;
                let r = self.parse_term()?;
                acc = Lin {
                    a: acc.a - r.a,
                    b: acc.b - r.b,
                };
            } else {
                break;
            }
        }
        Ok(acc)
    }

    fn parse_term(&mut self) -> Result<Lin, String> {
        let mut acc = self.parse_factor()?;
        while let Some(c) = self.peek() {
            if c == '*' {
                self.pos += 1;
                let r = self.parse_factor()?;
                if acc.a.abs() > f64::EPSILON && r.a.abs() > f64::EPSILON {
                    return Err("只允许一元一次：乘法两侧不得同时出现未知数 x".into());
                }
                acc = Lin {
                    a: acc.a * r.b + acc.b * r.a,
                    b: acc.b * r.b,
                };
            } else if c == '/' {
                self.pos += 1;
                let d = self.parse_factor()?;
                if d.a.abs() > f64::EPSILON {
                    return Err("除数不得含未知数 x".into());
                }
                if d.b.abs() < f64::EPSILON {
                    return Err("除以零".into());
                }
                acc = Lin {
                    a: acc.a / d.b,
                    b: acc.b / d.b,
                };
            } else {
                break;
            }
        }
        Ok(acc)
    }

    fn parse_factor(&mut self) -> Result<Lin, String> {
        if self.eat('-') {
            let v = self.parse_factor()?;
            return Ok(Lin { a: -v.a, b: -v.b });
        }
        if self.eat('+') {
            return self.parse_factor();
        }
        match self.peek() {
            Some('(') => {
                self.pos += 1;
                let inner = self.parse_sum()?;
                if !self.eat(')') {
                    return Err("括号不配对".into());
                }
                Ok(inner)
            }
            Some('x') | Some('X') => {
                self.pos += 1;
                Ok(Lin { a: 1.0, b: 0.0 })
            }
            Some(c) if c.is_ascii_digit() || c == '.' => self.parse_number(),
            Some(c) => Err(format!("位置 {} 出现无法解析的字符 '{c}'", self.pos)),
            None => Err("表达式不完整（期望数字、x 或括号项）".into()),
        }
    }

    fn parse_number(&mut self) -> Result<Lin, String> {
        let start = self.pos;
        let mut dots = 0;
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                self.pos += 1;
            } else if c == '.' {
                dots += 1;
                if dots > 1 {
                    return Err(format!(
                        "数字 {} 含多个小数点",
                        self.chars[start..=self.pos].iter().collect::<String>()
                    ));
                }
                self.pos += 1;
            } else {
                break;
            }
        }
        let text: String = self.chars[start..self.pos].iter().collect();
        text.parse::<f64>()
            .map(|v| Lin { a: 0.0, b: v })
            .map_err(|_| format!("数字 \"{text}\" 无法解析"))
    }

    fn expect_end(&self) -> Result<(), String> {
        if self.pos == self.chars.len() {
            Ok(())
        } else {
            Err(format!(
                "解析未完成：位置 {} 起有多余内容 \"{}\"（不支持隐式乘法）",
                self.pos,
                self.chars[self.pos..].iter().collect::<String>()
            ))
        }
    }
}

fn eval_math(expr: &str) -> Result<String, String> {
    for c in expr.chars() {
        if !math_char_ok(c) {
            return Err(format!("非法字符 '{c}'：只允许 0-9 . + - * / ( ) x = 空格"));
        }
    }
    let chars: Vec<char> = expr.chars().filter(|c| !c.is_whitespace()).collect();
    if chars.is_empty() {
        return Err("表达式为空".into());
    }
    let eq_count = chars.iter().filter(|c| **c == '=').count();
    if eq_count > 1 {
        return Err("只允许一个等号（一元一次方程）".into());
    }
    let mut p = LinParser { chars, pos: 0 };
    if eq_count == 1 {
        let lhs = p.parse_sum()?;
        if !p.eat('=') {
            return Err("等号位置异常".into());
        }
        let rhs = p.parse_sum()?;
        p.expect_end()?;
        // (lhs.a - rhs.a)·x = rhs.b - lhs.b
        let (a, b) = (lhs.a - rhs.a, rhs.b - lhs.b);
        if a.abs() < f64::EPSILON {
            return if b.abs() < f64::EPSILON {
                Err("无穷多解：等号两侧恒等".into())
            } else {
                Err("无解：未知数系数化简为 0 且常数不等".into())
            };
        }
        let x = b / a;
        if !x.is_finite() {
            return Err("解不是有限数".into());
        }
        Ok(format!("x = {}", fmt_num(x)))
    } else {
        if expr.to_lowercase().contains('x') {
            return Err("含未知数 x 但无 '='，无法求值".into());
        }
        let v = p.parse_sum()?;
        p.expect_end()?;
        if !v.b.is_finite() {
            return Err("结果不是有限数".into());
        }
        Ok(fmt_num(v.b))
    }
}

fn fmt_num(n: f64) -> String {
    if n == 0.0 {
        return "0".into();
    }
    if n.fract() == 0.0 && n.abs() < 1e15 {
        return format!("{}", n as i64);
    }
    format!("{n}")
}

// ---------------------------------------------------------------------------
// tool.time.diff：chrono 确定性时间差
// ---------------------------------------------------------------------------

const ZH_WEEKDAYS: [&str; 7] = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"];

fn time_diff_handler(args: &Value) -> Result<String, String> {
    let (from_s, to_s) = match arg_str(args, &["input", "text", "expr"]) {
        Ok(input) => {
            let sep = ["→", "->", "|"]
                .into_iter()
                .find(|s| input.contains(*s))
                .ok_or("input 需按 `→` / `->` / `|` 分隔两个时刻")?;
            let mut parts = input.splitn(2, sep);
            (
                parts.next().unwrap_or("").trim().to_string(),
                parts.next().unwrap_or("").trim().to_string(),
            )
        }
        Err(_) => (
            arg_str(args, &["from", "start"]).map(str::to_string)?,
            arg_str(args, &["to", "end"]).map(str::to_string)?,
        ),
    };
    let from = parse_time_point(&from_s)?;
    let to = parse_time_point(&to_s)?;
    let delta = to.signed_duration_since(from);
    let backward = delta.num_seconds() < 0;
    let d = delta.abs();
    let zh = |dt: chrono::DateTime<chrono::Utc>| -> String {
        format!(
            "{} {}",
            ZH_WEEKDAYS[dt.weekday().num_days_from_monday() as usize],
            dt.format("%Y-%m-%d %H:%M UTC")
        )
    };
    Ok(format!(
        "{}d {}h {}m（合计 {} 分钟）; {} → {}{}",
        d.num_days(),
        d.num_hours() % 24,
        d.num_minutes() % 60,
        d.num_minutes(),
        zh(from),
        zh(to),
        if backward {
            "（逆向：to 早于 from）"
        } else {
            ""
        }
    ))
}

fn parse_time_point(s: &str) -> Result<chrono::DateTime<chrono::Utc>, String> {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
        return Ok(dt.to_utc());
    }
    if let Ok(day) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return Ok(day.and_hms_opt(0, 0, 0).expect("00:00:00 恒有效").and_utc());
    }
    Err(format!("无法解析时刻 \"{s}\"（需 RFC3339 或 YYYY-MM-DD）"))
}

fn match_time(input: &str) -> Option<Value> {
    let s = input.trim();
    let sep = ["→", "->", "|"].into_iter().find(|t| s.contains(*t))?;
    let (a, b) = s.split_once(sep)?;
    if parse_time_point(a.trim()).is_ok() && parse_time_point(b.trim()).is_ok() {
        Some(json!({ "input": s }))
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// tool.text.sha256
// ---------------------------------------------------------------------------

fn sha256_handler(args: &Value) -> Result<String, String> {
    let text = arg_str(args, &["text", "input", "expr"])?;
    let cut = text.strip_prefix("sha256:").unwrap_or(text).to_string();
    Ok(sha256_hex(&cut))
}

fn match_sha256(input: &str) -> Option<Value> {
    let rest = input.trim().strip_prefix("sha256:")?;
    if rest.is_empty() {
        return None;
    }
    Some(json!({ "text": rest }))
}
