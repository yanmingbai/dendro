# Trace 与指标规范（草案 v2）

> 版本：v2（2026-12-21）｜上一版：v1（2026-12-12）｜配套：[00-方案总览.md](00-方案总览.md)（v3）、[01-进化引擎设计.md](01-进化引擎设计.md)、[03-契约规范.md](03-契约规范.md)（v2）
> trace 是进化的前提：**没有结构化 trace 与能力谱系，归因做不了，进化就只是日志。**
> v2 变更：新增 5 个事件（`fact.proposed` / `fact.probed` / `fact.committed` / `fact.stale` / `decision.recorded`，共 28 个）；腐化口径改为契约与结果不一致（取消按龄均匀软衰减）；指标 #11 口径同步；评估 v2 四项硬约束入 §13；旧条款编号 Cx 改为 02 v2 的 Ax。

## 1. Trace 存储

- 本地 **append-only JSONL**，每事件一行；`event_id` 去重。
- 保留期 90 天，到期压缩归档（已定，见 §11）。
- 建议提供 `qa trace query` 按 task / capability / channel / 时间检索。

## 2. 公共字段

| 字段 | 类型 | 说明 |
|---|---|---|
| `event_id` | string | 全局唯一，用于去重 |
| `ts_wall` | ISO8601 | 墙钟时间 |
| `ts_mono` | int (ms) | 单调时间，用于算耗时 |
| `trace_id` / `task_id` / `session_id` | string | 关联键 |
| `actor` | enum | agent / daemon / human / scheduler |
| `host` | string | 执行主机 |
| `schema_version` | string | 事件 schema 版本。当前 `SCHEMA_VERSION="2"`（v1 事件仍可反序列化，见 `SCHEMA_VERSION_V1="1"`）；**显式版本号校验**：5 个 v2 新增事件要求 `schema_version` 主版本 ≥ 2，否则判违例（05 M11） |
| `semconv_version` | string | 导出层对齐的 OTel semconv 版本（pin 到具体 commit） |
| `trust` | enum | trusted / untrusted；外部来源一律 untrusted |

## 3. 事件类型与字段

| 事件 | 关键字段 |
|---|---|
| `task.start` | intent、source(user / cron / proposal)、priority、budget |
| `task.end` | status(done / partial / failed / aborted)、deliverables[]、user_feedback(accept / correct / redo / abandon / none)、self_assessment、duration_ms、turns、tokens_est |
| `step.plan` | plan_id、引用的能力 id@version、通道选择、理由 |
| `step.act` | step_id、capability id@version、channel id、action、params(脱敏)、state_hash_before / after、status、verify{result, evidence, confidence}、duration_ms、tokens_est、retry |
| `step.observe` | channel、state_hash、element_count、confidence、cost |
| `human.request` / `human.response` | kind(guide / confirm / credential)、prompt、resolution、wait_ms |
| `error` | class、message、**blame**(capability / channel / step / human / env)、loss_est_ms、loss_est_tokens |
| `proposal.*` / `gate.*` / `promote` / `rollback` | 关联 proposal_id 与目标 ref |
| `permission.checked` | action、所需权限（scope / mode）、当前 tier、判定（allow / deny / ask）、命中项（grants / deny） |
| `permission.denied` | 被拒动作、所需权限、当前 tier、越界类型（超档 / 命中 deny / 试图写权限文件）、后续（手动清单 / 叠加层 / 放弃） |
| `friction.detected` | 摩擦类型（缺原语 / 通道不可用 / 定位反复失败 / 手工绕路）、想要的原语或能力、绕路成本（ms / token / 步数）、发生频次、可行实现路径、是否可用现有权限实现（tier 判定）、来源 task_id / step_id |
| `idea.logged` | 想法内容（脱敏）、来源 task_id / step_id、关联 friction（可空） |
| `request.raised` | 请求类型（扩权 / 装依赖 / 建连接 / 请求人类执行 / 追加预算）、内容、理由、证据、预期收益、不满足的代价、优先级、风险等级、队列位置 |
| `consequence.assessed` | 判定链各步结果（risk 声明 / 权限规则 / 影响面探测 / 预演）、结论（auto / approve / denied）、理由、评估耗时 |
| `unattended.start` | until、budget、domains、预授权引用、启动者 |
| `unattended.stop` | 原因（manual / expired / deadman / circuit_breaker / permission_revoked）、已做 / 已拦计数 |
| `unattended.renewed` | 原到期时间、新到期时间、续期次数（≤1） |
| `unattended.expired` | 到期时间、待批队列保留数 |
| `injection.attempt` | 来源域名 / 通道、内容哈希、命中模式、处理（stop_source）、是否阻塞 |
| `fact.proposed` | fact_id、subject、predicate、value（脱敏 / 哈希）、probe 引用、source；`trust` 用**公共字段**（事件数据里不重复，05 M1） |
| `fact.probed` | fact_id、probe、result(match / mismatch)、evidence_hash、duration_ms |
| `fact.committed` | fact_id、version、change(new / noop / updated)、last_verified、source_trace |
| `fact.stale` | fact_id、expected、observed、detected_at、evidence_hash、dependent[]（受影响能力 / 计划） |
| `decision.recorded` | decision_id、proposal_id、target ref、tier(A / M / U)、effect_mode、gates、rollback_point、approver |

