# Design: opencopilet-agent-orchestration

## 1. 架构总览

v1 采用 **外层 LangGraph 状态机 + 内层 deepagents 执行**的双层结构：

- 外层 `StateGraph(OrchestState)` 由 `run_orchestration(req, bridge, checkpointer)` 构建并驱动，节点为 `router`、`planner`、`executor`、`reviewer`、`replanner`、`react_direct`、`deliver`。
- 内层每个子任务是一个独立的 deepagents agent，复用 `build_agent(req, bridge, checkpointer=None)`，其中 `req` 由 `_subtask_req` 派生，继承 `id`/`model`/`workspace`/`mcp`/`dangerous_tools`，确认桥按 `req.id` 共享。
- 外层图以 `thread_id=str(req.task_id)` 复用现有 SqliteSaver；子任务使用 `MemorySaver`（不持久化），避免双层 checkpoint 混淆。

### 1.1 架构图

```mermaid
flowchart TB
    subgraph HOST["Rust GUI 宿主进程"]
        USER["用户对话输入"] --> SESSION["agent_session.rs<br/>编排事件 → Info 行"]
        SESSION --> BRIDGE["Rust 宿主桥<br/>protocol.rs / service.rs · stdio 行协议"]
    end

    subgraph HARNESS["Python harness 进程"]
        ENTRY["__main__.py<br/>单次 stdin / 常驻服务入口"]
        ROUTER["router<br/>react / plan · 解析失败兜底 react"]
        DIRECT["react_direct<br/>单任务 deepagent"]
        PLANNER["planner<br/>拆解 ≤6 子任务 · 失败兜底直出"]
        EXEC["executor<br/>v1 串行 · 隔离上下文"]
        REVIEW["reviewer<br/>pass / gaps 验收自评"]
        REPLAN["replanner<br/>增量重规划 · 上限 2 轮"]
        DELIVER["deliver<br/>正常交付 / 到顶诚实交付差距"]
        EVENTS["events.py<br/>router_decision / plan_created / plan_progress / review_result"]
        AGENT["内层 deepagents<br/>build_agent + run_streaming · MemorySaver"]
        CONFIRM["ConfirmBridge<br/>危险工具按 req.id 确认"]

        ENTRY --> ROUTER
        ROUTER -->|"mode=react"| DIRECT
        ROUTER -->|"mode=plan"| PLANNER
        PLANNER -->|"plan 非空"| EXEC
        PLANNER -->|"plan 为空 → 兜底直出"| DELIVER
        EXEC --> REVIEW
        REVIEW -->|"pass=true"| DELIVER
        REVIEW -->|"pass=false"| REPLAN
        REPLAN -->|"轮次未达 2 次"| EXEC
        REPLAN -->|"已达 2 轮上限"| DELIVER
        DIRECT --> DELIVER
        DELIVER -->|"final_answer → done"| ENTRY
        EXEC -->|"每子任务独立 agent"| AGENT
        DIRECT -->|"复用单任务 agent"| AGENT
        AGENT -->|"危险工具挂起"| CONFIRM
        ENTRY -->|"创建确认桥"| CONFIRM
        ROUTER -.->|"router_decision"| EVENTS
        PLANNER -.->|"plan_created"| EVENTS
        EXEC -.->|"plan_progress"| EVENTS
        REVIEW -.->|"review_result"| EVENTS
        REPLAN -.->|"增量 plan_created"| EVENTS
    end

    subgraph EXTERNAL["外部依赖"]
        LLM["_llm_json · ChatOpenAI<br/>router / planner / reviewer / replanner 共用"]
        DB[("sessions.db<br/>SqliteSaver · thread_id=task_id")]
    end

    BRIDGE -->|"ChatRequest · stdin JSON"| ENTRY
    ENTRY -.->|"done / error"| BRIDGE
    EVENTS -->|"stdout JSON 行"| BRIDGE
    BRIDGE -->|"HarnessEvent · Info 行"| SESSION
    ROUTER --> LLM
    PLANNER --> LLM
    REVIEW --> LLM
    REPLAN --> LLM
    ENTRY -.->|"主图 checkpoint"| DB
```

图按运行边界分组：Rust GUI 宿主进程、Python harness 进程、外部依赖（LLM 与 sessions.db）。实线为控制/调用/数据流，虚线为事件与 checkpoint 旁路。节点与条件边的源码位置见 `harness/src/opencopilet_harness/orchestrator.py:317`，事件字段见 `harness/src/opencopilet_harness/events.py:49`。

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
