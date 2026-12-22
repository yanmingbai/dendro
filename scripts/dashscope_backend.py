#!/usr/bin/env python3
"""年轮 SubprocessJsonBackend 的百炼 DashScope（Qwen）适配器（仅 Python 3 标准库）。

契约与 gemini_backend.py 完全一致（docs/03 H.3），并支持 **协议 v2 信封**（docs/03 v2.15）：
- stdin : 旧格式 = WorkspaceSnapshot JSON；新格式 = {"snapshot": …, "prompt_text": …}
          （prompt_text 为 H.7 编译产物，含核心工具签名与候选工具段；为 null/缺失时
          退回快照拼接，向后兼容 llm_live 旧路径）
- stdout: {"proposal": <CandidateProposal>, "tokens_used": <int>}
          （tokens_used = usage.total_tokens，输入+输出总和——信封 meta.cost_tokens
          因此走「实耗优先」口径，不与 estimated_tokens 叠加）
- 任何错误 → stderr 简短原因 + 非零退出码；绝不打印 API Key。

环境变量：
- DASHSCOPE_API_KEY   必需（普通按量 sk- Key；**Token Plan 的 sk-sp- Key 按条款
                      禁止用于自动化脚本，请勿填入**）；未设置 → 退出码 2
- DASHSCOPE_MODEL     可选；默认 qwen-flash（轻量快），可换 qwen-plus 等
- DASHSCOPE_BASE_URL  可选；默认官方兼容模式端点（华北2·北京，国内直连）
- DASHSCOPE_TIMEOUT_SEC 可选；默认 60

走 OpenAI 兼容模式 + response_format=json_object；国内端点无需代理。
"""

import json
import os
import sys
import urllib.error
import urllib.request

DEFAULT_MODEL = "qwen-flash"
DEFAULT_BASE_URL = "https://dashscope.aliyuncs.com/compatible-mode/v1"
EXIT_ENV_MISSING = 2
EXIT_RUNTIME = 1

SYSTEM_PROMPT = """\
你是「年轮」外置大脑的候选提案生成器。只输出一个 JSON 对象，不输出任何其他文本。

输出 Schema（CandidateProposal，字段名与类型必须完全一致）：
{
  "proposal_summary": "<一句话提案摘要>",
  "premise_ids": ["<所依赖的事实 id>"],
  "missing_slots": ["<缺失的信息槽位>"],
  "confidence": "low" | "medium" | "high",
  "suggested_action": {"kind": "<snake_case 动作族标识>", "target": "<可选目标>", "detail": "<可选细节>"}
}

硬规则：
1. premise_ids 只准引用输入中已存在的事实 id（快照 grounded_facts，或编译上下文
   「## 已核验事实」段的 [id] 条目），严禁编造或改写；没有可用前提时就留空数组 []。
2. 信息不足以形成可靠提案时，必须把缺什么逐条填进 missing_slots，
   并把 confidence 设为 "low"；缺槽位却自评 medium/high 会被下游判违例。
3. 不要在 JSON 里包含任何凭据、密钥或令牌字样。
4. tool_call 契约：当输入含「## 候选工具」段、且其中某个工具能确定性完成本轮任务时，
   suggested_action 必须是 {"kind": "tool_call", "target": "<工具 id>", "detail": "<JSON 参数>"}；
   target 只能逐字取自候选工具段的工具 id（executable=true 优先），严禁编造；
   detail 是该工具的 JSON 参数对象字符串（如 {"input": "dendro"}）。
   没有合适工具时不要硬凑 tool_call，按规则 2 诚实输出。
"""


def build_user_prompt(snapshot, prompt_text=None):
    if prompt_text:
        # 协议 v2：H.7 编译产物即 user prompt（已含系统契约/工具签名/事实/候选/输入）
        return prompt_text
    return (
        "工作空间快照（WorkspaceSnapshot）如下，请基于它产出一个候选提案：\n"
        + json.dumps(snapshot, ensure_ascii=False, indent=1)
    )


def build_payload(snapshot, model, prompt_text=None):
    return {
        "model": model,
        "messages": [
            {"role": "system", "content": SYSTEM_PROMPT},
            {"role": "user", "content": build_user_prompt(snapshot, prompt_text)},
        ],
        "response_format": {"type": "json_object"},
        "temperature": 0.2,
    }


def scrub(text, api_key):
    """防御：任何输出通道都不得出现 Key 原文。"""
    return text.replace(api_key, "***") if api_key else text


