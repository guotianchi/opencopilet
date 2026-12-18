"""agent_factory：把请求装配成 Deep Agents 可执行体与流式运行器。

期 2：模型 + 内置工具 + 本地文件系统 + MCP 直连 + 危险工具确认。
事件发射见 events.py；确认桥见 confirm.py。
"""

from __future__ import annotations

import asyncio
import os
from typing import Any, Dict, List, Optional

from .confirm import ConfirmBridge, DangerousToolConfirmMiddleware
from .events import (
    args_summary,
    event_subagent_done,
    event_subagent_start,
    event_tool_call,
    event_tool_result,
    event_todos_update,
    event_token,
    status_of,
    summarize_content,
)
from .protocol import ChatRequest


def _build_mcp_tools(servers: list):
    """经 langchain-mcp-adapters 直连 streamable-http 服务；失败的服务降级为提示。

    返回 (tools, warnings)；get_tools 是 async，用 asyncio.run 驱动。
    """
    tools: list = []
    if not servers:
        return tools, []
    try:
        from langchain_mcp_adapters.client import MultiServerMCPClient
    except ImportError as e:
        return [], [f"langchain-mcp-adapters 未安装：{e}"]

    connections = {
        s.name: {"url": s.url, "transport": "streamable_http", "headers": s.headers}
        for s in servers
    }
    try:
        client = MultiServerMCPClient(connections)

        async def _collect():
            return await client.get_tools()

        tools = asyncio.run(_collect())
    except Exception as e:  # noqa: BLE001 - 连接失败降级，不中断请求
        return [], [f"连接 MCP 服务失败：{e}"]
    return tools, []


def build_agent(req: ChatRequest, bridge: Optional[ConfirmBridge] = None,
                checkpointer: Any = None):
    """按请求装配 Deep Agent。返回 (agent, warnings)。

    bridge 非空且请求带 dangerous_tools 时挂确认中间件；
    checkpointer 非空时挂 LangGraph SqliteSaver（thread_id=task_id）。
    """
    from langchain_openai import ChatOpenAI
    from langchain.agents.middleware import TodoListMiddleware
    from deepagents import create_deep_agent

    warnings: List[str] = []
    os.makedirs(req.workspace_root, exist_ok=True)
    os.chdir(req.workspace_root)

    llm = ChatOpenAI(
        model=req.model.name,
        base_url=req.model.base_url,
        api_key=req.model.api_key,
        streaming=True,
    )

    mcp_tools, mcp_warnings = _build_mcp_tools(req.mcp_servers)
    warnings.extend(mcp_warnings)

    middleware = [
        # todos 规划：deepagents 0.7 默认栈不含 write_todos，显式挂载
        TodoListMiddleware(),
    ]
    if bridge is not None and req.dangerous_tools:
        middleware.append(
            DangerousToolConfirmMiddleware(
                bridge, frozenset(req.dangerous_tools), float(req.stop.timeout_sec)
            )
        )

    agent = create_deep_agent(
        model=llm,
        tools=mcp_tools,
        system_prompt=(
            "你是 OpenCopilet 助手，可以调用 MCP 工具与文件系统工具完成任务。"
            "接到复杂任务先用 write_todos 拆解清单，逐项推进并保持清单更新。"
        ),
        middleware=middleware,
        checkpointer=checkpointer,
    )
    return agent, warnings


def run_streaming(agent: Any, req: ChatRequest, warnings: List[str]) -> str:
    """流式执行：messages + updates 双模式派生协议事件，返回最终回答。"""
    messages = [{"role": m.role, "content": m.content} for m in req.messages]
    config: Dict[str, Any] = {"recursion_limit": max(4, int(req.stop.max_rounds) * 2)}
    if req.task_id is not None:
        # 持久会话：线程 = task_id，checkpointer 保存完整状态供 task.messages 回放
        config["configurable"] = {"thread_id": str(req.task_id)}

    final_answer = ""
    tool_calls: Dict[str, Dict[str, Any]] = {}  # tool_call_id -> {name, args}
    subagent_seen = False

    for mode, chunk in agent.stream(
        {"messages": messages},
        config=config,
        stream_mode=["messages", "updates"],
    ):
        if mode == "messages":
            msg, meta = chunk
            cls = type(msg).__name__
            # AIMessageChunk：增量文本
            if cls == "AIMessageChunk" or cls.endswith("AIMessageChunk"):
                text = getattr(msg, "content", None)
                if isinstance(text, str) and text:
                    event_token(req.id, text)
                continue
            # ToolMessage：工具结果（经 messages 流拿到最终状态）
            if cls == "ToolMessage":
                name = getattr(msg, "name", "") or ""
                event_tool_result(
                    req.id, name, status_of(msg), summarize_content(getattr(msg, "content", ""))
                )
                continue
            # 完整 AIMessage（无流式分块的模型）：避免与 token 重复，仅记录
            continue

        # mode == "updates"：节点更新，用于 todos / 子 agent / 最终回答
        if not isinstance(chunk, dict):
            continue
        for node_name, update in chunk.items():
            if not isinstance(update, dict):
                continue
            # write_todos 调用 → todos_update
            todos = _extract_todos(update)
            if todos is not None:
                event_todos_update(req.id, todos)
            # task 工具（子 agent）开始/结束
            saw_task = _extract_subagent(update)
            if saw_task is not None:
                if not subagent_seen:
                    event_subagent_start(req.id, saw_task)
                    subagent_seen = True
                else:
                    event_subagent_done(req.id, saw_task)
            # 最终回答：最后一个 AI 消息
            answer = _extract_final_answer(update)
            if answer:
                final_answer = answer

    for warning in warnings:
        # MCP 等装配警告：无 token 流阶段可挂时，作为独立 token 前缀输出由 Rust 打过程行
        event_token(req.id, f"[提示] {warning}\n")
    return final_answer


def _extract_todos(update: Dict[str, Any]) -> Optional[List[Dict[str, str]]]:
    """从节点更新里找 write_todos 的入参清单。"""
    msgs = update.get("messages")
    if not isinstance(msgs, list):
        return None
    for m in msgs:
        if type(m).__name__ not in ("AIMessage", "AIMessageChunk"):
            continue
        for tc in getattr(m, "tool_calls", None) or []:
            if tc.get("name") == "write_todos":
                args = tc.get("args") or {}
                todos = args.get("todos")
                if isinstance(todos, list):
                    return todos
    return None


def _extract_subagent(update: Dict[str, Any]) -> Optional[str]:
    """从节点更新里找 task 工具调用描述（子 agent 委派）。"""
    msgs = update.get("messages")
    if not isinstance(msgs, list):
        return None
    for m in msgs:
        for tc in getattr(m, "tool_calls", None) or []:
            if tc.get("name") == "task":
                desc = (tc.get("args") or {}).get("description") or ""
                return str(desc) or args_summary(tc.get("args") or {})
    return None


def _extract_final_answer(update: Dict[str, Any]) -> str:
    """节点更新里最后一条 AI 消息的文本（无工具调用时视为回答）。"""
    msgs = update.get("messages")
    if not isinstance(msgs, list):
        return ""
    answer = ""
    for m in msgs:
        cls = type(m).__name__
        if cls not in ("AIMessage", "AIMessageChunk"):
            continue
        if getattr(m, "tool_calls", None):
            continue
        content = getattr(m, "content", None)
        if isinstance(content, str) and content.strip():
            answer = content
    return answer