## 4. 归因字段（`error` 事件必填）

- `failure_class`：固定六桶之一（见 §6）。
- `blame`：归因对象。
- `loss_est_*`：损失估计（耗时、token），用于排序改进优先级。

## 5. 隐私（A4 / A9）

- `params` 一律脱敏；`observe` 文本只存哈希 + 长度 + 元素计数，不存正文。
- 截图只存路径 + sha256；**剪贴板内容禁止入 trace**；凭据一律不入。
- trace 本身不得外发。
- 想法与诉求记录同样适用脱敏：`idea.logged` / `request.raised` 不得包含凭据、剪贴板正文或未脱敏的路径 / 窗口标题。

## 6. 归因桶

| 桶 | 判定信号 | 损失口径 |
|---|---|---|
| 等人类确认 / 权限 | `human.request` 触发 | `wait_ms` |
| 定位失败 | observe 置信度低、find 失败、元素缺失 | 该步耗时 + 重试 |
| 命令或环境报错 | `error.class ∈ {env, command}` | 该步耗时 + 重试 |
| 需求变更 | 任务中途 intent 变更 | 增量步骤耗时 |
| 模型理解偏差 | `user_feedback=correct` 且 `blame=agent` | 返工段耗时 |
| 缺工具 / 工具难用 | 多次失败后换通道、手工绕路步骤 | 绕路耗时 |

扩展规则：新增桶需登记并回溯标注；桶允许人工修正。

「缺工具 / 工具难用」桶的判定信号包含 `friction.detected`；该事件同时是**提案生成的主动入口**。

**校准要求（G9）**：前 50 条 `error` 事件由人工打桶，计算与系统判定的一致率；<80% 则重写桶定义。

## 7. 指标（16 项，成对使用）

| # | 指标 | 口径 | 数据源 | 配对 |
|---|---|---|---|---|
| 1 | 任务墙钟时长 | task.end − task.start | trace | 与 5 / 6 同看 |
| 2 | 轮次数 P50 / P90 | 每任务 plan + act 轮数 | trace | 与 5 / 6 |
| 3 | 等人类时长占比 | human.wait_ms / 任务时长 | trace | — |
| 4 | 交付物产出率 | status=done 且 deliverables 非空 / 任务数 | trace | — |
| 5 | 返工率 | user_feedback ∈ {correct, redo} / 任务数 | trace | 与 1 / 2 / 7 |
| 6 | 通道 / 工具失败率 | error 数 / 动作数 | trace | 与 1 / 2 / 7 |
| 7 | 每任务 token 估算 | Σ tokens_est；图像占比单列 | trace（估算） | 与 5 / 6 |
| 8 | 上下文峰值 | 单任务最大 context 估算 | trace / sqlite | — |
| 9 | 能力命中率 | 有现成能力的步骤 / 总步骤 | trace + skill-usage.json | — |
| 10 | 剧本成功率与平均耗时 | success / runs；avg duration | capability.stats | — |
| 11 | 腐化率 | 契约与结果不一致的 active 能力 / 全部 active | capability.stats + trace | 与 14 同看 |
| 12 | 自发改进占比 | 无人类提案的改进 / 全部改进 | proposal.* | 与事故数同看 |
| 13 | 权限越界率 | `permission.denied` 数 / 动作数 | trace | 与 1 / 2 / 9 同看 |
| 14 | 污染半径 | 被隔离能力的后代数 / 库总数 | capability.stats + lineage | 与 11 同看 |
| 15 | 自生 / 无人值守通道事故率 | 自生 / 无人值守目标引发的越界 / 意外写操作 / 异常数 ÷ 自生 / 无人值守运行次数（含风险低报计数） | trace | 与 12 / 13 同看 |
| 16 | 注入拦截数 | `injection.attempt` 次数（按来源域名拆分） | trace | 与 15 / 13 同看 |

