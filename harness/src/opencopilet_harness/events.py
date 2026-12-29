"""事件发射：把 langgraph 流事件映射为协议事件行并输出到 stdout。

设计见 changes/opencopilet-agent-harness/design.md §2.2：
token / tool_call / tool_result / todos_update / subagent_start / subagent_done /
confirm_request / done / error。
"""

from __future__ import annotations

import json
import sys
import threading
from typing import Any

# 多任务并行：多个 chat 在同一进程的执行线程里跑，都往 stdout 写 JSON
# 事件行。「write 行 + flush」不是原子的——不加锁时两个线程的行会交错
# （一行 JSON 里混进另一任务的内容），Rust serde_json 直接解析失败。
# 全部事件输出经此锁串行化；锁粒度是单行事件，不会阻塞到整轮结束。
_emit_lock = threading.Lock()


def emit_line(line: str) -> None:
    """输出一行已经序列化好的协议 JSON（管理动作 result/error、parse error）。

    与 emit 共用同一把锁：管理动作在 asyncio 循环线程输出，chat 的 done /
    error 在线程池线程输出，两类行并发写出也必须按行原子。
    """
    with _emit_lock:
        sys.stdout.write(line if line.endswith("\n") else line + "\n")
        sys.stdout.flush()


def emit(payload: dict[str, Any]) -> None:
    """输出一行事件并立即刷新（Rust 侧按行读取；多线程下按行原子）。"""
    emit_line(json.dumps(payload, ensure_ascii=False))


def event_token(req_id: str, text: str) -> None:
    emit({"type": "token", "id": req_id, "text": text})


def event_info(req_id: str, text: str) -> None:
    """过程信息：GUI 侧进活动日志滚动，不进聊天区（子任务中间输出用）。"""
    emit({"type": "token", "id": req_id, "channel": "info", "text": text})


def event_tool_call(req_id: str, name: str, args: dict[str, Any]) -> None:
    emit({"type": "tool_call", "id": req_id, "name": name, "args": args})


def event_tool_result(req_id: str, name: str, ok: bool, result: str) -> None:
    emit({"type": "tool_result", "id": req_id, "name": name, "ok": ok, "result": result})


def event_todos_update(req_id: str, todos: list[dict[str, str]]) -> None:
    emit({"type": "todos_update", "id": req_id, "todos": todos})


def event_subagent_start(req_id: str, task: str) -> None:
    emit({"type": "subagent_start", "id": req_id, "task": task})


def event_subagent_done(req_id: str, summary: str) -> None:
    emit({"type": "subagent_done", "id": req_id, "summary": summary})


def event_skill_loaded(req_id: str, name: str) -> None:
    emit({"type": "skill_loaded", "id": req_id, "name": name})


def event_router_decision(req_id: str, mode: str, reason: str) -> None:
    """router 判定结果：mode = react | plan。"""
    emit({"type": "router_decision", "id": req_id, "mode": mode, "reason": reason})


def event_plan_created(req_id: str, mode: str, plan: list[dict[str, Any]]) -> None:
    """plan 创建：plan = [{id,title,description,depends_on}]。"""
    emit({"type": "plan_created", "id": req_id, "mode": mode, "plan": plan})


def event_plan_progress(
    req_id: str, sub_id: str, status: str, result_summary: str
) -> None:
    """子任务状态推进：status = running | done | failed。"""
    emit({
        "type": "plan_progress",
        "id": req_id,
        "sub_id": sub_id,
        "status": status,
        "result_summary": result_summary,
    })


def event_review_result(
    req_id: str, ok: bool, gaps: list[str], rounds_left: int
) -> None:
    """验收结论：ok=是否通过；gaps=未达成项；rounds_left=剩余重规划次数。"""
    emit({
        "type": "review_result",
        "id": req_id,
        "ok": ok,
        "gaps": gaps,
        "rounds_left": rounds_left,
    })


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


def args_summary(args: dict[str, Any], limit: int = 160) -> str:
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


def unknown_event_hook(req_id: str) -> str | None:
    """占位：尚未识别的事件类型返回 None（保持扩展点）。"""
    _ = req_id
    return None
