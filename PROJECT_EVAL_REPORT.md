# PROJECT_EVAL_REPORT · 年轮（dendro）技术与架构盘点

> 盘点日期：2026-12-21｜方式：只读审查全部源码 + 文档，`cargo test --workspace` 实测（debug）
> 代码基线：commit `0672964`（另有未提交改动：`docs/05-决策记录.md` 修改、`docs/handoff/` 未跟踪）
> 本报告不修改任何业务代码；所有结论均附文件路径 / 符号名 / 实测数字。

---

## 1. 项目概览与目录结构

**一句话概括**：年轮是一个「住在模型之外的大脑」——用确定性契约与存储层管理可自我进化的能力库（输入：trace 事件与变更提案；输出：版本化、可回滚、可审计的能力 / 事实 / 决策对象），当前形态为 **Rust workspace 两个纯库 crate（无二进制、无守护进程、无任何 LLM 调用）**，只能通过 `cargo test` 或作为依赖库运行。

```
dendro/
├── Cargo.toml                    # workspace，仅 2 个成员；rust-version 1.85
├── AGENTS.md                     # 工程规约：契约先行、不改引擎、push 前须问
├── README.md                     # 仍写「方案阶段，尚未开工」（已过时，见 §6-C5）
├── docs/                         # 9 份中文设计文档 + handoff 快照（未跟踪）
├── crates/
│   ├── dendro-proto/             # 契约层：src ~3,020 行 + tests/contract.rs 1,181 行
│   │   └── src/{lib,common,capability,channel,proposal,permission,
│   │            objects,trace,benchmark}.rs
│   └── dendro-store/             # 存储层：src ~1,527 行 + tests/acceptance.rs 988 行
│       └── src/{lib,error,trace_store,capability_store,proposal_store,
│                benchmark_store,fact_store,decision_store,self_model_store,
│                compute_profile_store}.rs
└── spikes/                       # M0 通道实测（已验收，不在 workspace members 内）
    ├── m0-atspi/src/main.rs      # AT-SPI 语义动作客户端（429 行）
    ├── m0-uinput/src/main.rs     # uinput 绝对指针 / 键盘注入（328 行）
    ├── m0-layer/src/main.rs      # wlr-layer-shell 叠加层（518 行）
    ├── m0-portal/probe.py        # xdg-desktop-portal 行为探测（Python 脚本）
    └── */out/*.jsonl             # 原始实测输出（portal 15 份等，证据留存）
```

**文档清单**（`docs/`，全部中文，构成项目的「宪法 + 契约 + 决策」真源）：

| 文档 | 角色 | 状态 |
|---|---|---|
| 00-方案总览.md | v3 定位：外置大脑、三个不变量、五类对象、K/A/M/U 分档、七步落地 | 现行（§10 对代码状态的描述已过时） |
| 01-进化引擎设计.md | 变异算子、门禁、bandit | v3 已同步 |
| 02-宪法与八原则.md | L0 条款（A1–A13），仅人类可修订 | v2 |
| 03-契约规范.md | 五类对象 + 通道 + 提案 + 权限的字段级契约 | v2，与代码一致 |
| 04-Trace与指标规范.md | 28 事件、16 指标、评估 v2 硬约束 | v2，与代码一致 |
| 05-决策记录.md | 全部拍板参数（J 组、L 组等） | 有未提交修改 |
| 06-开发指南.md | 11 crate 规划 + 七步验收标准（数字化） | v2 |
| 07-术语表.md | 术语单一来源 | v3 |
| 08-实测记录.md | S1–S4 / M0 / M1 实测证据与数字 | v4 |

**依赖面极小**：`serde / serde_json / chrono / sha2 / thiserror`（三个 `Cargo.toml`），**无任何 HTTP 客户端、模型 SDK 或异步运行时**。spike 依赖（zbus / atspi / smithay-client-toolkit 等）独立于 workspace。

