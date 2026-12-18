"""OpenCopilet agent harness: Deep Agents 执行核心（期 2：流式/过程/确认）。"""

from .protocol import (
    decode_line,
    encode_event,
    ChatRequest,
    StopConditions,
    ModelSpec,
    McpServerSpec,
    event_done,
    event_error,
    result_ok,
    result_err,
)
from .events import (
    emit,
    event_token,
    event_tool_call,
    event_tool_result,
    event_todos_update,
    event_subagent_start,
    event_subagent_done,
    event_confirm_request,
)
from .confirm import ConfirmBridge, DangerousToolConfirmMiddleware

__all__ = [
    "decode_line",
    "encode_event",
    "ChatRequest",
    "StopConditions",
    "ModelSpec",
    "McpServerSpec",
    "event_done",
    "event_error",
    "result_ok",
    "result_err",
    "emit",
    "event_token",
    "event_tool_call",
    "event_tool_result",
    "event_todos_update",
    "event_subagent_start",
    "event_subagent_done",
    "event_confirm_request",
    "ConfirmBridge",
    "DangerousToolConfirmMiddleware",
]
