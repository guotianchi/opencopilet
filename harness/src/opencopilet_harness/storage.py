"""任务存储：sessions.db（tasks 元数据表 + usage_log 用量表 + LangGraph SqliteSaver）。

设计见 design.md §3：thread_id = task_id；task.messages 从 checkpointer
线程状态读出映射为 {role, content}。WAL 模式。
"""

from __future__ import annotations

import json
import os
import sqlite3
import threading
import time
from typing import Any

from langchain_core.runnables import RunnableConfig
from langgraph.checkpoint.sqlite import SqliteSaver

from .usage_recorder import ensure_usage_table


def default_db_path() -> str:
    home = os.environ.get("HOME") or os.path.expanduser("~")
    return os.path.join(home, ".config", "opencopilet", "sessions.db")


class Storage:
    """tasks 元数据 + checkpointer 的组合存储（线程安全：一把锁串行化）。"""

    def __init__(self, path: str | None = None) -> None:
        self.path = path or default_db_path()
        parent = os.path.dirname(self.path)
        if parent:
            os.makedirs(parent, exist_ok=True)
        self._conn = sqlite3.connect(self.path, check_same_thread=False)
        self._conn.execute("PRAGMA journal_mode = WAL")
        self._conn.execute(
            "CREATE TABLE IF NOT EXISTS tasks ("
            " id INTEGER PRIMARY KEY,"
            " title TEXT NOT NULL,"
            " created_at INTEGER NOT NULL,"
            " model_name TEXT,"
            " execution_mode TEXT NOT NULL DEFAULT 'auto')"
        )
        # 已有库平滑迁移：缺列则补，旧任务默认「自动」。
        cols = {r[1] for r in self._conn.execute("PRAGMA table_info(tasks)").fetchall()}
        if "execution_mode" not in cols:
            self._conn.execute(
                "ALTER TABLE tasks ADD COLUMN execution_mode TEXT NOT NULL DEFAULT 'auto'"
            )
        ensure_usage_table(self._conn)
        self._conn.commit()
        self._lock = threading.Lock()
        self.checkpointer = SqliteSaver(self._conn)

    # ---------- tasks 表 ----------

    def next_task_id(self) -> int:
        with self._lock, self._conn:
            row = self._conn.execute("SELECT COALESCE(MAX(id), 0) FROM tasks").fetchone()
            return int(row[0]) + 1

    def create_task(
        self, title: str, model_name: str | None = None, execution_mode: str = "auto"
    ) -> dict[str, Any]:
        task_id = self.next_task_id()
        now = int(time.time())
        with self._lock, self._conn:
            self._conn.execute(
                "INSERT INTO tasks (id, title, created_at, model_name, execution_mode)"
                " VALUES (?, ?, ?, ?, ?)",
                (task_id, title, now, model_name, execution_mode),
            )
        return {
            "id": task_id,
            "title": title,
            "created_at": now,
            "model_name": model_name,
            "execution_mode": execution_mode,
        }

    def list_tasks(self) -> list[dict[str, Any]]:
        with self._lock:
            rows = self._conn.execute(
                "SELECT id, title, created_at, model_name, execution_mode"
                " FROM tasks ORDER BY id ASC"
            ).fetchall()
        return [
            {
                "id": r[0],
                "title": r[1],
                "created_at": r[2],
                "model_name": r[3],
                "execution_mode": r[4],
            }
            for r in rows
        ]

    def get_task(self, task_id: int) -> dict[str, Any] | None:
        with self._lock:
            row = self._conn.execute(
                "SELECT id, title, created_at, model_name, execution_mode"
                " FROM tasks WHERE id = ?",
                (task_id,),
            ).fetchone()
        if row is None:
            return None
        return {
            "id": row[0],
            "title": row[1],
            "created_at": row[2],
            "model_name": row[3],
            "execution_mode": row[4],
        }

    def set_model(self, task_id: int, model_name: str | None) -> bool:
        with self._lock, self._conn:
            cur = self._conn.execute(
                "UPDATE tasks SET model_name = ? WHERE id = ?", (model_name, task_id)
            )
        return cur.rowcount > 0

    def set_mode(self, task_id: int, execution_mode: str) -> bool:
        from .orchestrator import EXECUTION_MODES

        if execution_mode not in EXECUTION_MODES:
            return False
        with self._lock, self._conn:
            cur = self._conn.execute(
                "UPDATE tasks SET execution_mode = ? WHERE id = ?", (execution_mode, task_id)
            )
        return cur.rowcount > 0

    def rename(self, task_id: int, title: str) -> bool:
        """重命名任务标题（GUI 双击标题改名的持久化路径）。"""
        with self._lock, self._conn:
            cur = self._conn.execute(
                "UPDATE tasks SET title = ? WHERE id = ?", (title, task_id)
            )
        return cur.rowcount > 0

    def delete_task(self, task_id: int) -> bool:
        """删除任务：元数据 + 该 thread 的全部 checkpoint / writes。

        只删 tasks 会留下孤儿 checkpoint；新建任务时 next_task_id 复用同一
        id，就会读到已删任务的对话历史。
        """
        with self._lock, self._conn:
            cur = self._conn.execute("DELETE FROM tasks WHERE id = ?", (task_id,))
            for table in self._checkpoint_tables():
                self._conn.execute(
                    f"DELETE FROM {table} WHERE thread_id = ?", (str(task_id),)
                )
        return cur.rowcount > 0

    def _checkpoint_tables(self) -> list[str]:
        """当前库里实际存在的 checkpoint 相关表（老库无 checkpoint_writes）。"""
        rows = self._conn.execute(
            "SELECT name FROM sqlite_master WHERE type = 'table'"
        ).fetchall()
        names = {r[0] for r in rows}
        return [t for t in ("checkpoints", "writes", "checkpoint_writes") if t in names]

    def purge_orphan_checkpoints(self) -> int:
        """清理 tasks 表里已不存在的 thread（历史遗留孤儿数据）；返回删除条数。"""
        with self._lock, self._conn:
            rows = self._conn.execute(
                "SELECT DISTINCT thread_id FROM checkpoints"
            ).fetchall()
            alive = {
                str(r[0])
                for r in self._conn.execute("SELECT id FROM tasks").fetchall()
            }
            tables = self._checkpoint_tables()
            removed = 0
            for (thread_id,) in rows:
                if thread_id in alive:
                    continue
                for table in tables:
                    self._conn.execute(
                        f"DELETE FROM {table} WHERE thread_id = ?", (thread_id,)
                    )
                removed += 1
            return removed

    # ---------- messages（经 checkpointer 线程状态） ----------

    @staticmethod
    def _thread_config(task_id: int) -> RunnableConfig:
        return {"configurable": {"thread_id": str(task_id)}}

    def load_messages(self, task_id: int) -> list[dict[str, str]]:
        """从 checkpointer 读线程状态，映射为 [{role, content}]。

        get_tuple 的 channel_values 不含已恢复消息（通道反序列化需图谱定义），
        用带 MessagesState 的临时图编译 checkpointer 后经 get_state 读取。
        """
        cfg = self._thread_config(task_id)
        with self._lock:
            if self.checkpointer.get_tuple(cfg) is None:
                return []
        from langgraph.graph import END, START, MessagesState, StateGraph

        # MessagesState 的通道名与 deepagents 图一致（messages）；普通 dict 无通道
        g = StateGraph(MessagesState)
        g.add_node("reader", lambda state: {})
        g.add_edge(START, "reader")
        g.add_edge("reader", END)
        with self._lock:
            app = g.compile(checkpointer=self.checkpointer)
            state = app.get_state(cfg)
        messages = (state.values or {}).get("messages") or []
        out: list[dict[str, str]] = []
        for m in messages:
            cls = type(m).__name__
            if cls == "HumanMessage":
                out.append({"role": "user", "content": str(getattr(m, "content", ""))})
            elif cls == "AIMessage":
                content = getattr(m, "content", "")
                if isinstance(content, list):  # 多模态块转文本
                    content = "".join(
                        b.get("text", "") for b in content if isinstance(b, dict)
                    )
                if str(content).strip():
                    out.append({"role": "assistant", "content": str(content)})
            # ToolMessage 等过程消息不回放
        return out

    def update_last_answer(self, task_id: int, answer: str) -> bool:
        """覆写线程里最后一条 AIMessage 的内容（GUI 回写文件标记行用）。

        run_turn 在 done 时把 `[文件: 路径]` 标记附到最终回答尾部，但此时
        Python 侧（react 模式的内层 deepagent / plan 模式的 _persist_exchange）
        已把不带标记的回答落库。这里用同 id 消息经 add_messages 的 upsert
        语义原地替换，消息位置与其余内容不变。
        """
        from langchain_core.messages import AIMessage

        cfg = self._thread_config(task_id)
        with self._lock:
            if self.checkpointer.get_tuple(cfg) is None:
                return False
        from langgraph.graph import END, START, MessagesState, StateGraph

        last: Any = None
        with self._lock:
            g = StateGraph(MessagesState)
            g.add_node("reader", lambda state: {})
            g.add_edge(START, "reader")
            g.add_edge("reader", END)
            app = g.compile(checkpointer=self.checkpointer)
            state = app.get_state(cfg)
            for m in reversed((state.values or {}).get("messages") or []):
                if type(m).__name__ == "AIMessage":
                    last = m
                    break
        if last is None or str(getattr(last, "content", "")).strip() == answer.strip():
            return last is not None

        with self._lock:
            g2 = StateGraph(MessagesState)
            g2.add_node("w", lambda state: {"messages": [AIMessage(content=answer, id=last.id)]})
            g2.add_edge(START, "w")
            g2.add_edge("w", END)
            app2 = g2.compile(checkpointer=self.checkpointer)
            app2.invoke({"messages": []}, cfg)
        return True

    def close(self) -> None:
        with self._lock:
            try:
                self._conn.close()
            except sqlite3.Error:
                pass

    # ---------- usage_log（模型用量统计，写入方是 usage_recorder） ----------

    def usage_stats(self, start_ms: int, end_ms: int, granularity: str) -> dict[str, Any]:
        """按时间范围聚合用量：totals + 按「hour/day」分桶的时间序列。

        桶按本地时区划分（datetime(ts, 'localtime')）；granularity 非法按 day。
        cached_tokens 为 NULL（端点未上报）的行不计入缓存聚合，缓存序列该桶为 null。
        """
        bucket = (
            "strftime('%Y-%m-%dT%H:00:00', ts_ms / 1000, 'unixepoch', 'localtime')"
            if granularity == "hour"
            else "strftime('%Y-%m-%dT00:00:00', ts_ms / 1000, 'unixepoch', 'localtime')"
        )
        with self._lock:
            totals = self._conn.execute(
                "SELECT COALESCE(SUM(requests), 0), COALESCE(SUM(input_tokens), 0),"
                " COALESCE(SUM(output_tokens), 0), COALESCE(SUM(cached_tokens), 0)"
                " FROM usage_log WHERE ts_ms >= ? AND ts_ms <= ?",
                (start_ms, end_ms),
            ).fetchone()
            buckets = self._conn.execute(
                f"SELECT {bucket} AS b, COALESCE(SUM(requests), 0),"
                " COALESCE(SUM(input_tokens), 0), COALESCE(SUM(output_tokens), 0),"
                " COALESCE(SUM(cached_tokens), 0), SUM(cached_tokens IS NOT NULL)"
                " FROM usage_log WHERE ts_ms >= ? AND ts_ms <= ? GROUP BY b ORDER BY b",
                (start_ms, end_ms),
            ).fetchall()
        return {
            "granularity": granularity,
            "totals": {
                "requests": int(totals[0]),
                "input_tokens": int(totals[1]),
                "output_tokens": int(totals[2]),
                "cached_tokens": int(totals[3]),
            },
            "buckets": [
                {
                    "bucket": str(r[0]),
                    "requests": int(r[1]),
                    "input_tokens": int(r[2]),
                    "output_tokens": int(r[3]),
                    # 该桶所有行都未上报缓存：cached=null，GUI 按缺省处理
                    "cached_tokens": int(r[4]) if r[5] else None,
                }
                for r in buckets
            ],
        }


def row_to_dict(payload: Any) -> Any:
    """管理动作负载的宽松 JSON 解析（字符串或已是 dict）。"""
    if isinstance(payload, str):
        try:
            return json.loads(payload)
        except json.JSONDecodeError:
            return {}
    return payload or {}
