# Design: opencopilet-agent-orchestration

## 1. 架构总览

v1 采用 **外层 LangGraph 状态机 + 内层 deepagents 执行**的双层结构：

- 外层 `StateGraph(OrchestState)` 由 `run_orchestration(req, bridge, checkpointer)` 构建并驱动，节点为 `router`、`planner`、`executor`、`reviewer`、`replanner`、`react_direct`、`deliver`。
- 内层每个子任务是一个独立的 deepagents agent，复用 `build_agent(req, bridge, checkpointer=None)`，其中 `req` 由 `_subtask_req` 派生，继承 `id`/`model`/`workspace`/`mcp`/`dangerous_tools`，确认桥按 `req.id` 共享。
- 外层图以 `thread_id=str(req.task_id)` 复用现有 SqliteSaver；子任务使用 `MemorySaver`（不持久化），避免双层 checkpoint 混淆。

## 2. 状态与图连线

`OrchestState(TypedDict, total=False)` 字段：`task`、`mode`、`plan`、`sub_results`、`review`、`replan_rounds`、`final_answer`。

条件边：

- `START → router`，`router → react_direct | planner`（`mode == "react"` 走直出）
- `planner → deliver | executor`（plan 为空即兜底单任务直出）
- `executor → reviewer`
- `reviewer → deliver | replanner`（`review.pass` 决定）
- `replanner → executor | deliver`（`replan_rounds < MAX_REPLAN_ROUNDS`，`MAX_REPLAN_ROUNDS = 2`）
- `react_direct → deliver → END`

LLM 结构化输出统一经 `_llm_json`（兼容 markdown fence），解析失败一律兜底 react（router）或单任务直出（planner）。

## 3. 子任务上下文隔离

`executor_node` 串行执行 plan 中的子任务；每次调用 `_summarize_context` 组装隔离上下文：原始任务 + plan 全文 + 当前子任务描述 + 前序结果摘要，不传递内层完整对话历史。每个子任务完成后发射 `plan_progress`（running/done/failed + `result_summary`），结果摘要累积进 `state.sub_results`。

## 4. 验收与重规划

`reviewer_node` 输出 `{"pass", "gaps"}` 并发射 `review_result`（含 `rounds_left`）。失败时 `replanner_node` 增量生成剩余/修正子任务，保留已完成结果；轮次达到 2 次上限时 `deliver_node` 走诚实交付，附「⚠ 以下目标经 2 次重规划仍未完全达成，需人工确认」及差距报告，不伪造成功。

## 5. 事件协议与消费端

Python `events.py` 新增 4 个发射器：

| 事件 | 字段 |
|------|------|
| `router_decision` | `id`, `mode`, `reason` |
| `plan_created` | `id`, `mode`, `plan`（`[{id,title,description,depends_on}]`） |
| `plan_progress` | `id`, `sub_id`, `status`, `result_summary` |
| `review_result` | `id`, `ok`, `gaps`, `rounds_left` |

Rust `agent/src/harness/protocol.rs` 的 `HarnessEvent` 扩展对应字段并含对拍契约测试；GUI `gui/src/agent_session.rs` 将 4 类事件渲染为 Info 行（router ☰、plan 拆解列表、progress ⚙/✓/✗、review ✓/⚠ + 剩余轮次）。子任务 token/tool 事件沿用现有 `token` 流，同 `req.id`。

## 6. 验证与分期

- 验证：`cargo test --workspace`（33 tests）、`cargo build -p opencopilet-gui`、Python mock 套件（`orchestrator-tests.py`，4 用例覆盖 router 兜底 / 串行 plan 通过 / 增量重规划到顶 / planner 兜底）、DeepSeek-V4-Flash 真实模型 stdin 单次模式 react-path E2E。
- v2（未实现）：async 化 + AsyncSqliteSaver/aiosqlite、基于 `depends_on` 的并行执行、GUI plan 进度面板与验收按钮、模型路由。
