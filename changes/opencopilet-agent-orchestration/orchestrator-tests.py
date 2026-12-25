import sys, io, json, sqlite3
sys.path.insert(0, "src")
from unittest.mock import patch
from opencopilet_harness import orchestrator as orch
from opencopilet_harness import events as orch_events
from opencopilet_harness.protocol import ChatRequest, ModelSpec, ChatMessage, StopConditions
from langchain_core.messages import AIMessage

def make_req(task="任务", task_id=1):
    return ChatRequest(id="req-1", model=ModelSpec(name="m", base_url="http://x", api_key="k"),
                       messages=[ChatMessage(role="user", content=task)],
                       workspace_root="/tmp/ws-test", stop=StopConditions(max_rounds=5),
                       task_id=task_id)

captured_events = []
def fake_emit(payload):
    captured_events.append(payload)

class FakeAgent:
    def stream(self, initial, config=None, stream_mode=None):
        yield ("updates", {"agent": {"messages": [AIMessage(content="子任务完成输出")]}})

# ---------- 用例 1：router 坏 JSON → 兜底 react 直达交付 ----------
captured_events.clear()
with patch.object(orch_events, "emit", fake_emit), patch.object(orch, "_llm_json", side_effect=[{"mode": " garbage"}]), \
     patch.object(orch, "build_agent", return_value=(FakeAgent(), [])):
    req = make_req()
    answer = orch.run_orchestration(req, bridge=None, checkpointer=None)
assert answer == "子任务完成输出", answer
kinds = [e["type"] for e in captured_events]
assert "router_decision" in kinds and kinds.count("router_decision") == 1, kinds
rd = [e for e in captured_events if e["type"]=="router_decision"][0]
assert rd["mode"] == "react" and "兜底" in rd["reason"], rd
print("PASS 用例1: router 坏输出兜底 react，直达交付")

# ---------- 用例 2：plan 全流程 + 验收 pass ----------
captured_events.clear()
script = [
    {"mode": "plan", "reason": "多步骤"},                                   # router
    {"plan": [                                                            # planner
        {"id":"s1","title":"查","description":"查资料","depends_on":[]},
        {"id":"s2","title":"写","description":"写报告","depends_on":["s1"]},
    ]},
    {"pass": True, "gaps": []},                                            # reviewer
]
with patch.object(orch_events, "emit", fake_emit), patch.object(orch, "_llm_json", side_effect=script), \
     patch.object(orch, "build_agent", return_value=(FakeAgent(), [])):
    answer = orch.run_orchestration(make_req(), bridge=None, checkpointer=None)
kinds = [e["type"] for e in captured_events]
assert kinds == ["router_decision","plan_created","plan_progress","plan_progress","plan_progress","plan_progress","review_result"], kinds
assert answer and "查" in answer and "写" in answer, answer
rv = [e for e in captured_events if e["type"]=="review_result"][0]
assert rv["ok"] is True and rv["rounds_left"] == 2, rv
statuses = [e["status"] for e in captured_events if e["type"]=="plan_progress"]
assert statuses == ["running","done","running","done"], statuses
print("PASS 用例2: plan 串行执行→验收 pass→按子任务结果组装交付")

# ---------- 用例 3：验收 fail→增量重规划→2 次到顶诚实交付 ----------
captured_events.clear()
script = [
    {"mode": "plan", "reason": "复杂"},                                    # router
    {"plan": [{"id":"s1","title":"做","description":"做东西","depends_on":[]}]},  # planner
    {"pass": False, "gaps": ["缺图表"]},                                   # reviewer r1
    {"plan": [{"id":"r1","title":"补图表","description":"把图表补上","depends_on":[]}]},  # replanner r1
    {"pass": False, "gaps": ["图表仍不对"]},                               # reviewer r2
    {"plan": [{"id":"r2","title":"再修","description":"再修","depends_on":[]}]},   # replanner r2 → 到顶
]
with patch.object(orch_events, "emit", fake_emit), patch.object(orch, "_llm_json", side_effect=script), \
     patch.object(orch, "build_agent", return_value=(FakeAgent(), [])):
    answer = orch.run_orchestration(make_req(), bridge=None, checkpointer=None)
rvs = [e for e in captured_events if e["type"]=="review_result"]
assert len(rvs) == 2, rvs
assert rvs[0]["rounds_left"] == 1 and rvs[1]["rounds_left"] == 0, rvs
assert rvs[1]["ok"] is False and "图表仍不对" in rvs[1]["gaps"]
assert "需人工确认" in answer and "图表仍不对" in answer, answer
# planner+replanner 共 2 份 plan_created
pcs = [e for e in captured_events if e["type"]=="plan_created"]
assert len(pcs) == 3 and pcs[1]["plan"][0]["id"] == "r1" and pcs[2]["plan"][0]["id"] == "r2", pcs
print("PASS 用例3: fail→增量重规划(保留流程)→2 次到顶诚实交付差距报告")

# ---------- 用例 4：planner 坏 JSON → 兜底单任务直出 ----------
captured_events.clear()
script = [
    {"mode": "plan", "reason": "试试"},   # router → plan
    None,                                  # planner 坏输出
]
with patch.object(orch_events, "emit", fake_emit), patch.object(orch, "_llm_json", side_effect=script), \
     patch.object(orch, "build_agent", return_value=(FakeAgent(), [])):
    answer = orch.run_orchestration(make_req(), bridge=None, checkpointer=None)
