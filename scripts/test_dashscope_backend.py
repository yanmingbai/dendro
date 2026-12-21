#!/usr/bin/env python3
"""dashscope_backend.py 的离线单测（mock urllib，不触网）。

运行：python3 scripts/test_dashscope_backend.py
覆盖：stdin→prompt 构造→响应解析→stdout JSON 符合 SubprocessJsonBackend 契约；
缺 Key / sk-sp- Token Plan Key 明确拒绝；HTTP 错误 / 非法模型输出全部非零退出；
Key 绝不出现在 URL、stdout、stderr。
"""

import io
import importlib.util
import json
import os
import sys
import unittest
import urllib.error
from unittest import mock

SCRIPT_PATH = os.path.join(os.path.dirname(os.path.abspath(__file__)), "dashscope_backend.py")

spec = importlib.util.spec_from_file_location("dashscope_backend", SCRIPT_PATH)
dashscope_backend = importlib.util.module_from_spec(spec)
spec.loader.exec_module(dashscope_backend)

TEST_KEY = "sk-test-key-do-not-leak"

SNAPSHOT = {
    "trace_id": "trace-offline-ds",
    "current_goal": "把批量重命名流程蒸馏为确定性 API",
    "active_constraints": ["A3 不外发"],
    "grounded_facts": ["host.tool.rename"],
    "recent_anomalies": ["重命名剧本连续 2 次校验超时"],
    "token_budget": 1024,
    "created_at": "2026-12-22T00:00:00Z",
}

PROPOSAL = {
    "proposal_summary": "把重命名剧本蒸馏为 deterministic_api",
    "premise_ids": ["host.tool.rename"],
    "missing_slots": [],
    "confidence": "medium",
    "suggested_action": {"kind": "distill_capability", "target": "rename-files"},
}


def dashscope_response_bytes(proposal=PROPOSAL, tokens=42, content=None):
    body = {
        "choices": [
            {
                "message": {
                    "role": "assistant",
                    "content": content if content is not None else json.dumps(proposal),
                }
            }
        ],
        "usage": {"total_tokens": tokens},
    }
    return json.dumps(body).encode("utf-8")


class FakeUrlopen:
    def __init__(self, payload_bytes):
        self.payload = payload_bytes
        self.request = None
        self.timeout = None

    def __call__(self, req, timeout=None):
        self.request = req
        self.timeout = timeout
        return self

    def __enter__(self):
        return self

    def __exit__(self, *args):
        return False

    def read(self):
        return self.payload


def run_main(stdin_text, env_extra=None, urlopen=None):
    env = {"DASHSCOPE_API_KEY": TEST_KEY}
    if env_extra is not None:
        env = env_extra
    fake = urlopen if urlopen is not None else FakeUrlopen(dashscope_response_bytes())
    out, err = io.StringIO(), io.StringIO()
    with mock.patch.dict(os.environ, env, clear=True), \
            mock.patch.object(sys, "stdin", io.StringIO(stdin_text)), \
            mock.patch.object(sys, "stdout", out), \
            mock.patch.object(sys, "stderr", err), \
            mock.patch.object(dashscope_backend.urllib.request, "urlopen", fake):
        rc = dashscope_backend.main()
    return rc, out.getvalue(), err.getvalue(), fake


