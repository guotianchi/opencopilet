"""orchestrator：外层 LangGraph 状态机（Router/Planner/Executor/Reviewer/Replanner）。

设计见 changes/opencopilet-agent-orchestration/proposal.md：
- v1 同步串行执行；子任务 deepagent 用 MemorySaver（不持久化），仅主图落 sessions.db
- router 解析失败兜底 react；replanner 上限 2 次，到顶诚实交付差距报告
- 事件：router_decision / plan_created / plan_progress / review_result（events.py）
- 内层执行完全复用 agent_factory.build_agent + run_streaming（skill/MCP/确认桥不回归）
"""

from __future__ import annotations

import json
import sys
from typing import Any, cast

from langchain_core.runnables import RunnableConfig
from langgraph.graph import END, START, StateGraph
from typing_extensions import TypedDict

from .agent_factory import _usage_callbacks, build_agent, run_streaming
from .cancellation import check_cancelled
from .events import (
    event_plan_created,
    event_plan_progress,
    event_review_result,
    event_router_decision,
)
from .protocol import ChatRequest, ChatMessage

# 执行模式：auto=router 判定；fast=跳过 router 直入 react_direct；extreme=跳过 router 直入 planner
EXECUTION_MODES = frozenset({"fast", "auto", "extreme"})

# 重规划安全阀：验收失败最多重规划次数
MAX_REPLAN_ROUNDS = 2

# router/planner/reviewer/replanner 的结构化调用轮次上限（防 LLM 顽固输出坏 JSON）
_STRUCT_MAX_ATTEMPTS = 2


class OrchestState(TypedDict, total=False):
    """外层图状态。

    - task：用户原始任务文本
    - mode：react | plan（router 产出）
    - plan：子任务列表 [{id,title,description,depends_on}]
    - sub_results：{sub_id: result_summary}（executor 累积）
    - failed_subs：{sub_id: gaps 描述}（reviewer/replanner 用）
    - review：最近一次验收 {"pass": bool, "gaps": [str]}
    - replan_rounds：已重规划次数
    - final_answer：交付文本
    """

    task: str
    mode: str
    router_reason: str
    plan: list[dict[str, Any]]
    sub_results: dict[str, str]
    failed_subs: dict[str, str]
    review: dict[str, Any]
    replan_rounds: int
    final_answer: str


def _llm_text(req: ChatRequest, system: str, user: str) -> str:
    """非流式 LLM 自由文本调用：返回原始文本，失败返回空串。

    供 synthesizer 等不需要结构化 JSON 的环节使用；每次调用独立会话。
    """
    from langchain_core.messages import HumanMessage, SystemMessage
    from langchain_openai import ChatOpenAI
    from pydantic import SecretStr

    try:
        llm = ChatOpenAI(
            model=req.model.name,
            base_url=req.model.base_url,
            api_key=SecretStr(req.model.api_key),
            streaming=False,
            temperature=0.3,
            max_tokens=8192,  # 长清单/长方案场景防模型侧截断
            timeout=max(30, int(req.stop.timeout_sec)),  # 防端点 hang 死整轮
            callbacks=_usage_callbacks(req),  # 非流式调用同样计用量
        )
        resp = llm.invoke([
            SystemMessage(content=system),
            HumanMessage(content=user),
        ])
        return str(resp.content).strip()
    except Exception as e:  # noqa: BLE001 - 总结失败由调用方兜底
        print(f"[synthesizer] 总结生成失败：{e}", file=sys.stderr)  # noqa: T201
        return ""