**项目当前所处位置**（git 历史 + docs/06 里程碑口径）：

| 里程碑 | 内容 | 状态 | 证据 |
|---|---|---|---|
| M0 spike | 四条 GUI/输入通道实测（AT-SPI / uinput / portal / layer-shell） | **已验收**（2026-12-12） | docs/08 §9，`spikes/*/out/*.jsonl` |
| M1 底座 | 契约类型 + 校验 + trace / 能力 / 提案 / 基准存储 | **已验收**，且已升级到 v3（五类对象 + 28 事件） | docs/08 §10，commit `4975145` / `0672964`，48 测试全绿 |
| v3 七步 ①–⑦ | 内核四原语 → Fact 探针 → SelfModel 三通道 → 能力资产改造 → 评估 v2 → 睡眠整合 → 多后端路由 | **未开工**（①② 的契约与存储已在 M1 提前落地，执行体缺失） | docs/06 §2.2 对照 crates/ 现状 |
| M2–M7 / R 轨道 | GUI 通道、能力库运转、评估、元学习、治理、复盘 | 未开工（并行轨道，不阻塞七步） | docs/06 §2.3 |

## 2. 模块职责与主控调用链

### 2.1 模块表

| 模块 / 文件 | 职责 | 关键入口 | 调用 LLM / 外部模型？ |
|---|---|---|---|
| `dendro-proto/src/capability.rs` | 能力契约：`AssetClass` 三档（确定性 API > 声明式 playbook > 文本说明书）、7 态生命周期、内容哈希 | `Capability::validate()`（:240）、`content_hash()`（:224） | 否 |
| `dendro-proto/src/objects.rs` | v3 五类对象中四类：`Fact` / `SelfModel` / `ComputeProfile` / `DecisionRecord` + 容量三件套 | `Fact::assertion_hash()`（:99）、`DecisionRecord::validate()`（:541）、`CapacityTrio::should_retire()`（:671） | 否 |
| `dendro-proto/src/proposal.rs` | 提案契约：A/M/U 生效档、12 个变异算子（`Operator`）、生命周期状态机 | `Proposal::validate()`（:309）、`ProposalStatus::can_transition()`（:266） | 否 |
| `dendro-proto/src/trace.rs` | 28 种 trace 事件（`ALL_EVENT_TAGS: [&str; 28]`，:626）+ 查询 DSL | `TraceEvent::validate()`（:683）、`TraceQuery::matches()`（:835） | 否 |
| `dendro-proto/src/permission.rs` | 权限契约：T0–T3 档位、Grant/Deny/Quota、sudo 策略（默认 Never） | `PermissionFile::decide()`（:172） | 否 |
| `dendro-proto/src/channel.rs` | 通道契约：sense/act/both、14 种动作类型、R≥2 必须可验证 | `ChannelContract::validate()`（:98） | 否 |
| `dendro-proto/src/benchmark.rs` | 三分割基准集（select / holdout / canary）+ fixture 三要素 | `BenchmarkSet::gate_ready()`（:140）、`holdout_ready()`（:133） | 否 |
| `dendro-proto/src/common.rs` | 校验基础设施：id 格式、sha256、凭据标记扫描、Risk/Cost/Budget | `find_forbidden_markers()`（:133）、`scan_text()`（:173） | 否 |
| `dendro-store/src/trace_store.rs` | append-only JSONL trace，event_id 去重 | `TraceStore::append()`（:70）、`query()`（:94） | 否 |
| `dendro-store/src/capability_store.rs` | 能力库：哈希版本目录 + current 指针 + 审计 + Gate0 + 容量 | `put()`（:65）、`rollback()`（:204）、`gate0()`（:108） | 否 |
| `dendro-store/src/fact_store.rs` | 事实库：propose–probe–commit、NOOP 只刷 last_verified | `put()`（:73）、`verify()`（:159）、`confirm_by_human()`（:145） | 否 |
| `dendro-store/src/proposal_store.rs` | 提案库：JSONL 日志回放 + 状态迁移 + 待批队列上限 | `put()`（:136）、`transition()`（:170） | 否 |
| `dendro-store/src/{decision,self_model,compute_profile,benchmark}_store.rs` | 决策 / 自我模型 / 算力档位 / 基准集落盘 | 各 `put()` / `save()` | 否 |
| `spikes/m0-*` | 一次性通道实测二进制，产出 docs/08 §9 的数据 | 各自 `main.rs` / `probe.py` | 否 |