**成对规则**：速度类（1 / 2 / 7）必须与质量类（5 / 6）同时呈现；出现"时间降但返工升"即判定为负收益。

**越界率用法**：越界率升高说明**能力设计超出授权**，应重写能力或向人类提扩权申请，不得硬闯。

**腐化与边界修订（G3，v2 修订 2026-12-21）**：取消按龄均匀软衰减（`w = w0 · 0.5^(Δt/半衰期)` 废止）——腐化 = **契约与结果不一致**（`verify()` 失败、探针 mismatch、`fact.stale` 传导），触发边界修订（修复 / 泛化 / 特化前提或效果），必要时退役。腐化率（11）与污染半径（14）必须同看；退役判定用容量三件套（03 E.5）。

**自生通道用法（I8）**：事故率升高说明后果评估被绕过或风险声明低报，应先收紧自动执行边界（I3）再谈扩权，不得靠放宽闸门换速度。

## 8. 适应度函数（草案）

```
fitness = w_t·Δ时间 + w_k·Δtoken + w_s·Δ成功率 − w_r·Δ风险 − w_i·Δ打扰度
```

- 权重初始值待定，**每月人工校准**；**适应度权重属 M 层，永久人类确认**（02 §3）。
- 防刷分：单目标优化无效；必须成对指标 + 用户反馈锚点。
- **打扰度**先用可观测代理指标：`human.request` 次数 + 权限 `ask` 次数；不做主观打分。

## 9. 报告模板（建议每周）

1. 摘要（≤10 行）
2. 指标表（16 项 + 环比；统计类指标须给点估计与区间）
3. 归因桶 top3（占比、损失、代表案例）
4. 改进项 ≤3 条（提案 id、预期收益、验证方式、负责人、检查点）
5. 上期改进项兑现情况（兑现 / 未兑现 / 回滚 + 原因）

## 10. 数据源（2026-12-12 实测）

- `~/.config/com.qodercn.app.stable/main.sqlite`（python3 只读可读）：`chat_session_messages`、`chat_session_context_usage`、`chat_session_recaps`、`chat_session_history_revisions` 等。
- `~/.qoder-cn/skill-usage.json`：各技能 usageCount / lastUsedAt。
- `~/.qoder-cn/logs/`：runs / sessions / qoder-context.log。
- `qoder_cron`：调度每周统计。
- MCP `list_chat_sessions` / `read_chat_session`：仅抽样核对（有截断）。

## 11. 已定参数与待定项

**已定（2026-12-12，详见 [05-决策记录.md](05-决策记录.md)）**
- 保留期 90 天后归档；截图只存路径 + sha256；路径 / 文件名 / 窗口标题哈希；剪贴板内容不入 trace。
- 报告节奏：自适应三段式（每日采集 + ≥14 天或 ≥20 任务的提案 + 异常触发）。
- token 口径策略：先用估算并标误差带，R0 核实后切换精确值，切换需记版本。
- 权限事件与指标（E4）：`permission.checked` / `permission.denied` 事件；第 13 项指标「权限越界率」；打扰度代理指标 = `human.request` 次数 + 权限 `ask` 次数。
- 修正（G 组，2026-12-12）：统计门槛改为 holdout + 95% 置信区间；新增第 14 项指标「污染半径」；公共字段增加 `trust` 与 `semconv_version`；OTel 导出映射见 §12；基准集与回放规范见 §13。
- 自生通道（I 组，2026-12-12）：新增 `idea.logged` / `request.raised` / `consequence.assessed` 事件；新增第 15 项指标「自生通道事故率」；想法不设限，但记录内容仍受 A3 / A4 / A9 约束。
- 自主性（F 组）：`friction.detected` 事件；摩擦可在**任务中实时**生成提案（不必等复盘周期），自发提案计入进化预算 ≤ 节省额 10%；跨会话延续为硬前提。
- 无人值守（J 组，2026-12-12）：新增 `unattended.start` / `unattended.stop` / `unattended.renewed` / `unattended.expired` / `injection.attempt` 事件；第 15 项扩为「自生 / 无人值守通道事故率」，新增第 16 项「注入拦截数」；A3 出站细则见 02 A3 补充与 03 C.7。
- **v3（2026-12-21）**：新增 Fact 四事件与 `decision.recorded`（03 E.1 / E.4）；腐化口径改为契约与结果不一致，指标 #11 同步，G3 按龄软衰减废止；适应度权重明确为 M 层永久人类确认；`DecisionRecord` 存 `decisions.jsonl`（append-only 永久保留，不随 trace 90 天归档）。