def _llm_json(req: ChatRequest, system: str, user: str) -> dict[str, Any] | None:
    """非流式 LLM 结构化调用：返回解析后的 JSON，失败返回 None。

    用独立的最小 ChatOpenAI（streaming=False）+ JSON 提示；最多尝试
    _STRUCT_MAX_ATTEMPTS 次。每次调用独立会话，不进任何 checkpointer。
    """
    from langchain_core.messages import HumanMessage, SystemMessage
    from langchain_openai import ChatOpenAI
    from pydantic import SecretStr

    llm = ChatOpenAI(
        model=req.model.name,
        base_url=req.model.base_url,
        api_key=SecretStr(req.model.api_key),
        streaming=False,
        temperature=0,
        timeout=max(30, int(req.stop.timeout_sec)),  # 防端点 hang 死整轮
        callbacks=_usage_callbacks(req),  # 非流式调用同样计用量
    )
    for _ in range(_STRUCT_MAX_ATTEMPTS):
        try:
            resp = llm.invoke([
                SystemMessage(content=system),
                HumanMessage(content=user),
            ])
            text = str(resp.content).strip()
            # 容错 markdown 代码围栏
            if text.startswith("```"):
                text = text.strip("`")
                if text.startswith("json"):
                    text = text[4:]
            start, end = text.find("{"), text.rfind("}")
            if start < 0 or end <= start:
                continue
            return json.loads(text[start : end + 1])
        except Exception:  # noqa: BLE001 - 结构化调用失败一律走兜底
            continue
    return None


def _subtask_req(req: ChatRequest, task_text: str) -> ChatRequest:
    """子任务请求：同 req.id（确认桥/事件路由复用），隔离消息，MemorySaver。"""
    return ChatRequest(
        id=req.id,
        model=req.model,
        messages=[ChatMessage(role="user", content=task_text)],
        workspace_root=req.workspace_root,
        mcp_servers=req.mcp_servers,
        dangerous_tools=req.dangerous_tools,
        stop=req.stop,
        task_id=None,  # 子任务不持久化（MemorySaver），GUI 回放看 plan_progress
        action="chat",
        pinned_skills=req.pinned_skills,
    )


# ---------------- 节点 ----------------


def router_node(state: OrchestState, req: ChatRequest) -> dict[str, Any]:
    """判定 plan/react；解析失败兜底 react（宁可少规划不可不干活）。

    用户显式选择了执行模式（fast / extreme）时直接短路返回对应 mode，
    不调用 LLM；图结构保持恒定（START → router），模式只影响节点内输出。
    """
    if req.execution_mode == "fast":
        mode, reason = "react", "用户选择「快速」，跳过路由"
        event_router_decision(req.id, mode, reason)
        return {"mode": mode, "router_reason": reason}
    if req.execution_mode == "extreme":
        mode, reason = "plan", "用户选择「极致」，跳过路由"
        event_router_decision(req.id, mode, reason)
        return {"mode": mode, "router_reason": reason}

    decision = _llm_json(
        req,
        "你是任务路由器。判断用户任务是简单任务还是复杂任务。"
        "简单任务：单一目标、一步可完成、无需多阶段产出。"
        "复杂任务：多步骤、多产出物、需要先拆解再逐项执行。"
        '只输出 JSON：{"mode": "react"|"plan", "reason": "一句话理由"}',
        state.get("task", ""),
    )
    mode = "react"
    reason = "router 不可用，兜底直接执行"
    if isinstance(decision, dict) and decision.get("mode") in ("react", "plan"):
        mode = str(decision["mode"])
        reason = str(decision.get("reason", ""))
    event_router_decision(req.id, mode, reason)
    return {"mode": mode, "router_reason": reason}


def planner_node(
    state: OrchestState, req: ChatRequest, bridge: Any = None, checkpointer: Any = None
) -> dict[str, Any]:
    """拆解子任务；解析失败重试一次（_llm_json 内），仍失败兜底单任务直出。"""
    plan = _llm_json(
        req,
        "你是任务规划器。把任务拆成可独立执行、可验收的子任务列表。"
        '只输出 JSON：{"plan": [{"id": "s1", "title": "短标题", '
        '"description": "要做什么与验收标准", "depends_on": ["前置子任务 id"]}]}。'
        "子任务数量控制在 2-6 个；id 用 s1/s2/…递增；无依赖则 depends_on 为空数组。",
        state.get("task", ""),
    )
    plan_list = plan.get("plan") if isinstance(plan, dict) else None
    # 兜底：单任务直出（等价 react 路径），避免规划失败卡死。
    # planner→deliver 边上 plan 为空即直通；final_answer 在此就地执行填入。
    if not isinstance(plan_list, list) or not plan_list:
        event_plan_created(req.id, "plan", [])
        # 兜底直通同样要落库：否则这轮对话重启后消失。
        agent, warnings = build_agent(req, bridge, checkpointer=checkpointer)
        answer = run_streaming(agent, req, warnings)
        return {"plan": [], "mode": "react", "final_answer": answer or ""}
    normalized: list[dict[str, Any]] = []
    for i, item in enumerate(plan_list[:6], start=1):
        if not isinstance(item, dict):
            continue
        normalized.append({
            "id": str(item.get("id") or f"s{i}"),
            "title": str(item.get("title") or f"子任务 {i}"),
            "description": str(item.get("description") or ""),
            "depends_on": [str(d) for d in (item.get("depends_on") or [])],
        })
    if not normalized:
        event_plan_created(req.id, "plan", [])
        return {"plan": [], "mode": "react"}
    event_plan_created(req.id, "plan", normalized)
    return {"plan": normalized}


