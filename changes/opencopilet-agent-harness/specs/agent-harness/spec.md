# Spec: opencopilet-agent-harness

## ADDED Requirements

### Requirement: 子进程宿主与行协议

Rust 侧 SHALL 通过 `uv run python -m opencopilet_harness` 子进程宿主与 Python harness 通信，协议为 stdin/stdout 行分隔 JSON 事件流；Python 不可用时 SHALL 给出可恢复的降级（GUI 空态+横幅+重试）。

#### Scenario: 单次请求往返

- **WHEN** Rust 写入一行 ChatRequest 且 Python 处理完成
- **THEN** Python 按行输出 token/tool_call/todos_update 等事件并以 done/error 终止

#### Scenario: Python 环境自动引导

- **WHEN** `harness/.venv` 缺失且 `uv` 可用
- **THEN** 子进程宿主先执行 `uv sync --frozen` 再拉起 harness
- **AND** `uv` 缺失时返回带安装指引的错误

### Requirement: ReAct 执行与流式事件

Python harness SHALL 用 Deep Agents（deepagents + LangGraph）执行 ReAct 循环，以 `stream_mode=["messages","updates"]` 派生 token/tool_call/tool_result/todos_update/subagent_start/subagent_done 事件；危险工具 SHALL 经 confirm_request/confirm_response 协议挂起等待人工确认（allow/deny/超时三路径）；MCP 服务经 langchain-mcp-adapters 直连，连接失败降级为 error 事件不中断；停止条件为 max_rounds=50/timeout 15min/子 agent 深度 1。

#### Scenario: 危险工具确认

- **WHEN** 请求 dangerous_tools 命中的工具被调用
- **THEN** harness 发出 confirm_request 并挂起该工具调用
- **AND** 收到 confirm_response allow 才执行，deny 或超时则取消

### Requirement: GUI 常驻服务与 Python 存储

GUI SHALL 经常驻 `--serve` 进程（单读循环分派请求与 confirm_response）访问 harness；任务元数据与对话历史 SHALL 统一存于 Python 侧 `~/.config/opencopilet/sessions.db`（tasks 表 + LangGraph SqliteSaver，thread_id=task_id）；旧 history.db 不迁移，留档可删。

#### Scenario: 任务持久化与恢复

- **WHEN** GUI 创建任务并对话后重启
- **THEN** 任务列表与消息经 storage_client IPC 从 sessions.db 恢复
- **AND** 删除任务时元数据与 checkpoint 一并清理

#### Scenario: 每任务工作区隔离

- **WHEN** GUI 任务运行工具
- **THEN** workspace_root 为 `~/OpenCopilet/workspace/task-<id>`（CLI 为 cwd）
