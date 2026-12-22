#!/usr/bin/env bash
# 年轮旁路审计（H.11/H.12 配套）：Qoder 最新会话 JSONL → ingest-qoder → HTML 面板。
#
# 用法:
#   ./scripts/audit_qoder.sh [session.jsonl]     # 缺省自动取 ~/.qoder-cn/projects/ 下最新 .jsonl
# 环境变量:
#   DENDRO_AUDIT_ROOT    审计目录（默认 /tmp/dendro-qoder-audit）
#   DENDRO_AUDIT_PANEL   面板输出路径（默认 /tmp/dendro-audit-panel.html）
#
# 纪律:
#   - 对 Qoder 源 .jsonl 严格只读，绝不修改；不碰 Qoder 任何配置。
#   - 旁路容错：二进制缺失 / 找不到会话 / 任一步失败 → 清晰提示后 exit 0，绝不卡死提交或开发流。
#   - 防重复计入：ingest-qoder 目前是全量扫入（无断点去重），本脚本每次运行前只清理
#     自己产出的审计文件（trace.jsonl 与 artifacts/），以「临时快照重建」保证一次运行
#     = 一份干净账本；不清理 AUDIT_ROOT 内任何其他内容。
#
# 可选触发方式（仅说明，本脚本不自动安装任何 hook）:
#   方式 A —— 本地 git post-commit（手动把下面片段追加进 .git/hooks/post-commit 并 chmod +x）:
#       #!/bin/sh
#       # 年轮旁路审计：后台非阻塞，失败不影响提交
#       if [ -x "$(git rev-parse --show-toplevel)/scripts/audit_qoder.sh" ]; then
#         ( "$(git rev-parse --show-toplevel)/scripts/audit_qoder.sh" >/tmp/audit_qoder.log 2>&1 & )
#       fi
#       exit 0
#   方式 B —— 会话收尾手动 / Qoder hook 调用:
#       ./scripts/audit_qoder.sh                       # 自动取最新会话
#       ./scripts/audit_qoder.sh /path/to/session.jsonl  # 指定会话
set -u

AUDIT_ROOT="${DENDRO_AUDIT_ROOT:-/tmp/dendro-qoder-audit}"
PANEL_OUT="${DENDRO_AUDIT_PANEL:-/tmp/dendro-audit-panel.html}"

# 1) 定位 dendro-runtime 二进制（仓库构建产物优先，其次 PATH）
REPO_DIR="$(cd "$(dirname "$0")/.." && pwd)"
BIN=""
for cand in "$REPO_DIR/target/release/dendro-runtime" \
            "$REPO_DIR/target/debug/dendro-runtime" \
            "$(command -v dendro-runtime 2>/dev/null || true)"; do
    if [ -n "$cand" ] && [ -x "$cand" ]; then
        BIN="$cand"
        break
    fi
done
if [ -z "$BIN" ]; then
    echo "[audit_qoder] 未找到 dendro-runtime 二进制，跳过旁路审计（先构建: cargo build -p dendro-runtime）" >&2
    exit 0
fi

# 2) 定位会话文件：第 1 参数优先，否则取最新修改的 .jsonl
JSONL_FILE="${1:-}"
if [ -z "$JSONL_FILE" ]; then
    JSONL_FILE="$(ls -t "$HOME"/.qoder-cn/projects/*/*.jsonl 2>/dev/null | head -1 || true)"
fi
if [ -z "$JSONL_FILE" ] || [ ! -f "$JSONL_FILE" ]; then
    echo "[audit_qoder] 未找到 Qoder 会话 .jsonl（$HOME/.qoder-cn/projects/），跳过旁路审计" >&2
    exit 0
fi

# 3) 临时快照重建：只清理本脚本自己产出的审计文件，防同一事件重复计入
if ! mkdir -p "$AUDIT_ROOT" 2>/dev/null; then
    echo "[audit_qoder] 无法创建审计目录 $AUDIT_ROOT，跳过" >&2
    exit 0
fi
rm -f "$AUDIT_ROOT/trace.jsonl"
rm -rf "$AUDIT_ROOT/artifacts"

# 4) 摄入（只读源文件）+ 生成 HTML 面板
if ! "$BIN" ingest-qoder --root "$AUDIT_ROOT" --input "$JSONL_FILE"; then
    echo "[audit_qoder] ingest-qoder 失败，跳过本次旁路审计（源文件未被改动）" >&2
    exit 0
fi
if ! "$BIN" report --root "$AUDIT_ROOT" --format html --output "$PANEL_OUT"; then
    echo "[audit_qoder] report 生成失败" >&2
    exit 0
fi

# 5) 一行终端摘要：面板路径 + 最新摩擦总数（只读派生）
FRICTION="$("$BIN" report --root "$AUDIT_ROOT" --format json 2>/dev/null \
    | grep -o '"friction_total": *[0-9]*' | grep -o '[0-9]*$' || true)"
echo "[audit_qoder] 面板: $PANEL_OUT｜会话: $(basename "$JSONL_FILE")｜摩擦总数: ${FRICTION:-?}"
exit 0