def _summarize_context(state: OrchestState, current: dict[str, Any]) -> str:
    """子任务隔离上下文：原始任务 + plan 全文 + 本子任务 + 前序结果摘要。"""
    plan_lines = [
        f"- {s['id']} {s['title']}：{s['description']}"
        + (f"（依赖：{','.join(s['depends_on'])}）" if s["depends_on"] else "")
        for s in state.get("plan", [])
    ]
    prior = [
        f"{sid}（{state.get('plan', [])[_idx_of(state, sid)]['title']}）的结果：{res}"
        for sid, res in state.get("sub_results", {}).items()
        if sid != current["id"]
    ]
    parts = [
        f"总体任务：{state['task']}",
        "任务计划：\n" + "\n".join(plan_lines),
        f"你负责的子任务【{current['id']}】{current['title']}：\n{current['description']}",
        "只需完成你负责的子任务，不要越界做其他子任务的事。",
    ]
    if prior:
        parts.append("前序子任务已完成的结果（供参考，勿重复执行）：\n" + "\n".join(prior))
    return "\n\n".join(parts)


def _idx_of(state: OrchestState, sub_id: str) -> int:
    for i, s in enumerate(state.get("plan", [])):
        if s["id"] == sub_id:
            return i
    return 0


def executor_node(state: OrchestState, req: ChatRequest, bridge: Any, _checkpointer: Any):
    """串行执行全部子任务（v1）；每个子任务独立 deepagent + MemorySaver。

    子任务的 token 流走 info 通道（活动日志滚动），不在聊天区展示；
    聊天区只出现 synthesizer 的最终统一结论。

    返回更新 dict；事件逐子任务发射（running/done/failed）。
    """
    sub_results: dict[str, str] = dict(state.get("sub_results") or {})
    for sub in state.get("plan", []):
        # 子任务边界响应停止：抛 TurnCancelled 静默中止本轮（子任务不落库）。
        check_cancelled(req.id)
        event_plan_progress(req.id, sub["id"], "running", "")
        sub_req = _subtask_req(req, _summarize_context(state, sub))
        try:
            agent, warnings = build_agent(sub_req, bridge, checkpointer=None)
            answer = run_streaming(agent, sub_req, warnings, token_channel="info")
            sub_results[sub["id"]] = (answer or "").strip() or "（无输出）"
            event_plan_progress(req.id, sub["id"], "done", sub_results[sub["id"]][:200])
        except Exception as e:  # noqa: BLE001 - 单子任务失败不拖垮整体
            sub_results[sub["id"]] = ""
            event_plan_progress(req.id, sub["id"], "failed", f"执行失败：{e}")
    return {"sub_results": sub_results}


def synthesizer_node(state: OrchestState, req: ChatRequest) -> dict[str, Any]:
    """把各子任务结果合成为一份面向用户的完整统一结论（LLM 生成）。"""
    sub_lines = []
    for sub in state.get("plan", []):
        res = state.get("sub_results", {}).get(sub["id"], "")
        sub_lines.append(f"### {sub['title']}\n{res or '（执行失败，无结果）'}")
    summary = _llm_text(
        req,
        "你是交付总结者。根据总体任务与各子任务的执行结果，为用户写一份"
        "完整、连贯的最终结论（markdown）：直接回答总体任务，整合各子任务"
        "的关键产出，不要逐个罗列子任务标题，不要提及执行过程，只给结论与"
        "用户需要的完整内容。",
        f"总体任务：{state.get('task', '')}\n\n各子任务结果：\n"
        + "\n\n".join(sub_lines),
    )
    final = summary.strip()
    if not final:
        # 总结失败兜底：退回机械拼接，保证用户总能拿到内容。
        final = _compose_answer(state)
    return {"final_answer": final}


