# Proposal: opencopilet-agent-harness

## Why

现有核心 Agent 是手写的单层 ReAct 循环（`agent/src/loop_.rs`，max_rounds=20）：无任务规划、无文件系统抽象、无子 agent、停止条件只有轮数，也无流式输出。经 grilling 四轮确认，采用 **Deep Agents（LangChain，Python）的 ReAct+Harness 架构**作为执行核心：四要素（todos 规划 / 虚拟文件系统 / 子 agent 委派 / 停止条件）全要，替换旧实现；Rust 收缩为 CLI/GUI/配置入口 + 桥接层。

## What Changes

1. **路线 B**：集成 Python `deepagents` 包；Rust 侧新增 `agent/src/harness/` 桥接（协议 + 子进程宿主 + 常驻服务管理 + 存储 IPC 客户端）。
2. **拓扑**：CLI 每次请求一个子进程（接受冷启动）；GUI 用常驻 Python 服务（`--serve`）。
3. **IPC**：stdio 行分隔 JSON 事件流（token / tool_call / tool_result / todos_update / subagent_start/done / confirm_request / done / error），无端口。
4. **配置**：Rust 是唯一配置权威；每请求传模型三件套、MCP 服务列表、危险工具清单、停止条件。Python 直连 MCP（langchain-mcp-adapters）。
5. **HITL**：协议级 confirm_request/confirm_response；危险判定沿用现状（write_file/shell 危险），CLI 终端 y/N、GUI 复用确认条。
6. **文件系统**：本地磁盘后端；CLI 工作区 = cwd，GUI 每任务 `~/OpenCopilet/workspace/task-<id>`。
7. **存储统一 Python**：`~/.config/opencopilet/sessions.db` = tasks 元数据表 + LangGraph SqliteSaver（thread_id=任务 id，WAL）；`gui/src/db.rs`、rusqlite、`llm/` crate、旧 `loop_.rs` 删除。CLI 完全不落库；旧 history.db 不迁移、原地留档。
8. **停止条件默认**：ReAct 轮数 50 / 超时 15min / 子 agent 深度 1 / 无 token 预算。
9. **环境**：`harness/`（pyproject.toml + uv.lock + uv sync）；首次使用 Rust 检测缺失自动 `uv sync --frozen`；uv 缺失报清晰错误。
10. **降级**：Python 不可用时 GUI 空态运行 + 错误横幅 + 重试。
11. **交互升级**：流式 token 输出；todos/工具/子 agent 过程事件透传（CLI 过程行、GUI `ChatMessage::Info`）。

## Scope

- 新增：`harness/`（Python 包）、`agent/src/harness/`（Rust 桥接）。
- 修改：`cli/src/lib.rs`（agent 命令接 harness）、`gui/src/agent_session.rs`、`gui/src/app_state.rs`、`gui/src/main.rs`、根 Cargo.toml。
- 删除：`agent/src/loop_.rs`（Agent/Confirm/TerminalConfirm）、`llm/` crate、`gui/src/db.rs`、rusqlite 与 opencopilet-llm 依赖。
- 保留：`Tool` trait + `local_tools.rs` + `mcp_tools.rs` + `mcp/` crate（`tool` 命令仍用）；Rust 侧本地工具与 Python 内置工具短期并存（文档标注）。
- 不做：token 预算、子 agent 深度 >1、会话跨端恢复（GUI↔CLI 共用线程）、旧 history.db 迁移。

## Acceptance

- `opencopilet agent "…"`（CLI）经 Python Deep Agents 执行：token 流式输出、todos/工具/子 agent 过程行可见、危险操作终端 y/N、停止条件生效。
- GUI：任务列表/新建/删除/模型选择走 sessions.db（IPC）；对话流式追加；过程事件进消息流；确认条复用；每任务独立工作区；Python 不可用时降级可用。
- `opencopilet tool list/call`、`model`、`mcp` 命令行为不变。
- 首次运行自动 `uv sync --frozen` 引导；uv 缺失给出安装指引。
- `cargo test --workspace` 全绿；CLI/GUI 手动验证清单通过。

## Risks

- 引入 Python 运行时与双语言分发：uv.lock 锁定 + 自动引导 + 明确报错兜底。
- 自定义 IPC 协议：行 JSON、单一 `protocol.py`/`protocol.rs` 双端定义、字段向后兼容（未知字段忽略）。
- CLI 冷启动 2~4s：已在设计中接受（GUI 用常驻服务规避）。
- CLI 子进程与 GUI 服务并发写 sessions.db：SQLite WAL 模式。
- 旧 Rust Agent 与 Python 内置工具短期重复（read_file/write_file/shell）：thin 实现，文档标注，不桥接。

## Approval

grilling 四轮确认完整设计树后，用户明确指示「按照上面的方案，分期执行」（2026-12-18）。