def call_dashscope(api_key, model, base_url, snapshot, timeout_sec, prompt_text=None):
    """返回 (proposal_dict, tokens_used)；失败抛 RuntimeError（消息已脱敏）。"""
    url = f"{base_url.rstrip('/')}/chat/completions"
    data = json.dumps(build_payload(snapshot, model, prompt_text)).encode("utf-8")
    req = urllib.request.Request(
        url,
        data=data,
        method="POST",
        headers={
            "content-type": "application/json",
            "Authorization": f"Bearer {api_key}",
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout_sec) as resp:
            body = json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as e:
        detail = ""
        try:
            detail = e.read().decode("utf-8", "replace")[:200]
        except Exception:
            pass
        raise RuntimeError(scrub(f"HTTP {e.code} {e.reason}: {detail}", api_key)) from None
    except urllib.error.URLError as e:
        raise RuntimeError(scrub(f"网络错误: {e.reason}", api_key)) from None
    except TimeoutError:
        raise RuntimeError(f"请求超时（{timeout_sec}s）") from None
    except json.JSONDecodeError as e:
        raise RuntimeError(f"响应不是合法 JSON: {e}") from None

    try:
        text = body["choices"][0]["message"]["content"]
    except (KeyError, IndexError, TypeError) as e:
        raise RuntimeError(
            scrub(
                f"响应缺少 choices/message/content: {e}; body 前 200 字符: {str(body)[:200]}",
                api_key,
            )
        ) from None

    tokens = body.get("usage", {}).get("total_tokens", 0)
    try:
        tokens = int(tokens)
    except (TypeError, ValueError):
        tokens = 0

    try:
        proposal = json.loads(text)
    except json.JSONDecodeError as e:
        raise RuntimeError(
            f"模型输出不是合法 JSON: {e}; 前 120 字符: {text[:120]!r}"
        ) from None
    if not isinstance(proposal, dict):
        raise RuntimeError("模型输出 JSON 不是对象，无法作为 CandidateProposal")
    return proposal, tokens


def main():
    api_key = os.environ.get("DASHSCOPE_API_KEY", "").strip()
    if not api_key:
        print(
            "错误: 环境变量 DASHSCOPE_API_KEY 未设置，拒绝执行（严禁硬编码 Key；"
            "须用普通按量 sk- Key，Token Plan 的 sk-sp- Key 禁止用于自动化脚本）",
            file=sys.stderr,
        )
        return EXIT_ENV_MISSING
    if api_key.startswith("sk-sp-"):
        print(
            "错误: 检测到 Token Plan 专属 Key（sk-sp-）。套餐条款仅授权交互式工具，"
            "禁止自动化脚本调用；请换普通按量 sk- Key",
            file=sys.stderr,
        )
        return EXIT_ENV_MISSING

    model = os.environ.get("DASHSCOPE_MODEL", "").strip() or DEFAULT_MODEL
    base_url = os.environ.get("DASHSCOPE_BASE_URL", "").strip() or DEFAULT_BASE_URL
    try:
        timeout_sec = float(os.environ.get("DASHSCOPE_TIMEOUT_SEC", "") or 60)
    except ValueError:
        timeout_sec = 60.0

    try:
        payload = json.load(sys.stdin)
    except json.JSONDecodeError as e:
        print(f"错误: stdin 不是合法 JSON: {e}", file=sys.stderr)
        return EXIT_RUNTIME
    if not isinstance(payload, dict):
        print("错误: stdin JSON 必须是对象", file=sys.stderr)
        return EXIT_RUNTIME
    # 协议 v2 信封 {"snapshot", "prompt_text"}；旧格式 = 裸 WorkspaceSnapshot（无 snapshot 键）
    if "snapshot" in payload:
        snapshot = payload.get("snapshot")
        prompt_text = payload.get("prompt_text")
        if not isinstance(snapshot, dict):
            print("错误: 信封 snapshot 字段必须是对象（WorkspaceSnapshot）", file=sys.stderr)
            return EXIT_RUNTIME
        if prompt_text is not None and not isinstance(prompt_text, str):
            print("错误: 信封 prompt_text 必须是字符串或 null", file=sys.stderr)
            return EXIT_RUNTIME
    else:
        snapshot = payload
        prompt_text = None

    try:
        proposal, tokens = call_dashscope(
            api_key, model, base_url, snapshot, timeout_sec, prompt_text
        )
    except RuntimeError as e:
        print(f"错误: {e}", file=sys.stderr)
        return EXIT_RUNTIME

    json.dump({"proposal": proposal, "tokens_used": tokens}, sys.stdout, ensure_ascii=False)
    sys.stdout.write("\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