### 2.2 单次典型执行链路（当前代码里真实存在的）

以「写入一条能力」为例，每一步都是确定性判定：

1. 调用方构造 `Capability`，调 `CapabilityStore::put()`（capability_store.rs:65）。
2. 契约校验 `cap.validate()`：kebab-case id、`asset_class` 必填且 text_guide 不得 active、deterministic_api 不得含 `model_in_loop` 步骤、R3 不得 active、active 必须有后置校验 + 可判定 verification、非根能力必须带派生算子与来源 trace、全部文本字段过凭据标记扫描（capability.rs:240-350）。任一违例 → `StoreError::Invalid` 拒写。
3. 同哈希幂等检查：`versions/<hash>.json` 已存在 → 返回 `Duplicate`，不重写（capability_store.rs:72-74）。
4. 容量检查：进入 active/shadow 且 `capacity_used() >= 40` → `StoreError::Capacity` 拒写（capability_store.rs:75-85）。
5. `gate0()`：遍历其它 active 能力，「同意图 + 同效果」即 `StoreError::Conflict` 拒绝（capability_store.rs:108-131）。
6. 落盘三件套：写 `versions/<hash>.json`、改 `current` 指针、`audit.jsonl` 追加一条 put 记录（capability_store.rs:88-104）。

提案链路同理：`ProposalStore::put()` 校验（证据 trace 非空、holdout 非空、三分割无泄漏、A/M 层必须人类批准、M 层整环重跑 ≥2、必须有回滚点）→ 日志追加 → `transition()` 按状态机推进（draft→validated→approved→applied→promoted/rolled_back，任意点可 rejected），非法迁移拒绝（proposal_store.rs:170-182）。

**谁是主控：100% 确定性代码主控。** 全仓库没有一处 LLM / 模型调用，也没有运行时循环（无 main、无 daemon、无 planner、无调度）。设计上模型被限定为「可替换的算力核心」，只在两处出场：生成假设 / 提案、执行任务（docs/00 §2）；门禁、预算、权限、风险分级、评估口径全部是确定性规则与数据，模型不得参与判定、不得自降风险等级（docs/00 §0 不变量 2）。当前实现进度 = 这套「判据 + 记忆」的契约与存储底座——整条链路里**离 LLM 最远的那一段先落地了**。

## 3. 数据、记忆与状态管理

### 3.1 核心数据结构（Schema）

