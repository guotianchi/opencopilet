# agent-orchestration

## Purpose

The agent-orchestration capability documents the published behavior for users and maintainers.

## Requirements

### Requirement: 执行模式（快速 / 自动 / 极致）

GUI SHALL 在输入框左下角提供执行模式下拉（`fast` 快速 / `auto` 自动 / `extreme` 极致），默认 `auto`；模式按任务持久（tasks 表 `execution_mode` 列，旧库默认 `auto`），按消息经 `ChatRequest.execution_mode` 透传，运行中切换仅对下一条消息生效，不重建会话。

图结构 SHALL 保持恒定（入口边恒为 `START → router`）：`fast` / `extreme` 由 `router` 节点内短路产出对应 `mode`，不调用判定 LLM，也不改变图拓扑。

- **WHEN** 执行模式为 `fast`
- **THEN** `router` 节点直接产出 `mode=react`，不发判定 LLM 请求，仍发 `router_decision`（`mode=react`，reason 标注用户选择「快速」），随后 `router → react_direct → deliver`
- **WHEN** 执行模式为 `extreme`
- **THEN** `router` 节点直接产出 `mode=plan`，不发判定 LLM 请求，仍发 `router_decision`（`mode=plan`，reason 标注用户选择「极致」），随后 `router → planner`
- **WHEN** 执行模式为 `auto` 或未知值
- **THEN** `router` 节点按下方路由规则判定

### Requirement: 双模式路由与兜底

在 `auto` 模式下，Python harness SHALL 通过外层 LangGraph `StateGraph` 的 `router` 节点对每条请求做结构化模式判定（`react` | `plan`），并以 `router_decision` 事件上报；JSON 解析失败或异常 SHALL 兜底为 `react` 直接执行。

#### Scenario: 简单任务直接执行

- **WHEN** router 判定 `mode=react`
- **THEN** 图走 `react_direct → deliver`，复用现有 deepagent 单任务执行并输出最终回答
- **AND** 发出 `router_decision` 事件

#### Scenario: router 结构化输出损坏

- **WHEN** router 的 LLM 输出无法解析为合法 JSON
- **THEN** 模式默认为 `react`，不中断请求

### Requirement: 规划与隔离串行执行

`planner` 节点 SHALL 将复杂任务拆解为 `[{id,title,description,depends_on}]` 并发射 `plan_created`；解析失败 SHALL 兜底为单任务直出。`executor` 节点 SHALL 串行执行子任务，每个子任务使用独立 deepagent（MemorySaver、隔离上下文）并发射 `plan_progress`。

#### Scenario: 计划拆解与顺序执行

- **WHEN** router 判定 `mode=plan` 且 planner 产出多个子任务
- **THEN** 每个子任务按 plan 顺序执行，上下文仅含原始任务、plan 全文、当前子任务描述与前序结果摘要
- **AND** 每个子任务的 running/done/failed 状态以 `plan_progress` 上报

#### Scenario: planner 输出损坏

- **WHEN** planner 无法产出合法子任务数组
- **THEN** 退化为单任务直出，不经 executor/reviewer，填充 `final_answer`

### Requirement: 验收、增量重规划与诚实交付

`reviewer` 节点 SHALL 输出 `{"pass","gaps"}` 并发射 `review_result`（含 `rounds_left`）；未通过且重规划轮次小于 2 时 `replanner` SHALL 增量追加/修正子任务并保留已完成结果；达到 2 次上限后 `deliver` SHALL 诚实交付并附差距报告与人工确认提示。

#### Scenario: 验收通过

- **WHEN** reviewer 返回 `pass=true`
- **THEN** 图走 `deliver`，组合子任务结果作为最终回答

#### Scenario: 两轮重规划后仍未达成

- **WHEN** 连续两轮 replan 后 reviewer 仍返回 `pass=false`
- **THEN** `review_result.rounds_left=0` 且交付内容附「需人工确认」提示与 gaps 清单
- **AND** 不再回 executor

### Requirement: Rust 协议与 GUI Info 行呈现

Rust `HarnessEvent` SHALL 解析 4 个编排事件并携带 `mode`/`reason`/`plan`/`sub_id`/`status`/`result_summary`/`gaps`/`rounds_left` 字段；GUI SHALL 将其渲染为最小 Info 行（含 `router_decision.reason`，跳过路由时展示用户所选模式）。

#### Scenario: 事件流端到端呈现

- **WHEN** Python 发出 `router_decision`/`plan_created`/`plan_progress`/`review_result`
- **THEN** Rust 解析成功并由 GUI 显示判定、拆解清单、子任务进度与验收结论（含剩余轮次与人工确认提示）