class TestDashscopeBackendOffline(unittest.TestCase):
    def test_missing_api_key_exits_2(self):
        rc, out, err, fake = run_main(json.dumps(SNAPSHOT), env_extra={}, urlopen=FakeUrlopen(b""))
        self.assertEqual(rc, 2)
        self.assertIn("DASHSCOPE_API_KEY", err)
        self.assertIsNone(fake.request, "缺 Key 时不得发起任何请求")
        self.assertEqual(out, "")

    def test_token_plan_key_is_refused(self):
        # Token Plan 专属 sk-sp- Key 按条款禁止自动化脚本调用 → 显式拒绝
        rc, out, err, fake = run_main(
            json.dumps(SNAPSHOT),
            env_extra={"DASHSCOPE_API_KEY": "sk-sp-someplankey"},
            urlopen=FakeUrlopen(b""),
        )
        self.assertEqual(rc, 2)
        self.assertIn("sk-sp-", err)
        self.assertIn("Token Plan", err)
        self.assertIsNone(fake.request, "拒绝后不得发起请求")
        self.assertEqual(out, "")

    def test_happy_path_matches_subprocess_contract(self):
        rc, out, err, fake = run_main(json.dumps(SNAPSHOT))
        self.assertEqual(rc, 0, err)
        parsed = json.loads(out)
        self.assertEqual(set(parsed.keys()), {"proposal", "tokens_used"})
        self.assertEqual(parsed["proposal"], PROPOSAL, "提案必须原样透传（硬校验在 ReasoningStep）")
        self.assertEqual(parsed["tokens_used"], 42)

        # 请求形状：OpenAI 兼容端点 + Bearer 头 + json_object 强制 + system 硬规则
        req = fake.request
        self.assertTrue(req.full_url.endswith("/compatible-mode/v1/chat/completions"), req.full_url)
        self.assertNotIn(TEST_KEY, req.full_url)
        self.assertEqual(req.get_header("Authorization"), f"Bearer {TEST_KEY}")
        body = json.loads(req.data.decode("utf-8"))
        self.assertEqual(body["response_format"], {"type": "json_object"})
        self.assertEqual(body["model"], "qwen-flash")
        system_text = body["messages"][0]["content"]
        self.assertIn("grounded_facts", system_text)
        self.assertIn("严禁编造", system_text)
        self.assertIn("missing_slots", system_text)
        self.assertIn('"low"', system_text)
        user_text = body["messages"][1]["content"]
        self.assertIn("host.tool.rename", user_text)
        self.assertIn("trace-offline-ds", user_text)
        self.assertNotIn(TEST_KEY, out + err)

    def test_model_and_base_url_env_override(self):
        rc, _, err, fake = run_main(
            json.dumps(SNAPSHOT),
            env_extra={
                "DASHSCOPE_API_KEY": TEST_KEY,
                "DASHSCOPE_MODEL": "qwen-plus",
                "DASHSCOPE_BASE_URL": "https://example.internal/v1",
            },
        )
        self.assertEqual(rc, 0, err)
        self.assertEqual(fake.request.full_url, "https://example.internal/v1/chat/completions")
        body = json.loads(fake.request.data.decode("utf-8"))
        self.assertEqual(body["model"], "qwen-plus")

    def test_http_error_exits_nonzero_without_key(self):
        def raiser(req, timeout=None):
            raise urllib.error.HTTPError(
                req.full_url, 429, "Too Many Requests", {}, io.BytesIO(b'{"error":{"message":"throttled"}}')
            )

        rc, out, err, _ = run_main(json.dumps(SNAPSHOT), urlopen=raiser)
        self.assertEqual(rc, 1)
        self.assertIn("HTTP 429", err)
        self.assertNotIn(TEST_KEY, err + out)
        self.assertEqual(out, "")

    def test_model_output_not_json_exits_nonzero(self):
        rc, out, err, _ = run_main(
            json.dumps(SNAPSHOT),
            urlopen=FakeUrlopen(dashscope_response_bytes(content="好的，我建议……")),
        )
        self.assertEqual(rc, 1)
        self.assertIn("不是合法 JSON", err)
        self.assertEqual(out, "")

    def test_response_missing_choices_exits_nonzero(self):
        rc, _, err, _ = run_main(
            json.dumps(SNAPSHOT),
            urlopen=FakeUrlopen(json.dumps({"usage": {}}).encode()),
        )
        self.assertEqual(rc, 1)
        self.assertIn("choices", err)

    def test_bad_stdin_exits_nonzero(self):
        rc, _, err, _ = run_main("这不是 JSON")
        self.assertEqual(rc, 1)
        self.assertIn("stdin", err)


if __name__ == "__main__":
    unittest.main(verbosity=2)