def reviewer_node(state: OrchestState, req: ChatRequest) -> dict[str, Any]:
    """LLM 自评：pass 交付；fail 转 replanner。gaps 同时记录失败子任务。

    喂完整子任务结果（此前截 400 字导致验收员永远无法核验清单完整性，
    误判 gaps 触发无意义重规划循环）。
    """
    sub_lines = []
    for sub in state.get("plan", []):
        res = state.get("sub_results", {}).get(sub["id"], "")
        failed = not res.strip()
        sub_lines.append(
            f"[{sub['id']}] {sub['title']}：{'（执行失败）' if failed else res}"
        )
    rounds_left = MAX_REPLAN_ROUNDS - int(state.get("replan_rounds") or 0)
    verdict = _llm_json(
        req,
        "你是验收员。对照总体任务与各子任务结果，判断任务是否已按要求完成。"
        '只输出 JSON：{"pass": true|false, "gaps": ["未达成或偏差点"]}。'
        "pass=false 时 gaps 必须具体、可执行（指出缺什么/错什么），不要泛泛而谈。"
        "子任务结果会全文提供：只要结果内容确实满足要求（如清单数量、完整性达标），"
        "即使呈现风格与你的偏好不同，也应判 pass；不要凭猜测质疑未展示的内容。",
        f"总体任务：{state.get('task', '')}\n\n各子任务结果：\n" + "\n".join(sub_lines),
    )
    passed = bool(isinstance(verdict, dict) and verdict.get("pass") is True)
    gaps = (
        [str(g) for g in verdict.get("gaps", []) if str(g).strip()]
        if isinstance(verdict, dict)
        else ["验收不可用（LLM 输出无法解析），按未通过处理"]
    )
    event_review_result(req.id, passed, gaps, max(0, rounds_left - (0 if passed else 1)))
    return {
        "review": {"pass": passed, "gaps": gaps},
        "failed_subs": {
            s["id"]: "执行失败" for s in state.get("plan", [])
            if not state.get("sub_results", {}).get(s["id"], "").strip()
        },
    }


def replanner_node(state: OrchestState, req: ChatRequest) -> dict[str, Any]:
    """增量重规划：保留已完成结果，针对 gaps 追加/修正子任务。"""
    rounds = int(state.get("replan_rounds") or 0) + 1
    done_lines = [
        f"[{s['id']}] {s['title']} → {(state.get('sub_results', {}) or {}).get(s['id'], '')}"
        for s in state.get("plan", [])
        if state.get("sub_results", {}).get(s["id"], "").strip()
    ]
    gaps = state.get("review", {}).get("gaps", [])
    new_plan = _llm_json(
        req,
        "你是重规划器。验收发现以下未达成项，在保留已完成成果的前提下，"
        "生成一份修正后的完整子任务计划（已完成且达标的子任务可原样保留，"
        "新增或修正的子任务写清楚要补什么）。"
        '只输出 JSON：{"plan": [{"id","title","description","depends_on"}]}，id 用 r1/r2/… 递增。',
        f"总体任务：{state.get('task', '')}\n\n已完成成果：\n" + ("\n".join(done_lines) or "（无）")
        + "\n\n未达成项（gaps）：\n" + "\n".join(f"- {g}" for g in gaps),
    )
    plan_list = new_plan.get("plan") if isinstance(new_plan, dict) else None
    if not isinstance(plan_list, list) or not plan_list:
        # 重规划失败：保持原 plan 再试一轮（executor 会重跑失败子任务）
        return {"replan_rounds": rounds}
    normalized: list[dict[str, Any]] = []
    for i, item in enumerate(plan_list[:6], start=1):
        if not isinstance(item, dict):
            continue
        normalized.append({
            "id": str(item.get("id") or f"r{i}"),
            "title": str(item.get("title") or f"修正子任务 {i}"),
            "description": str(item.get("description") or ""),
            "depends_on": [str(d) for d in (item.get("depends_on") or [])],
        })
    event_plan_created(req.id, "plan", normalized)
    return {"plan": normalized, "sub_results": {}, "replan_rounds": rounds}


