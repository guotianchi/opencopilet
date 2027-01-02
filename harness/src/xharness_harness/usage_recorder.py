"""模型用量采集：LangChain 回调提取 usage_metadata，落库 sessions.db usage_log。

采集点：构造级 callback（build_agent / orchestrator 的每个 ChatOpenAI 实例都挂），
该实例的每次 LLM 调用（主 agent、子 agent、router/planner/reviewer 非流式）
结束都回调 on_llm_end —— 不依赖 deepagents 内部 config 传递，子 agent 自动覆盖。

口径：一行 = 一次 LLM API 调用；input/output/cache 来自 LangChain 归一化的
usage_metadata（OpenAI 系 prompt_tokens_details.cached_tokens →
input_token_details.cache_read）。端点未上报 usage 时静默跳过（不伪造 0）。
"""

from __future__ import annotations

import sqlite3
import threading
import time
from typing import Any

from langchain_core.callbacks import BaseCallbackHandler


def _usage_of(serialized: Any, response: Any) -> dict[str, Any] | None:
    """从 on_llm_end 参数提取 usage_metadata；无 usage 返回 None。

    LangChain 0.3+：流式聚合后的 AIMessage（response.generations[...][0].message）
    与非流式 resp 都带 usage_metadata；兜底再试 serialized 里的原始 usage。
    """
    try:
        gens = getattr(response, "generations", None) or []
        for gen_list in gens:
            for gen in gen_list or []:
                msg = getattr(gen, "message", None)
                meta = getattr(msg, "usage_metadata", None)
                if isinstance(meta, dict) and meta.get("output_tokens") is not None:
                    return meta
    except Exception:  # noqa: BLE001 - 采集失败不影响执行
        pass
    # 兜底：serialized 的 kwargs 里可能有原始 usage（OpenAI 字段名）
    try:
        kwargs = (serialized or {}).get("kwargs", {}) if isinstance(serialized, dict) else {}
        usage = kwargs.get("usage") or {}
        if usage.get("prompt_tokens") is not None:
            details = usage.get("prompt_tokens_details") or {}
            return {
                "input_tokens": usage.get("prompt_tokens", 0),
                "output_tokens": usage.get("completion_tokens", 0),
                "input_token_details": {"cache_read": details.get("cached_tokens") or 0},
            }
    except Exception:  # noqa: BLE001
        pass
    return None


def _cache_read_of(meta: dict[str, Any]) -> int | None:
    """缓存命中 tokens；端点未上报缓存明细时返回 None（GUI 显示 —）。"""
    details = meta.get("input_token_details")
    if not isinstance(details, dict):
        return None
    cached = details.get("cache_read")
    return int(cached) if cached is not None else None


class UsageRecorder(BaseCallbackHandler):
    """每次 LLM 调用结束写一行 usage_log；独立连接，线程安全。

    与 Storage 的主连接分开：回调发生在 LLM 执行线程，短连接 + WAL
    避免与 checkpointer/管理动作的连接互相持锁。
    """

    def __init__(self, db_path: str, model_name: str, task_id: int | None) -> None:
        self._db_path = db_path
        self._model_name = model_name
        self._task_id = task_id
        self._lock = threading.Lock()

    def on_llm_end(self, response: Any, *, serialized: Any = None, **_kwargs: Any) -> None:
        meta = _usage_of(serialized, response)
        if meta is None:
            return
        try:
            input_tokens = int(meta.get("input_tokens") or 0)
            output_tokens = int(meta.get("output_tokens") or 0)
            cache_read = _cache_read_of(meta)
            with self._lock, self._connect() as conn:
                conn.execute(
                    "INSERT INTO usage_log"
                    " (ts_ms, task_id, model, input_tokens, output_tokens,"
                    "  cached_tokens, requests)"
                    " VALUES (?, ?, ?, ?, ?, ?, 1)",
                    (
                        int(time.time() * 1000),
                        self._task_id,
                        self._model_name,
                        input_tokens,
                        output_tokens,
                        cache_read,
                    ),
                )
        except Exception:  # noqa: BLE001 - 统计失败绝不打断对话
            pass

    def _connect(self) -> sqlite3.Connection:
        conn = sqlite3.connect(self._db_path, timeout=5.0)
        conn.execute("PRAGMA busy_timeout = 5000")
        return conn


def ensure_usage_table(conn: sqlite3.Connection) -> None:
    """建 usage_log 表（幂等）；Storage 初始化时调用。"""
    conn.execute(
        "CREATE TABLE IF NOT EXISTS usage_log ("
        " id INTEGER PRIMARY KEY,"
        " ts_ms INTEGER NOT NULL,"
        " task_id INTEGER,"
        " model TEXT,"
        " input_tokens INTEGER NOT NULL DEFAULT 0,"
        " output_tokens INTEGER NOT NULL DEFAULT 0,"
        " cached_tokens INTEGER,"
        " requests INTEGER NOT NULL DEFAULT 1)"
    )
    conn.execute("CREATE INDEX IF NOT EXISTS idx_usage_ts ON usage_log (ts_ms)")