kinds = [e["type"] for e in captured_events]
assert "plan_created" in kinds, kinds
pc = [e for e in captured_events if e["type"]=="plan_created"][0]
assert pc["plan"] == [], pc
assert answer == "子任务完成输出"
print("PASS 用例4: planner 失败兜底单任务直出（react 等价）")

# ---------- 用例 5：执行模式 fast 在 router 内短路，不调 LLM 直入 react_direct ----------
captured_events.clear()
def forbidden_llm(*args, **kwargs):
    raise AssertionError("fast 模式不应调用 router / planner 的 _llm_json")
with patch.object(orch_events, "emit", fake_emit), patch.object(orch, "_llm_json", side_effect=forbidden_llm), \
     patch.object(orch, "build_agent", return_value=(FakeAgent(), [])):
    req = make_req()
    req.execution_mode = "fast"
    answer = orch.run_orchestration(req, bridge=None, checkpointer=None)
assert answer == "子任务完成输出", answer
rds = [e for e in captured_events if e["type"] == "router_decision"]
assert len(rds) == 1 and rds[0]["mode"] == "react" and "快速" in rds[0]["reason"], rds
assert not any(e["type"] == "plan_created" for e in captured_events), captured_events
print("PASS 用例5: fast 在 router 内短路（零 LLM）直入 react_direct")

# ---------- 用例 6：执行模式 extreme 在 router 内短路，直入 planner ----------
captured_events.clear()
script = [
    {"plan": [{"id": "s1", "title": "查", "description": "查资料", "depends_on": []}]},
    {"pass": True, "gaps": []},
]
with patch.object(orch_events, "emit", fake_emit), patch.object(orch, "_llm_json", side_effect=script), \
     patch.object(orch, "build_agent", return_value=(FakeAgent(), [])):
    req = make_req()
    req.execution_mode = "extreme"
    answer = orch.run_orchestration(req, bridge=None, checkpointer=None)
rds = [e for e in captured_events if e["type"] == "router_decision"]
assert len(rds) == 1 and rds[0]["mode"] == "plan" and "极致" in rds[0]["reason"], rds
assert any(e["type"] == "plan_created" for e in captured_events), captured_events
assert answer and "查" in answer, answer
print("PASS 用例6: extreme 在 router 内短路直入 planner 并完成验收")

# ---------- 用例 7：协议缺省值 / 序列化往返 ----------
from opencopilet_harness.protocol import decode_line, encode_event
legacy = decode_line(json.dumps({"type": "request", "id": "m0", "action": "task.create"}, ensure_ascii=False))
assert legacy.execution_mode == "auto", legacy
for mode in ("fast", "auto", "extreme"):
    req = decode_line(json.dumps({
        "type": "request", "id": "r1", "action": "chat", "execution_mode": mode,
        "model": {"name": "m", "base_url": "http://x", "api_key": "k"},
    }, ensure_ascii=False))
    assert req.execution_mode == mode
print("PASS 用例7: 协议 execution_mode 缺省 auto 与三模式解析")

# ---------- 用例 8：storage 旧库迁移与 task.set_mode ----------
import os, tempfile
from opencopilet_harness.storage import Storage
from opencopilet_harness.__main__ import _handle_manage
with tempfile.TemporaryDirectory() as tmp:
    db = os.path.join(tmp, "sessions.db")
    conn = sqlite3.connect(db)
    conn.execute("CREATE TABLE tasks (id INTEGER PRIMARY KEY, title TEXT NOT NULL, created_at INTEGER NOT NULL, model_name TEXT)")
    conn.execute("INSERT INTO tasks (id, title, created_at, model_name) VALUES (1, '旧任务', 0, NULL)")
    conn.commit()
    conn.close()
    st = Storage(db)
    assert st.get_task(1)["execution_mode"] == "auto", st.get_task(1)
    created = st.create_task("新任务", None, "extreme")
    assert created["execution_mode"] == "extreme", created
    assert st.set_mode(1, "fast") is True
    assert st.set_mode(1, "bogus") is False
    assert st.get_task(1)["execution_mode"] == "fast"
    manage_req = decode_line(json.dumps({
        "type": "request", "id": "m1", "action": "task.set_mode",
        "payload": {"id": 1, "execution_mode": "extreme"},
    }, ensure_ascii=False))
    res = json.loads(encode_event(json.loads(_handle_manage(manage_req, st))))
    assert res["ok"] is True and res["data"]["updated"] is True, res
    assert st.get_task(1)["execution_mode"] == "extreme"
    st._conn.close()
print("PASS 用例8: 旧库迁移、set_mode 校验与 task.set_mode 管理动作")

# ---------- 用例 9：recursion_limit 与 deepagents 对齐为 9999 ----------
import ast
for mod in (orch, __import__("opencopilet_harness.agent_factory", fromlist=["run_streaming"])):
    tree = ast.parse(open(mod.__file__, encoding="utf-8").read())
    limits = [ast.literal_eval(v) for node in ast.walk(tree) if isinstance(node, ast.Dict)
              for k, v in zip(node.keys, node.values)
              if isinstance(k, ast.Constant) and k.value == "recursion_limit"]
    assert limits and all(x == 9999 for x in limits), (mod.__name__, limits)
print("PASS 用例9: 内外层图 recursion_limit 均对齐 deepagents 9999")
print("ALL ORCHESTRATOR TESTS PASSED")