def deliver_node(state: OrchestState) -> dict[str, Any]:
    """交付：synthesizer 已产出统一结论；到顶未验收通过时附差距报告。"""
    review = state.get("review") or {}
    if review.get("pass") or state.get("mode") == "react":
        final = state.get("final_answer") or _compose_answer(state)
        return {"final_answer": final}
    gaps = "\n".join(f"- {g}" for g in review.get("gaps", []))
    body = _compose_answer(state)
    final = (
        f"{body}\n\n---\n⚠ 以下目标经 {MAX_REPLAN_ROUNDS} 次重规划仍未完全达成，"
        f"需人工确认：\n{gaps}"
    )
    return {"final_answer": final}


def _compose_answer(state: OrchestState) -> str:
    """把子任务结果拼成最终交付文本（react 模式或 plan 模式通用）。"""
    if state.get("mode") == "react" or len(state.get("plan") or []) == 0:
        return state.get("final_answer") or ""
    lines = []
    for sub in state.get("plan", []):
        res = state.get("sub_results", {}).get(sub["id"], "")
        lines.append(f"### {sub['title']}\n{res or '（执行失败，见差距报告）'}")
    return "\n\n".join(lines)


# ---------------- 图装配 ----------------


def run_orchestration(req: ChatRequest, bridge: Any, checkpointer: Any) -> str:
    """入口：构建外层图并流式驱动到交付，返回最终回答。

    内层子任务的 token/tool 事件由 run_streaming 直接发射（同 req.id），
    外层节点事件（router/plan/review）在各节点内发射。

    持久化分工：外层图不挂 checkpointer（它只有 OrchestState 编排字段，
    无人跨请求读取，挂上只会堆无用 checkpoint 并复用 thread 污染历史）；
    对话历史由内层 deepagent 挂 checkpointer 写入 messages 通道。
    """
    # 浏览器会话键 = 任务身份（task_id，单次模式回落 req.id）：本线程内
    # 所有 browser_* 工具路由到该任务的独立 Chromium 会话，并行任务互不
    # 干扰；回合结束 finally 清除，防线程池复用串线。
    from . import browser_tools

    browser_tools.set_session_key(str(req.task_id if req.task_id is not None else req.id))
    try:
        return _run_orchestration_inner(req, bridge, checkpointer)
    finally:
        browser_tools.clear_session_key()


