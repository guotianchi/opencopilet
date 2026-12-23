"""orchestrator：外层 LangGraph 状态机（Router/Planner/Executor/Reviewer/Replanner）。

设计见 changes/opencopilet-agent-orchestration/proposal.md：
- v1 同步串行执行；子任务 deepagent 用 MemorySaver（不持久化），仅主图落 sessions.db
- router 解析失败兜底 react；replanner 上限 2 次，到顶诚实交付差距报告
- 事件：router_decision / plan_created / plan_progress / review_result（events.py）
- 内层执行完全复用 agent_factory.build_agent + run_streaming（skill/MCP/确认桥不回归）
"""

from __future__ import annotations

import json
from typing import Any, cast

from langchain_core.runnables import RunnableConfig
from langgraph.graph import END, START, StateGraph
from typing_extensions import TypedDict

from .agent_factory import build_agent, run_streaming
from .events import (
    event_plan_created,
    event_plan_progress,
    event_review_result,
    event_router_decision,
)
from .protocol import ChatRequest, ChatMessage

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
    """LLM 判定 plan/react；解析失败兜底 react（宁可少规划不可不干活）。"""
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


def planner_node(state: OrchestState, req: ChatRequest, bridge: Any = None) -> dict[str, Any]:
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
        agent, warnings = build_agent(req, bridge, checkpointer=None)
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

    返回更新 dict；事件逐子任务发射（running/done/failed）。
    """
    sub_results: dict[str, str] = dict(state.get("sub_results") or {})
    for sub in state.get("plan", []):
        event_plan_progress(req.id, sub["id"], "running", "")
        sub_req = _subtask_req(req, _summarize_context(state, sub))
        try:
            agent, warnings = build_agent(sub_req, bridge, checkpointer=None)
            answer = run_streaming(agent, sub_req, warnings)
            sub_results[sub["id"]] = (answer or "").strip() or "（无输出）"
            event_plan_progress(req.id, sub["id"], "done", sub_results[sub["id"]][:200])
        except Exception as e:  # noqa: BLE001 - 单子任务失败不拖垮整体
            sub_results[sub["id"]] = ""
            event_plan_progress(req.id, sub["id"], "failed", f"执行失败：{e}")
    return {"sub_results": sub_results}


def reviewer_node(state: OrchestState, req: ChatRequest) -> dict[str, Any]:
    """LLM 自评：pass 交付；fail 转 replanner。gaps 同时记录失败子任务。"""
    sub_lines = []
    for sub in state.get("plan", []):
        res = state.get("sub_results", {}).get(sub["id"], "")
        failed = not res.strip()
        sub_lines.append(
            f"[{sub['id']}] {sub['title']}：{'（执行失败）' if failed else res[:400]}"
        )
    rounds_left = MAX_REPLAN_ROUNDS - int(state.get("replan_rounds") or 0)
    verdict = _llm_json(
        req,
        "你是验收员。对照总体任务与各子任务结果，判断任务是否已按要求完成。"
        '只输出 JSON：{"pass": true|false, "gaps": ["未达成或偏差点"]}。'
        "pass=false 时 gaps 必须具体、可执行（指出缺什么/错什么），不要泛泛而谈。",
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
        f"[{s['id']}] {s['title']} → {(state.get('sub_results', {}) or {}).get(s['id'], '')[:200]}"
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
    """交付：验收 pass（或 react 直达无验收）正常交付；到顶诚实交付差距报告。"""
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
    """
    g = StateGraph(OrchestState)
    g.add_node("router", lambda state: router_node(cast(OrchestState, state), req))
    g.add_node("planner", lambda state: planner_node(cast(OrchestState, state), req, bridge))
    g.add_node("executor", lambda state: executor_node(cast(OrchestState, state), req, bridge, checkpointer))
    g.add_node("reviewer", lambda state: reviewer_node(cast(OrchestState, state), req))
    g.add_node("replanner", lambda state: replanner_node(cast(OrchestState, state), req))
    g.add_node("react_direct", lambda state: _react_direct_node(cast(OrchestState, state), req, bridge))
    g.add_node("deliver", deliver_node)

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
    g.add_edge("executor", "reviewer")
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

    app = g.compile(checkpointer=checkpointer if req.task_id is not None else None)
    config: RunnableConfig = {"recursion_limit": 50}
    if req.task_id is not None:
        config["configurable"] = {"thread_id": str(req.task_id)}

    final_answer = ""
    for _mode, chunk in app.stream(
        {"task": _first_user_text(req), "replan_rounds": 0},
        config=config,
        stream_mode=["updates"],
    ):
        if not isinstance(chunk, dict):
            continue
        for _node, update in chunk.items():
            if isinstance(update, dict) and update.get("final_answer"):
                final_answer = str(update["final_answer"])
    return final_answer


def _first_user_text(req: ChatRequest) -> str:
    for m in req.messages:
        if m.role == "user":
            return m.content
    return ""


def _react_direct_node(_state: OrchestState, req: ChatRequest, bridge: Any) -> dict[str, Any]:
    """react 模式：单任务直接跑现有 deepagent，结果进 final_answer。"""
    agent, warnings = build_agent(req, bridge, checkpointer=None)
    answer = run_streaming(agent, req, warnings)
    event_plan_progress(req.id, "main", "done", (answer or "")[:200])
    return {"final_answer": answer or ""}
