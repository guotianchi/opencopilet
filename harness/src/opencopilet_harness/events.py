"""事件发射：把 langgraph 流事件映射为协议事件行并输出到 stdout。

设计见 changes/opencopilet-agent-harness/design.md §2.2：
token / tool_call / tool_result / todos_update / subagent_start / subagent_done /
confirm_request / done / error。
"""

from __future__ import annotations

import json
import sys
from typing import Any, Dict, List, Optional


def emit(payload: Dict[str, Any]) -> None:
    """输出一行事件并立即刷新（Rust 侧按行读取）。"""
    sys.stdout.write(json.dumps(payload, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def event_token(req_id: str, text: str) -> None:
    emit({"type": "token", "id": req_id, "text": text})


def event_tool_call(req_id: str, name: str, args: Dict[str, Any]) -> None:
    emit({"type": "tool_call", "id": req_id, "name": name, "args": args})


def event_tool_result(req_id: str, name: str, ok: bool, result: str) -> None:
    emit({"type": "tool_result", "id": req_id, "name": name, "ok": ok, "result": result})


def event_todos_update(req_id: str, todos: List[Dict[str, str]]) -> None:
    emit({"type": "todos_update", "id": req_id, "todos": todos})


def event_subagent_start(req_id: str, task: str) -> None:
    emit({"type": "subagent_start", "id": req_id, "task": task})


def event_subagent_done(req_id: str, summary: str) -> None:
    emit({"type": "subagent_done", "id": req_id, "summary": summary})


def event_confirm_request(req_id: str, confirm_id: str, summary: str) -> None:
    emit({"type": "confirm_request", "id": req_id, "confirm_id": confirm_id, "summary": summary})


def summarize_content(content: Any, limit: int = 300) -> str:
    """把工具结果内容压成短文本（字符串截断，结构化转 JSON）。"""
    if isinstance(content, str):
        text = content
    else:
        try:
            text = json.dumps(content, ensure_ascii=False)
        except (TypeError, ValueError):
            text = str(content)
    text = text.strip()
    if len(text) > limit:
        text = text[:limit] + f"…（共 {len(text)} 字符）"
    return text


def args_summary(args: Dict[str, Any], limit: int = 160) -> str:
    """工具参数的简短摘要（用于过程行）。"""
    try:
        text = json.dumps(args, ensure_ascii=False)
    except (TypeError, ValueError):
        text = str(args)
    if len(text) > limit:
        text = text[:limit] + "…"
    return text


def status_of(message: Any) -> bool:
    """ToolMessage 是否成功（status=error 视为失败）。"""
    return getattr(message, "status", None) != "error"


def unknown_event_hook(req_id: str) -> Optional[str]:
    """占位：尚未识别的事件类型返回 None（保持扩展点）。"""
    _ = req_id
    return None