def _run_orchestration_inner(req: ChatRequest, bridge: Any, checkpointer: Any) -> str:
    # 持久会话才有对话存储需求；thread_id 由 build_agent 内部按 req.task_id 设定。
    conversation_checkpointer = checkpointer if req.task_id is not None else None

    g = StateGraph(OrchestState)
    g.add_node("router", lambda state: router_node(cast(OrchestState, state), req))
    g.add_node(
        "planner",
        lambda state: planner_node(
            cast(OrchestState, state), req, bridge, conversation_checkpointer
        ),
    )
    g.add_node("executor", lambda state: executor_node(cast(OrchestState, state), req, bridge, checkpointer))
    g.add_node(
        "synthesizer",
        lambda state: synthesizer_node(cast(OrchestState, state), req),
    )
    g.add_node("reviewer", lambda state: reviewer_node(cast(OrchestState, state), req))
    g.add_node("replanner", lambda state: replanner_node(cast(OrchestState, state), req))
    g.add_node(
        "react_direct",
        lambda state: _react_direct_node(
            cast(OrchestState, state), req, bridge, conversation_checkpointer
        ),
    )
    g.add_node("deliver", deliver_node)

    # 图结构恒定：入口边永远是 START → router；执行模式（fast / extreme）
    # 由 router_node 短路产出对应 mode，不改变图拓扑。
    g.add_edge(START, "router")
    g.add_conditional_edges(
        "router",
        lambda s: "react_direct" if s["mode"] == "react" else "planner",
    )
    # planner 兜底（plan 为空）等价 react：直接单任务直出，不经 executor/reviewer
    g.add_conditional_edges(
        "planner",
        lambda s: "deliver" if not s.get("plan") else "executor",
    )
    g.add_edge("executor", "synthesizer")
    g.add_edge("synthesizer", "reviewer")
    g.add_conditional_edges(
        "reviewer",
        lambda s: "deliver" if (s.get("review") or {}).get("pass") else "replanner",
    )
    g.add_conditional_edges(
        "replanner",
        # 轮次已达上限：不再回 executor，直接诚实交付（< 严格小于防多跑一轮）
        lambda s: "executor" if int(s.get("replan_rounds") or 0) < MAX_REPLAN_ROUNDS else "deliver",
    )
    g.add_edge("react_direct", "deliver")
    g.add_edge("deliver", END)

    # 流启动前先查一次：取消先于执行到达时不装配图（纯内存操作，开销极小，
    # 与 run_streaming 的检查点语义保持一致）。
    check_cancelled(req.id)
    app = g.compile(checkpointer=None)
    # 外层图每轮仅约 8-10 步，与内层 deepagents 对齐留足余量。
    config: RunnableConfig = {"recursion_limit": 9999}
    if req.task_id is not None:
        config["configurable"] = {"thread_id": str(req.task_id)}

    final_answer = ""
    for _mode, chunk in app.stream(
        {"task": _first_user_text(req), "replan_rounds": 0},
        config=config,
        stream_mode=["updates"],
    ):
        # 用户停止：外层图节点边界协作式中止（TurnCancelled 静默上抛）。
        check_cancelled(req.id)
        if not isinstance(chunk, dict):
            continue
        for _node, update in chunk.items():
            if isinstance(update, dict) and update.get("final_answer"):
                final_answer = str(update["final_answer"])

    # plan 模式序列化：中间消息不落库（子任务不挂 checkpointer），只把
    # 「本轮用户消息 + 最终统一结论」append 进主 thread 的 messages 通道，
    # 与 react 模式（内层 deepagent 落库）在 task.messages 回放中形态一致。
    if req.task_id is not None and conversation_checkpointer is not None and final_answer:
        _persist_exchange(conversation_checkpointer, str(req.task_id), req, final_answer)
    return final_answer


def _persist_exchange(checkpointer: Any, thread_id: str, req: ChatRequest, answer: str) -> None:
    """把本轮「用户消息 → 最终回答」写进主 thread 的 messages 通道。"""
    from langchain_core.messages import AIMessage, HumanMessage
    from langgraph.graph import END, START, MessagesState, StateGraph

    g = StateGraph(MessagesState)
    g.add_node("w", lambda state: {
        "messages": [
            HumanMessage(content=_first_user_text(req)),
            AIMessage(content=answer),
        ]
    })
    g.add_edge(START, "w")
    g.add_edge("w", END)
    app = g.compile(checkpointer=checkpointer)
    app.invoke(
        {"messages": []},
        config={"configurable": {"thread_id": thread_id}},
    )


def _first_user_text(req: ChatRequest) -> str:
    for m in req.messages:
        if m.role == "user":
            return m.content
    return ""


def _react_direct_node(
    _state: OrchestState, req: ChatRequest, bridge: Any, checkpointer: Any = None
) -> dict[str, Any]:
    """react 模式：单任务直接跑现有 deepagent，结果进 final_answer。

    checkpointer 必须挂到内层 deepagent：对话消息（messages 通道）由它写入，
    外层图只有 OrchestState 字段，存不下对话历史。
    """
    agent, warnings = build_agent(req, bridge, checkpointer=checkpointer)
    answer = run_streaming(agent, req, warnings)
    # react 直连不是子任务：回答全文只经 done 事件发一次。此前把回答塞进
    # plan_progress 的 result_summary，GUI 会把它当 Info 行再显示一遍，
    # 造成同一条回答出现两次。
    event_plan_progress(req.id, "main", "done", "")
    return {"final_answer": answer or ""}
