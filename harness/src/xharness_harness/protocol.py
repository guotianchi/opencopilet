"""stdio 行分隔 JSON 协议：双端单一来源（与 agent/src/harness/protocol.rs 对拍）。

请求（Rust → Python）一行；事件（Python → Rust）逐行输出。未知字段忽略，
向后兼容。事件类型见 design.md §2.2。
"""

from __future__ import annotations

import json
from dataclasses import dataclass, field
from typing import Any


# ---------- 请求模型 ----------


@dataclass
class ModelSpec:
    name: str
    base_url: str
    api_key: str


@dataclass
class McpServerSpec:
    name: str
    url: str
    headers: dict[str, str] = field(default_factory=dict)


@dataclass
class StopConditions:
    max_rounds: int = 50
    timeout_sec: int = 900
    subagent_depth: int = 1


@dataclass
class ChatMessage:
    role: str  # user | assistant
    content: str


@dataclass
class ChatRequest:
    id: str
    model: ModelSpec
    messages: list[ChatMessage] = field(default_factory=list)
    workspace_root: str = "."
    mcp_servers: list[McpServerSpec] = field(default_factory=list)
    dangerous_tools: list[str] = field(default_factory=list)
    stop: StopConditions = field(default_factory=StopConditions)
    task_id: int | None = None
    action: str = "chat"
    payload: dict[str, Any] | None = None
    pinned_skills: list[str] = field(default_factory=list)
    execution_mode: str = "auto"  # fast | auto | extreme


def _parse_request(obj: dict[str, Any]) -> ChatRequest:
    raw_model = obj.get("model") or {}
    model = ModelSpec(
        name=raw_model.get("name", ""),
        base_url=raw_model.get("base_url", ""),
        api_key=raw_model.get("api_key", ""),
    )
    messages = [
        ChatMessage(role=m.get("role", "user"), content=m.get("content", ""))
        for m in obj.get("messages", [])
    ]
    servers = [
        McpServerSpec(name=s.get("name", ""), url=s.get("url", ""), headers=s.get("headers", {}))
        for s in obj.get("mcp_servers", [])
    ]
    stop_raw = obj.get("stop") or {}
    stop = StopConditions(
        max_rounds=int(stop_raw.get("max_rounds", 50)),
        timeout_sec=int(stop_raw.get("timeout_sec", 900)),
        subagent_depth=int(stop_raw.get("subagent_depth", 1)),
    )
    return ChatRequest(
        id=obj.get("id", "req-0"),
        model=model,
        messages=messages,
        workspace_root=obj.get("workspace_root", "."),
        mcp_servers=servers,
        dangerous_tools=list(obj.get("dangerous_tools", [])),
        stop=stop,
        task_id=obj.get("task_id"),
        action=obj.get("action", "chat"),
        payload=obj.get("payload"),
        pinned_skills=list(obj.get("pinned_skills", [])),
        execution_mode=obj.get("execution_mode", "auto"),
    )


def decode_line(line: str) -> ChatRequest:
    """解析一行请求 JSON；管理动作（task.create 等）由调用方按 type 分派。"""
    obj = json.loads(line)
    if obj.get("type") != "request":
        raise ValueError(f"unexpected message type: {obj.get('type')!r}")
    return _parse_request(obj)


# ---------- 事件 ----------


def encode_event(payload: dict[str, Any]) -> str:
    return json.dumps(payload, ensure_ascii=False)


def event_done(req_id: str, answer: str) -> str:
    return encode_event({"type": "done", "id": req_id, "answer": answer})


def event_error(req_id: str, message: str) -> str:
    return encode_event({"type": "error", "id": req_id, "message": message})


def result_ok(req_id: str, data: Any) -> str:
    return encode_event({"type": "result", "id": req_id, "ok": True, "data": data})


def result_err(req_id: str, message: str) -> str:
    return encode_event({"type": "result", "id": req_id, "ok": False, "message": message})