| 对象 | 定义处 | 版本化方式 | 持久化形态 |
|---|---|---|---|
| `Capability`（能力） | capability.rs:185-220 | 内容哈希（不含 version/status/stats，capability.rs:223-232） | `<root>/<id>/versions/<hash>.json` + `current` 指针 + `audit.jsonl` |
| `Fact`（事实） | objects.rs:76-93 | 断言哈希（subject+predicate+value+probe，objects.rs:99-112） | 同上布局；状态机 proposed→verified→stale→retired |
| `Proposal`（提案） | proposal.rs:281-300 | 全量内容哈希 | `proposals.jsonl` 日志回放（put / transition 两种记录，proposal_store.rs:40-53） |
| `DecisionRecord`（决策） | objects.rs:526-538 | 不可变，`decision_id` 幂等去重 | `decisions.jsonl` append-only，永久保留、不随 trace 90 天归档（decision_store.rs:1-4） |
| `SelfModel`（自我模型） | objects.rs:237-245 | 同 window 可复算校验 | JSONL；同 window 内容不一致直接判冲突（self_model_store.rs:83-87） |
| `ComputeProfile`（算力档位） | objects.rs:377-391 | 当前态覆盖 + 审计留痕 | `<root>/<id>.json` + `audit.jsonl`（compute_profile_store.rs:1-3） |
| `TraceEvent`（28 种） | trace.rs:500-556 | schema_version 门控（v2 新事件要求 ≥2，trace.rs:683 起） | 单一 JSONL，`event_id` 去重跨重开存活（trace_store.rs:63 / 78-80） |
| `BenchmarkSet`（基准集） | benchmark.rs:65-73 | — | 每集一个 JSON，临时文件 + rename 原子落盘（benchmark_store.rs:58-60） |
| `PermissionFile`（权限） | permission.rs:119-132 | 带 version 字段 | 规划落 `~/.config/dendro/permissions.yaml`，人类维护、不进仓库、系统只读（docs/06:37） |

### 3.2 「原始观测」与「稳定结论」的区分：契约级明确存在

- **原始观测** = trace：事件级 append-only JSONL（task.* / step.* / fact.* / proposal / gate.checked / unattended.* / injection.attempt 等 28 种）。
- **稳定语义结论** = `Fact`：必须走 propose–probe–commit——新断言只能以 `proposed` 入库（fact_store.rs:111-116），探针通过后 `verify` 转 `verified`；探针结果与断言不一致 → `mark_stale`，依赖方不得再当前提（objects.rs:119-122）。
- **派生视图** = `SelfModel`：只写 derived、不回写源对象（self_model_store.rs:1）；同 window + 同 trace 必须逐字节同结果，不一致即 `StoreError::Conflict`（self_model_store.rs:75-87）。
- 写入纪律贯穿全部对象：增量条目 + 稳定 id、禁止整块重写、内容未变 NOOP 只刷 `last_verified`（objects.rs:1-4，fact_store.rs:90-107）。

### 3.3 版本管理 / 依赖溯源 / 回滚：三者都有

- **溯源**：`Lineage { parents, derived_by, source_traces, created_at }`（capability.rs:139-154），非根能力必须声明派生算子与来源 trace，否则校验违例（capability.rs:312-325）；`FactLineage` 带 task_id / step_id（objects.rs:67-73）；`DecisionRecord.evidence` 强制带 trace id 或统计快照（objects.rs:567-572）。
- **回滚**：`CapabilityStore::rollback()` 只改 `current` 指针 + 写审计，不产生新版本（capability_store.rs:204-225）；每条 DecisionRecord 强制携带 `RollbackPoint { ref, version, how }`，缺任一字段即违例（objects.rs:558-566）。
- **审计**：每个 store 各自维护 `audit.jsonl` / 日志回放，操作类型（put / status / rollback / verify / stale / retire / confirm / probe）全部留痕。

## 4. 校验、不确定性与异常处理

### 4.1 确定性硬规则校验（本仓库的主体内容）

