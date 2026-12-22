# Tasks: opencopilet-agent-orchestration

按依赖顺序执行。验证命令统一在 workspace 根运行。v1 范围 = 同步串行编排；并行/async 留待 v2。

- [x] 1 **Python 事件层**：`harness/src/opencopilet_harness/events.py` 新增 `event_router_decision(id, mode, reason)`、`event_plan_created(id, mode, plan)`、`event_plan_progress(id, sub_id, status, result_summary)`、`event_review_result(id, ok, gaps, rounds_left)`；`plan` 为子任务数组 `[{id,title,description,depends_on}]`。**验证**：py_compile；单测捕获 stdout 行解析 JSON，断言 type/id/字段名。

- [x] 2 **orchestrator 骨架**：新增 `harness/src/opencopilet_harness/orchestrator.py`——`OrchestState`（task/mode/plan/sub_results/review/replan_rounds/final_answer）与 LangGraph 五节点（router/planner/executor/reviewer/replanner + deliver 条件边），`compile(checkpointer=storage.checkpointer)`，thread_id=task_id。**验证**：py_compile；图可编译可空跑。

- [x] 3 **router 节点**：LLM 结构化输出 `{"mode","reason"}`，解析失败/异常兜底 react，发射 `router_decision`。**验证**：mock LLM 单测——合法 JSON 直通、坏 JSON 默认 react。

- [x] 4 **planner 节点**：拆解子任务 `[{id,title,description,depends_on}]`，发射 `plan_created`；JSON 解析失败重试一次后兜底单任务直出（react 等价路径）。**验证**：mock LLM 单测——拆解成功与兜底两路。

- [x] 5 **executor 节点（v1 串行）**：按序执行子任务；每个子任务组装隔离上下文（原始任务 + plan 全文 + 本子任务描述 + 前序结果摘要），复用 `build_agent` 装配（子 req：同 req.id/model/workspace/mcp/dangerous_tools；checkpointer=MemorySaver，thread=`{task_id}-sub-{seq}`），执行并发射 `plan_progress`（running/done/failed + result_summary），结果摘要累积进 state。**验证**：mock LLM 单测断言执行顺序与 sub_results 内容。

- [x] 6 **reviewer + replanner 节点**：reviewer LLM 自评 `{"pass","gaps"}` 并发射 `review_result`（含 `rounds_left`）；fail 且轮次<2 → replanner 增量重规划（已完成结果+gaps → 追加/修正子任务，已完成结果保留）回 executor；轮次≥2 → 诚实交付差距报告（`review_result.rounds_left=0`，任务标记需人工确认）。**验证**：mock 单测——fail→重规划合并、2 次到顶走交付、pass 直达交付。

- [x] 7 **入口接入**：`__main__.py` chat 分支改调 orchestrator；`agent_factory.py` 暴露子任务可复用装配（不改变现有 `build_agent` 对外签名与行为）。**验证**：py_compile；现有回归脚本（skill 加载链路验证脚本逻辑）通过。

- [x] 8 **Rust 协议契约**：`agent/src/harness/protocol.rs` 解析 4 个新事件并入 `HarnessEvent`，补 Python↔Rust 对拍契约测试。**验证**：`cargo test -p opencopilet-agent`。

- [x] 9 **GUI 呈现（最小）**：`gui/src/agent_session.rs` 事件转发；`app_state.rs`/`main.rs` 渲染——router_decision（「已判定复杂任务，进入规划」/「直接执行」）、plan_created（逐项列子任务）、plan_progress（子任务状态行）、review_result（含 gaps 与剩余轮次；到顶附「需人工确认」）。**验证**：`cargo build -p opencopilet-gui`；现有 GUI 单测绿。

- [x] 10 **集成验证**：真实模型 stdin 单次模式端到端——复杂任务走完整 plan 循环（核对 router_decision→plan_created→plan_progress×n→review_result 事件序列与最终交付）；`cargo test --workspace` 全绿。**验证**：命令输出与事件流日志记录到本 change 目录。
