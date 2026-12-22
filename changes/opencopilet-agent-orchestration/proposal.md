# proposal：Agent 双模式编排（Router → Plan/React → 验收循环）

## Why

当前 harness 每个请求直接跑单个 deepagents ReAct agent（`build_agent` + `run_streaming`）。复杂任务缺乏拆解、验收与重规划能力。经 /grill-me 访谈，用户逐项确认了以下架构决策（15 项全部按推荐锁定）。

## What Changes

外层 LangGraph 状态机编排，内层 deepagents 执行：

- **Router**：LLM 结构化输出 `{"mode": "plan"|"react", "reason"}`；解析失败/超时**兜底 react**
- **react 模式**：单任务直接 `build_agent + run_streaming` 执行 → Reviewer
- **plan 模式**：Planner 拆解子任务（`{id, title, description, depends_on}`）→ Executor 逐个执行 → Reviewer
- **Executor**：每个子任务独立 deepagent（隔离上下文：原始任务 + plan 全文 + 本子任务描述 + 前序结果摘要；`thread_id={task_id}-sub-{seq}`；**MemorySaver 不持久化**）
- **Reviewer**：LLM 自评 `{"pass", "gaps"}`；pass 交付；fail → Replanner
- **Replanner**：增量重规划（保留已完成子任务结果，只生成剩余/修正子任务）；**上限 2 次**；到顶诚实交付 + 差距报告（GUI 标记需人工确认）

## 已锁定的关键决策

| 决策点 | 结论 |
|--------|------|
| 编排载体 | 外层 LangGraph 状态机（Router/Planner/DeepAgent/Reviewer/Replanner 五节点），内层 `create_deep_agent` |
| 子任务上下文 | 隔离 + 交接摘要 |
| 模型 | 全用 `ChatRequest.model`；协议预留 `model_name` 可选字段 |
| 并发 | 依赖感知并行（`depends_on`）——**v2 实现**，v1 串行 |
| 执行模式 | **分期**：v1 同步串行（复用现有 SqliteSaver）→ v2 async + AsyncSqliteSaver（需 aiosqlite） |
| 子任务持久化 | MemorySaver（不持久化），仅主 plan 图落 sessions.db |
| 路由兜底 | 默认 react |
| GUI 人工确认 | v1 最小实现（复用 Info 消息）；`review_result` 事件先定义 |
| 事件集 | `router_decision` / `plan_created` / `plan_progress` / `review_result`；子任务 token 流复用现有 `token` 事件 |

## 范围（v1 本期）

- 新增 `harness/src/opencopilet_harness/orchestrator.py`：LangGraph 状态机五节点 + plan state + router/planner/reviewer/replanner LLM 调用与兜底
- `agent_factory.py`：抽出可复用的子任务执行函数（MemorySaver、子 thread_id）；`run_streaming` 主流程接入 orchestrator
- `events.py`：4 个新事件发射器
- `__main__.py`：chat 分支改调 orchestrator
- Rust `agent/src/harness/protocol.rs`：新事件解析 + 契约测试
- GUI `agent_session.rs`/`app_state.rs`/`main.rs`：新事件渲染为活动日志/Info 行

## 非目标（v2）

- async 化与并行执行（需 AsyncSqliteSaver + aiosqlite）
- GUI plan 进度面板与「继续/修改/结束」验收按钮交互
- 模型路由（plan/review 用不同模型）

## 验收标准

1. 简单任务（router→react）单轮直出结果，GUI 显示 `router_decision`
2. 复杂任务（router→plan）显示拆解清单、逐子任务执行进度、验收结论
3. mock 验收失败场景：发生增量重规划（gaps 相关新子任务追加，已完成结果保留），2 次到顶后诚实交付差距报告
4. 子任务内危险工具确认流程不回归（ConfirmBridge 按 req.id 复用）
5. 现有 skill 加载、MCP、todos_update、token 流行为不回归
6. `cargo test --workspace` 全绿（含新事件契约测试）；Python 单测覆盖 router 兜底 / 验收转移 / 增量重规划

## 风险

- 双层图状态混淆：外层 SqliteSaver（thread=task_id）与内层 MemorySaver 严格分开；子任务事件沿用同一 req.id
- confirm 桥穿透：子任务的危险工具确认复用现有 ConfirmBridge（按 req.id 关联）
- 死循环安全阀：重规划计数随外层图 state 持久
- token 成本：router/planner/reviewer 额外 LLM 调用；简单任务仅多一次 router