| 机制 | 证据 |
|---|---|
| 每个契约对象都有 `validate() -> Vec<Violation>`，存储层写入前强制执行，空集合才放行 | capability.rs:240、objects.rs:124/252/399/541、proposal.rs:309、各 store `put()` 首行 |
| Gate0 冲突检测：同意图 + 同效果的 active 能力拒绝入库 | capability_store.rs:108-131 |
| 提案生命周期状态机，非法迁移拒绝（含「promoted 后不得再 rejected」） | proposal.rs:266-277 + proposal_store.rs:176-182 |
| 生效档硬规则：A 层仅人类批准、M 层逐提案人类确认、`tier=K` 反序列化即拒（「生成即违宪」） | objects.rs:574-586、proposal.rs:337-345 / 116-118 |
| 五道门（违宪 / 静态 / 回放 / 统计 / 风险）：`applied` 决策必须五门全记录且全通过，且记录变更前后版本 | objects.rs:462-496 / 593-611 |
| 违宪检查是第一道门，任何决策必须留结果 | objects.rs:587-592 |
| 基准集三分割泄漏检测（select / holdout / canary 两两互斥）+ fixture 三要素 + stale fixture 阻断门禁 | benchmark.rs:98-129 / 140-151 + proposal.rs:383-400 |
| 凭据标记扫描：12 个 marker（password / secret / bearer / -----begin 等）命中即违例 | common.rs:133-154，被 capability / fact / self_model 全部文本字段调用 |
| 权限判定：deny 优先 → 未过期 grant → 否则 `Ask`（交人类）；无人值守授权必须带额度 | permission.rs:172-186 / 147-152 |
| 不可信输入闸门：`source=external` 一律 `untrusted`；untrusted 不得直接 verified，须 `confirm_by_human` 转写为 human 来源 | objects.rs:157-171 + fact_store.rs:145-156 |
| 通道风险规则：risk ≥ R2 的通道必须显式声明可验证 | channel.rs:115-121 |
| 弱后端禁发元层提案：`can_propose_meta()` 仅 strong 档为真 | objects.rs:394-397 |
| trace 注入防护：`injection.attempt` 事件带哈希强制（测试 `trace_injection_hash_enforced`） | trace.rs + contract.rs |

### 4.2 面对缺失 / 低置信 / 噪声 / 异常的姿态：拦截 + 显式标注，不硬跑

- **样本不足**：必须显式标 `insufficient`，零样本不标即校验违例（objects.rs:282-287 / 316-321）；`SelfModel` 契约测试 `self_model_marks_insufficient_samples` 覆盖。
- **阈值未标定**：τ 为 `None` 时 `should_retire` 一律返回 false——宁可不动也不误退役（objects.rs:670-676）。
- **低置信 / 不可验证**：active 能力必须有可判定 verification（`is_judgeable()` 排除空 / none / unverifiable，capability.rs:102-107 / 305-310）；`Confidence` 三档进 `ExpectedGain`，不可量化必须给理由（proposal.rs:323-336）。
- **预算 / 证据不足**：→ `pending`，不得为达标超预算或降口径（docs/00 §6）。
- **异常面统一**：`StoreError` 七种变体（Io / Json / Invalid / NotFound / Conflict / Capacity / IllegalTransition），`Invalid` 携带逐字段违例文本（error.rs:5-34）——所有失败都是「拒绝 + 说明」，无静默吞错。
- **缺口**：无预测误差计算、无在线冲突 / 异常检测的执行体。`Corruption`（契约与结果不一致）只是数据结构（objects.rs:229-234），产生它的运行时（探针执行、verify 失败归因、依赖传播）尚不存在。

## 5. 测试覆盖与现有实测指标

### 5.1 本次实测（2026-12-21，`cargo test --workspace`，debug 模式）

| 测试套 | 数量 | 结果 |
|---|---|---|
| `dendro-proto/tests/contract.rs` | **32** | 32 passed / 0 failed |
| `dendro-store/tests/acceptance.rs` | **16** | 16 passed / 0 failed |
| 单元测试（src 内）与 doc-test | 0 | 均空 |
| **合计** | **48** | **通过率 100%**，全套耗时 ~0.14 s |

覆盖点按主题分组：

