# Execution Contract: opencopilet-agent-orchestration

> 批准来源：/grill-me 访谈中用户逐项确认 15 项架构决策（全部按推荐锁定，Q6/Q9 例外为 LangGraph 外部状态机 + deepagent 内部执行、依赖感知并行 v2），并明确按方案执行。
> 权威执行记录：`.superpowers/sdd/execution-plan.json`（inline，final review）。

## Intent Lock

v1 为同步串行编排：外层 LangGraph `StateGraph(OrchestState)` 驱动 Router → Plan/React → Executor → Reviewer → Replanner → Deliver；内层每个子任务为独立 deepagents agent，复用 `build_agent`（MemorySaver、隔离上下文），外层复用现有 SqliteSaver（thread_id=task_id）。router/planner 解析失败一律兜底 react；重规划上限 2 轮并诚实交付差距报告；事件 `router_decision` / `plan_created` / `plan_progress` / `review_result` 贯穿 Python→Rust→GUI。

## Scope

- In：`orchestrator.py`、`events.py`、`__main__.py`、`agent/src/harness/protocol.rs`、`gui/src/agent_session.rs`、Python mock 套件、GUI 最小 Info 行渲染。
- Out（v2）：async + AsyncSqliteSaver/aiosqlite、依赖感知并行、GUI plan 面板与验收按钮、模型路由。
- 无 git commit 授权（物理集成另行决定）。

## Test Obligations

- `cargo test --workspace`：33 tests 全绿（含 `parse_orchestration_event_fields` 契约测试）。
- `cargo build -p opencopilet-gui`：零警告。
- Python mock 套件 `orchestrator-tests.py`：4 用例（router 兜底 / 串行 plan 验收通过 / 增量重规划到顶诚实交付 / planner 兜底）。
- 真实模型 stdin 单次模式 react-path E2E 通过；完整 plan-loop 由 mock 覆盖（真实 E2E 受工具超时限制）。

## Batches

单波次 serial：tasks 1–10 按 `tasks.md` 顺序（见 `.superpowers/sdd/execution-plan.json`）。

## Constraints

- 子任务不持久化（MemorySaver），避免双层 checkpoint 混淆；危险工具确认复用 ConfirmBridge（按 req.id）。
- `MAX_REPLAN_ROUNDS = 2`，条件边使用严格小于防止多跑一轮。
- 失败时不得伪造 pass；交付差距需带人工确认提示。

## Proof of Completion

- 全部 10 项任务勾选完成。
- `cargo test --workspace` 通过并由 `workflow complete --verification-command` 记录 `test_result`。
- final review receipt 覆盖完整 `review_base..HEAD` 范围。
