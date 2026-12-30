"""usage_recorder / usage_stats 单测：临时库，不触碰真实 sessions.db。"""

from __future__ import annotations

import os
import sqlite3
import tempfile
import time
from pathlib import Path

from opencopilet_harness.usage_recorder import UsageRecorder, ensure_usage_table
from opencopilet_harness.storage import Storage


class _Gen:
    """on_llm_end response 桩：带 usage_metadata 的 generation 结构。"""

    def __init__(self, meta: dict | None, raw_usage: dict | None = None) -> None:
        self.generations = [[self]]
        self._meta = meta
        self._raw = raw_usage

    message = None  # 回退路径不用 message 时为 None

    def __getattr__(self, name: str):  # noqa: ANN204
        if name == "usage_metadata" and self._meta is not None:
            return self._meta
        raise AttributeError(name)


class _Msg:
    """带 usage_metadata 的消息桩。"""

    def __init__(self, meta: dict) -> None:
        self.usage_metadata = meta


class _GenWithMsg:
    def __init__(self, meta: dict) -> None:
        self.generations = [[self]]
        self.message = _Msg(meta)


def _tmp_db() -> str:
    fd, path = tempfile.mkstemp(prefix="opencopilet-usage-", suffix=".db")
    os.close(fd)
    conn = sqlite3.connect(path)
    ensure_usage_table(conn)
    conn.commit()
    conn.close()
    return path


def _meta(inp: int, out: int, cached: int | None) -> dict:
    details = {"cache_read": cached} if cached is not None else {}
    return {
        "input_tokens": inp,
        "output_tokens": out,
        "input_token_details": details,
    }


def test_usage_recorder_writes_row_with_cache():
    path = _tmp_db()
    try:
        rec = UsageRecorder(path, "glm-test", task_id=7)
        rec.on_llm_end(_GenWithMsg(_meta(100, 30, 40)))
        conn = sqlite3.connect(path)
        rows = conn.execute(
            "SELECT task_id, model, input_tokens, output_tokens, cached_tokens, requests"
            " FROM usage_log"
        ).fetchall()
        conn.close()
        assert rows == [(7, "glm-test", 100, 30, 40, 1)]
    finally:
        Path(path).unlink(missing_ok=True)


def test_usage_recorder_none_cache_stays_null():
    """端点未上报缓存明细：cached_tokens 落 NULL，不伪造 0。"""
    path = _tmp_db()
    try:
        rec = UsageRecorder(path, "glm-test", task_id=None)
        rec.on_llm_end(_GenWithMsg(_meta(50, 10, None)))
        conn = sqlite3.connect(path)
        rows = conn.execute("SELECT cached_tokens FROM usage_log").fetchall()
        conn.close()
        assert rows == [(None,)]
    finally:
        Path(path).unlink(missing_ok=True)


def test_usage_recorder_no_usage_skips_row():
    """无 usage（端点未上报）：不写行。"""
    path = _tmp_db()
    try:
        rec = UsageRecorder(path, "glm-test", task_id=None)
        gen = _Gen(None)
        rec.on_llm_end(gen)
        conn = sqlite3.connect(path)
        rows = conn.execute("SELECT COUNT(*) FROM usage_log").fetchone()
        conn.close()
        assert rows[0] == 0
    finally:
        Path(path).unlink(missing_ok=True)


def test_usage_recorder_raw_usage_fallback():
    """流式聚合缺 usage_metadata 时回退 serialized.kwargs.usage（OpenAI 字段名）。"""
    path = _tmp_db()
    try:
        rec = UsageRecorder(path, "glm-test", task_id=None)
        gen = _Gen(None, raw_usage={"prompt_tokens": 11, "completion_tokens": 5})
        # _Gen.__getattr__ 会抛 AttributeError，_usage_of 捕获后走 serialized 兜底
        rec.on_llm_end(
            gen,
            serialized={
                "kwargs": {
                    "usage": {
                        "prompt_tokens": 11,
                        "completion_tokens": 5,
                        "prompt_tokens_details": {"cached_tokens": 6},
                    }
                }
            },
        )
        conn = sqlite3.connect(path)
        rows = conn.execute(
            "SELECT input_tokens, output_tokens, cached_tokens FROM usage_log"
        ).fetchall()
        conn.close()
        assert rows == [(11, 5, 6)]
    finally:
        Path(path).unlink(missing_ok=True)


def test_usage_stats_buckets_hour_and_day_and_totals():
    path = _tmp_db()
    try:
        rec = UsageRecorder(path, "m", task_id=None)
        # 同一小时内三次调用：2 次带缓存，1 次不带 → 桶缓存 = 3，requests = 3。
        rec.on_llm_end(_GenWithMsg(_meta(100, 10, 1)))
        rec.on_llm_end(_GenWithMsg(_meta(200, 20, 2)))
        rec.on_llm_end(_GenWithMsg(_meta(300, 30, None)))
        storage = Storage(path)
        now_ms = int(time.time() * 1000)
        day = storage.usage_stats(now_ms - 60_000, now_ms + 60_000, "day")
        hour = storage.usage_stats(now_ms - 60_000, now_ms + 60_000, "hour")
        storage.close()
        for stats in (day, hour):
            assert stats["totals"]["requests"] == 3
            assert stats["totals"]["input_tokens"] == 600
            assert stats["totals"]["output_tokens"] == 60
            assert stats["totals"]["cached_tokens"] == 3
        assert len(day["buckets"]) == 1
        assert day["buckets"][0]["cached_tokens"] == 3
        assert len(hour["buckets"]) == 1
        assert "T" in hour["buckets"][0]["bucket"]
    finally:
        Path(path).unlink(missing_ok=True)


def test_usage_stats_empty_range_zero_totals():
    path = _tmp_db()
    try:
        storage = Storage(path)
        stats = storage.usage_stats(0, 1, "hour")
        storage.close()
        assert stats["totals"] == {
            "requests": 0,
            "input_tokens": 0,
            "output_tokens": 0,
            "cached_tokens": 0,
        }
        assert stats["buckets"] == []
    finally:
        Path(path).unlink(missing_ok=True)


def test_usage_stats_range_filter_excludes_outside():
    path = _tmp_db()
    try:
        conn = sqlite3.connect(path)
        ensure_usage_table(conn)
        # 一条在范围内，一条在范围外。
        conn.execute(
            "INSERT INTO usage_log (ts_ms, task_id, model, input_tokens, output_tokens,"
            " cached_tokens, requests) VALUES (?, NULL, 'm', 10, 5, 0, 1)",
            (int(time.time() * 1000),),
        )
        conn.execute(
            "INSERT INTO usage_log (ts_ms, task_id, model, input_tokens, output_tokens,"
            " cached_tokens, requests) VALUES (?, NULL, 'm', 999, 999, 0, 1)",
            (1000,),
        )
        conn.commit()
        conn.close()
        storage = Storage(path)
        now_ms = int(time.time() * 1000)
        stats = storage.usage_stats(now_ms - 60_000, now_ms + 60_000, "day")
        storage.close()
        assert stats["totals"]["input_tokens"] == 10
    finally:
        Path(path).unlink(missing_ok=True)