- **能力**：版本化与回滚、Gate0 冲突拒绝、容量上限 40 强制、内容哈希只随内容变（不随 status）、R3 永不 active、active 必须有后置校验、asset_class 规则、凭据字段拒绝、非根谱系必填。
- **事实**：断言变更换版本 + 禁止覆盖、NOOP 只刷 last_verified 不产新版本、状态机全路径 + 审计、untrusted 须人工确认。
- **提案 / 决策**：生命周期 + 队列上限 5、split 泄漏拒绝、tier 审批规则（含 v1 layer 兼容）、证据与预期收益规则、DecisionRecord append-only + 幂等 + 档位/门不变量。
- **trace**：28 事件全量 roundtrip + validate、v2 事件 schema 门控、v1 JSON 向后兼容、去重跨重开存活、注入哈希强制、task 类事件必须带 task_id、自进化与无人值守事件可记录。
- **基准 / 算力 / 自我模型**：三分割 roundtrip + 泄漏拒绝 + 原子落盘、gate_ready 被 stale fixture 阻断、ComputeProfile 探针刷新 + 审计 + 仅 strong 可发 M 层、SelfModel 同 window 可复算。
- **性能验收**：`trace_1000_appends_and_queries_under_50ms_release`（1000 append + 全量查询，阈值 50 ms）——本次在 debug 下通过；文档记录的 release 数字见下。

### 5.2 已记录的关键指标（`docs/08-实测记录.md`，非本次复跑）

| 指标 | 数值 | 出处 |
|---|---|---|
| 1000 条 trace 写入 + 全量扫描 | **3.49 ms**（release；阈值 50 ms） | 08 §10.1 |
| 过滤查询（channel 过滤 + limit=10）×100 次 | **0.83 ms** | 08 §10.1 |
| AT-SPI 单操作延迟（get_role / do_action / set_text 等 8 项） | **0.06–0.5 ms**，全部带读回校验 | 08 §9.1 |
| portal 非交互截图 | **418 / 427 ms**，零弹框，PNG 3627×1080（2.28 MiB） | 08 §9.3 |
| uinput 绝对指针 | 双屏映射连续、落点精确；须「变化值 + 沉降 ≥0.8 s」 | 08 §9.2 |
| layer-shell 叠加层 | 点击穿透精确命中 (500.04, 699.96)（注入目标 500,700） | 08 §9.4 |
| 宿主会话单次唤醒成本 | **0.4–0.6 credits、4.9–15.1 万 tokens**（两次样本） | 08 §7 |
| 无人值守 cron 执行 | 3.56 s 任务耗时、零弹窗、48,983 tokens / 0.60 credits | 08 §5 |
| 本地 qwen3.5:4b（路线已废止，仅存档） | 81.87 tok/s；thinking 空烧 11,232 tokens / 2m17s | 08 §3 |

### 5.3 未执行 / 未验证项（docs/08 §8、§10.3 自认 + 本次核对）

- release 模式性能本次**未复跑**（沿用文档数字，标注为历史记录）。
- 写入无 `fsync`（仅 flush）：断电级持久性**未验证**。
- trace 全量驻留内存：十万级事件规模的延迟 / 内存**未测**（docs/04 §11 待定项）。
- ScreenCast `restore_token` 的「无人在场静默恢复」**未证实**；EIS socket 已取得但未发送输入事件。
- 会话 credits 与账户扣减口径**未校准**；长时间高频心跳稳定性**未测**；S5（merged 模式）**已决定跳过**。

## 6. 完成度清单

### A. 已闭环且有测试覆盖

1. **契约层全部类型 + 校验**（32 个契约单测）：能力 / 通道 / 提案 / 权限 / 28 事件 / 基准集 / 五类对象，含 v1→v2 兼容（`layer` 别名、v1 事件反序列化）。
2. **存储层 8 个 store**（16 个验收测试）：append-only trace、能力版本化 + 回滚 + Gate0 + 容量、提案日志回放、Fact 状态机、决策 / SelfModel / ComputeProfile / 基准集落盘，全部带审计。
3. **M0 通道四项 spike 实测**：AT-SPI / uinput / portal / layer-shell，原始 JSONL 保留在 `spikes/*/out/`，结论与数字进 docs/08 §9，并已反哺通道契约注记（docs/08 §9.5）。

### B. 半成品 / 未接入主链路

