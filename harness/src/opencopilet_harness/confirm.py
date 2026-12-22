"""危险工具确认：AgentMiddleware 拦截工具调用，确认请求经 stdout 挂起、stdin 回传。

设计见 design.md §3 confirm.py：
- 名单命中（request.dangerous_tools）时发 confirm_request 事件并阻塞等 confirm_response；
- 超时（stop.timeout_sec）视为拒绝；
- 确认往返的行协议由 __main__ 的读线程解析。
"""

from __future__ import annotations

import queue
import threading
import time
from typing import Any

from langchain.agents.middleware.types import AgentMiddleware

from .events import args_summary, event_confirm_request


class ConfirmBridge:
    """confirm_request / confirm_response 的跨线程桥。

    __main__ 的 stdin 读线程把响应放入 `responses`；执行线程在 `ask`
    里发事件后阻塞等待。confirm_id 单调递增。
    """

    def __init__(self, req_id: str) -> None:
        self.req_id = req_id
        self._counter = 0
        self._lock = threading.Lock()
        self.responses: "queue.Queue[tuple[str, bool]]" = queue.Queue()

    def push_response(self, confirm_id: str, allow: bool) -> None:
        self.responses.put((confirm_id, allow))

    def next_response(self, timeout: float) -> tuple[str, bool] | None:
        try:
            return self.responses.get(timeout=timeout)
        except queue.Empty:
            return None


class DangerousToolConfirmMiddleware(AgentMiddleware):
    """`name in dangerous_tools` 的工具调用先确认再执行；拒绝返回错误 ToolMessage。"""

    @property
    def name(self) -> str:
        return "dangerous_tool_confirm"

    def __init__(self, bridge: ConfirmBridge, dangerous: frozenset[str], timeout_sec: float) -> None:
        self._bridge = bridge
        self._dangerous = dangerous
        self._timeout = timeout_sec

    def _ask(self, name: str, args: dict[str, Any]) -> bool:
        with self._bridge._lock:
            self._bridge._counter += 1
            confirm_id = f"c{self._bridge._counter}"
        event_confirm_request(self._bridge.req_id, confirm_id, f"{name}: {args_summary(args)}")
        got = self._bridge.next_response(timeout=self._timeout)
        if got is None:
            return False  # 超时视为拒绝
        _cid, allow = got
        return allow

    def _rejection(self, name: str, tool_call_id: str) -> Any:
        from langchain_core.messages import ToolMessage

        return ToolMessage(
            content=f"用户拒绝执行危险工具 {name}。",
            tool_call_id=tool_call_id or "",
            name=name,
            status="error",
        )

    def wrap_tool_call(self, request: Any, handler: Any) -> Any:
        name = request.tool_call["name"]
        if name not in self._dangerous:
            return handler(request)
        if not self._ask(name, request.tool_call.get("args") or {}):
            return self._rejection(name, request.tool_call["id"] or "")
        return handler(request)

    async def awrap_tool_call(self, request: Any, handler: Any) -> Any:
        # 协议层是同步 stdin 读线程；异步路径复用同步桥（阻塞点在执行线程）。
        return self.wrap_tool_call(request, handler)
