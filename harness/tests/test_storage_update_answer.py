"""Storage.update_last_answer 的单测（文件标记行回写持久化）。

覆盖：
- 空线程（无 checkpoint）返回 False
- 正常覆写：最后一条 AIMessage 内容被替换，位置与前后消息不变
- 内容相同时为幂等 no-op（仍返回 True，不写新 checkpoint）
- 线程里只有 HumanMessage（无 AI 回答）时返回 False
"""

from __future__ import annotations

import pytest

from opencopilet_harness.storage import Storage


@pytest.fixture()
def storage(tmp_path):
    return Storage(str(tmp_path / "sessions.db"))


def _seed_thread(storage: Storage, task_id: int, human: str, ai: str) -> None:
    from langchain_core.messages import AIMessage, HumanMessage
    from langgraph.graph import END, START, MessagesState, StateGraph

    g = StateGraph(MessagesState)
    g.add_node(
        "w",
        lambda state: {"messages": [HumanMessage(content=human), AIMessage(content=ai)]},
    )
    g.add_edge(START, "w")
    g.add_edge("w", END)
    app = g.compile(checkpointer=storage.checkpointer)
    app.invoke(
        {"messages": []},
        config={"configurable": {"thread_id": str(task_id)}},
    )


def test_update_last_answer_empty_thread(storage: Storage) -> None:
    assert storage.update_last_answer(999, "回答") is False


def test_update_last_answer_replaces_last_ai_message(storage: Storage) -> None:
    _seed_thread(storage, 1, "做个 PPT", "已生成 管理-2.pptx")
    marked = "已生成 管理-2.pptx\n\n[文件: /tmp/ws/管理-2.pptx]"
    assert storage.update_last_answer(1, marked) is True

    msgs = storage.load_messages(1)
    assert [m["role"] for m in msgs] == ["user", "assistant"]
    assert msgs[0]["content"] == "做个 PPT"
    assert msgs[1]["content"] == marked


def test_update_last_answer_idempotent_when_same(storage: Storage) -> None:
    _seed_thread(storage, 2, "问题", "回答")
    assert storage.update_last_answer(2, "回答") is True
    # 内容未变时不应追加新消息
    msgs = storage.load_messages(2)
    assert len(msgs) == 2
    assert msgs[1]["content"] == "回答"


def test_update_last_answer_no_ai_message(storage: Storage) -> None:
    from langchain_core.messages import HumanMessage
    from langgraph.graph import END, START, MessagesState, StateGraph

    g = StateGraph(MessagesState)
    g.add_node("w", lambda state: {"messages": [HumanMessage(content="只有提问")]})
    g.add_edge(START, "w")
    g.add_edge("w", END)
    app = g.compile(checkpointer=storage.checkpointer)
    app.invoke(
        {"messages": []},
        config={"configurable": {"thread_id": "3"}},
    )
    assert storage.update_last_answer(3, "回答") is False