1. **整个运行时不存在**：docs/06:17-25 规划的 dendro-expr / channels / world / planner / evolve / govern / dendrod-input / dendrod-vision / cli 共 9 个 crate 一个都没建；「摩擦→提案→门禁→固化→授权」循环（docs/00 §2）目前只是纸面。
2. **探针只是数据**：`Probe` 仅是 struct（objects.rs:19-26）；`FactStore::verify` 注释明言「调用方负责探针已通过」（fact_store.rs:158）——没有任何代码真正执行探针。
3. **Fact stale → 依赖能力转 suspect 的联动未实现**：这是 docs/06 步骤② 的验收项；代码里 `mark_stale` 只改事实自身状态（fact_store.rs:174-185），无依赖图、无传播。
4. **spike 代码与 workspace 脱钩**：4 个 spike 不在 `Cargo.toml` members 里，通道实测能力未沉淀为任何 `ChannelContract` 实例数据。
5. **SelfModel 无生产者**：store 与校验齐备，但「由 trace 统计派生」的派生器（docs/06 步骤③）不存在；覆盖缺口 / 腐化两条自发现通道无代码。
6. **门禁无执行体**：`Gates` 五道门只是记录结构（objects.rs:462-496），没有产生 GateResult 的评估机器（回放器、统计门、风险门均缺）。

### C. 硬编码 / 占位 / 文档失同步

1. `SEMCONV_VERSION = "dev-unpinned"`——OTel 导出 pin 是显式占位，启用前必须替换（dendro-proto/src/lib.rs:53-54）。
2. `CapacityTrio` 的 τ 与贡献分公式留空「待评估 v2 标定」（objects.rs:626-641）→ `retire_candidates` 现阶段**永远返回空**；且其步骤口径硬编码传 `0`，注释自认「样本口径暂用 stats.runs」（capability_store.rs:257-267）。
3. 魔法数集中且编译期写死：容量 40（objects.rs:13）、待批队列 5（proposal_store.rs:17）、holdout 下限 30 任务 / 300 步（benchmark.rs:133-137）、pass^k 默认 k=3（proposal.rs:205-207）。均有文档出处，但改参数须改代码——与「门禁阈值 / 检索与容量参数属 M 层元参数」的设计（docs/00 §4）相悖，尚未做成数据。
4. `object_id_ok` 与 docs/03 的 kebab-case 口径不一致，代码注释自认「按示例放宽到点分标识」（common.rs:156-166）——契约文档与实现存在已知口径差。
5. **README.md:3 仍写「方案阶段，尚未开工（2026-12-12）」**、**docs/00:159 仍写「代码：仍为 v1 契约（23 事件、无 Fact / DecisionRecord / asset_class / tier）」**——均已被 commit `4975145` / `0672964` 超越（实为 v3、28 事件、五类对象与存储齐备），属文档**反向**失同步。
6. 工作区有未提交内容：`docs/05-决策记录.md` 修改（工具清单接管条目）、`docs/handoff/` 未跟踪（git status）。

## 7. 当前最大瓶颈与风险

**① 工程可维护性：「纸面系统」与代码比例悬殊，文档已现反向漂移。**
仓库 ~10,200 行中约 6,300 行是契约 + 存储 + 测试，其余是设计文档；运行时 0 行。「契约先行」纪律执行得很好（docs/03、04 与代码逐字段对得上），但 README 与 docs/00 对代码状态的描述落后了两个 commit（§6-C5）。风险：下一位开工者（人或代理）会按过时文档误判进度、重复实现已存在的东西。建议把「代码状态」描述改为随提交强制同步，或从测试清单生成。