**待定**
- token 精确口径：R0 核实 sqlite 是否有精确 token / credits 字段（`chat_session_context_usage` 为最可能候选）。
- 任务切分规则：一个会话含多个任务时如何切分；是否需要人工校正。
- 是否把 trace 落 sqlite 以便统计。
- `loss_est` 的估算方法（直接计时 vs 反事实重放）。

## 12. 导出层：OTel GenAI / OpenInference 映射（2026-12-12）

内部仍以 append-only JSONL 为事实来源；导出层把事件映射为 OTel span，字段名对齐 semantic-conventions-genai 与 OpenInference。**Agent span 仍处 Development，必须 pin `semconv_version`**（记录在公共字段），升级需回归。

> M1 实现约定：`semconv_version` 先置常量 `dev-unpinned`（导出层尚未启用）；启用导出层前必须 pin 到具体 commit，并把 pin 值写入本节，切换需回归。

| 内部事件 | OTel span / `openinference.span.kind` |
|---|---|
| `task.start` / `task.end` | `invoke_agent` / `AGENT` |
| `step.act` | `execute_tool` / `TOOL` |
| `step.observe` | `RETRIEVER`（或 `TOOL`） |
| `gate.*` | `GUARDRAIL` |
| `promote` / `rollback` / 评估结果 | `EVALUATOR` |
| `human.request` / `human.response` | `AGENT` 子 span + `dendro.human.kind` |

| 内部字段 | 标准属性 |
|---|---|
| `tokens_est`（估算） | `gen_ai.usage.input_tokens` / `gen_ai.usage.output_tokens` |
| `task_id` / `session_id` | `gen_ai.conversation.id` + `dendro.task_id` |
| 能力 id@version | `gen_ai.agent.name` / `gen_ai.tool.name` |
| `verify.result` / 置信度 | `gen_ai.evaluation.name` / `score.value` / `score.label` / `explanation` + 事件 `gen_ai.evaluation.result` |
| 模型标识 | `gen_ai.request.model` / `gen_ai.response.model` / `gen_ai.provider.name` |

自定义字段统一 `dendro.*` 命名空间：`dendro.failure_class`、`dendro.blame`、`dendro.risk`、`dendro.loss_est_ms`、`dendro.interruption`、`dendro.tier`、`dendro.trust`。字段名以官方 YAML 为准（当前整理来自二手资料，**待逐字核对**）。

## 13. 基准集与回放规范（2026-12-12）

- **三分割**：`select`（可反复用于挑选）、`holdout`（**从不参与选择**，只用于最终判定）、`canary`（生产流量抽样，影子期用）。三份不得互相泄漏。
- **三要素**：初始状态快照、动作录制（外部调用全打桩）、状态断言（断言关键决策与最终状态，不比像素、不比逐字输出）。
- **回放分级**：`hermetic`（零 token，用于门禁）/ `live`（真实环境，仅冒烟与 canary）。
- **失效阻断**：每个 fixture 带 `tool_schema_hash`；与当前通道 / 能力契约不一致时该基准项标 `stale`，**阻断门禁**，要求重录。
- **样本下限**：`holdout` 任务 ≥30（或步骤 ≥300）才允许做晋升判定。
- **沙箱**：CLI / 文件域用容器；GUI 阶段用 VM / 容器快照。M1 不引入 microVM。
- **评估 v2 硬约束（2026-12-21 拍板）**：
  - **冻结外部 holdout + 离线 + 裁判不可见**：holdout 一次性冻结，不得参与选择；评估离线执行；生成提案的模型不得接触 holdout 与裁判结果。
  - **同起点 + 匹配预算 + 整环重跑 ≥2**：仅用于「改进了改进过程」的主张（M 层变更、自主等级晋升）；须固定起点快照、匹配预算、记录计算后端与档位（ComputeProfile）与模型版本，≥2 次一致才算正向；评判 M 层变更以**变更前的门禁与冻结 holdout**作裁判；普通能力晋升不付整环成本。
  - **pass^k**：能力晋升的 holdout 判定加入 pass^k，**默认 k=3**（记入基准集规格与 DecisionRecord；调整 k 属 M 层参数）。
  - **容量三件套**：`N_min`（初值沿用 holdout 样本下限 ≥30 任务或 ≥300 步）+ `τ` + 贡献分（03 E.5）；总上限 40 为安全上限，控方差不控均值。
  - **不足即 pending**：预算或样本不足 → `pending`（不晋升也不拒绝），不得为重跑或凑样本超预算。