**② 误差级联风险：容量三件套是空转的，能力库只进不出。**
晋升侧（pass^k、holdout、五道门）契约齐备，退役侧 τ 与贡献分公式未标定 → `retire_candidates` 恒空、腐化口径无执行体。运行时一旦上线开始产能力，40 条安全上限会被单向填满；且宿主工具清单实测 41 条在册 CLI（docs/00 §11 证据锚点），若按 `kind=tool` 直接入库，**第一天就撞上限**，把真正的剧本提案顶回来。文献侧（过早退役 −0.019 vs 关闭注入 +0.002，docs/08 §11）与本机现实共同指向：τ 标定 + 贡献分公式是评估 v2（七步⑤）里最先要补的数字。

**③ 断链风险：校验的「硬」目前全靠调用方自觉。**
存储层能拒绝一切非法写入，但没有任何进程强制产生合法写入——探针不执行、trace 无生产者、DecisionRecord 无写入方、`PermissionFile::decide()` 全仓库无调用点、门禁无评估机器。所有闸门现在是「图书馆门禁」，还没有「城市」。七步主线的 ①②（内核四原语 + Fact 探针，docs/06 §2.2）是把闸门接上执行流的临界路径，也是唯一能证明这套契约在真实数据上可运行的下一步；docs/06 §6 的 Done 定义（3 条真实事实 probed→committed、DecisionRecord 篡改测试拒绝等）应作为第一个硬里程碑。

**④ 延迟 / 算力开销：记忆底座极快，唤醒极贵，且省钱机制悬空。**
本地判据与感知几乎免费（trace 3.49 ms/1000 条、AT-SPI 亚毫秒、截图 ~420 ms）；但每次云端会话唤醒 0.4–0.6 credits、5–15 万 tokens（docs/08 §7），30 分钟心跳 ≈ 20–29 credits/天。设计上「心跳归本地守护、会话只在值得时唤醒」的成本控制（docs/08 §7-3）依赖 `dendrod` 守护进程，而它不存在；本地小模型分诊路线又已废止（docs/08 §3）——成本闸门两头都没落地。另有持久性隐患：trace 全内存 + 无 fsync（docs/08 §10.3），十万级事件后延迟与断电安全会同时成为问题。

**⑤ 与理想「外置大脑」的差距：三个不变量只成立了第一个。**
不变量 1（连续性在记忆里）已由存储层成立——换后端不丢记忆的对象基础齐备；不变量 2（判据不依赖模型）契约成立但无执行体；不变量 3（自我改造可验证可回滚）只有对象级回滚，缺「冻结 holdout + 断网 + 裁判隔离」「相同起点 + 匹配预算 + 整环重跑 ≥2」「pre-commit 组合级冲突检测 + 污染链深度」的评估机器（docs/00 §6 四条硬约束全部待实现；Gate0 现仅做单条 pairwise 同意图检测，非组合级）。模型无关性的接口面（ComputeProfile + 「读结构化上下文 / 产结构化提案」两动作，docs/00 §2）尚无一个真实后端接进来验证过——「可接入任何大模型」目前还是未经实证的设计承诺。

---

### 附：证据速查

- 测试全绿：`cargo test --workspace` → contract 32 passed + acceptance 16 passed（2026-12-21 本机实测，debug）
- 28 事件清单：`crates/dendro-proto/src/trace.rs:626`（`ALL_EVENT_TAGS`）
- 容量上限 40：`crates/dendro-proto/src/objects.rs:13`、`crates/dendro-store/src/capability_store.rs:16`
- K 层提案即拒：`crates/dendro-proto/src/proposal.rs:116-118`
- 五道门与 applied 不变量：`crates/dendro-proto/src/objects.rs:462-496 / 593-611`
- deny 优先权限判定：`crates/dendro-proto/src/permission.rs:172-186`
- 凭据标记扫描：`crates/dendro-proto/src/common.rs:133-154`
- 实测指标汇总：`docs/08-实测记录.md` §5 / §7 / §9 / §10
- 规划与现状的 crate 差距：`docs/06-开发指南.md:8-35`
- 文献证据（已核数字）：`docs/08-实测记录.md` §11
