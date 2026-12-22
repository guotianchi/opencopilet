# Tasks: opencopilet-agent-harness

> 分期即任务组：每期结束是可用可验证状态。期 1-2 = CLI 可用；期 3 = GUI 切换；期 4 = 清理收尾。

## 期 1：脚手架 + 单次 chat 打通（CLI）

- [x] 1.1 `harness/` 脚手架：pyproject.toml（deepagents/langgraph/langchain-mcp-adapters）+ uv.lock + `src/opencopilet_harness/{__main__,protocol,agent_factory}.py`；`uv sync` 可装；`uv run python -m opencopilet_harness` 单次模式可读 stdin 请求行、输出 done/error。
- [x] 1.2 Rust 协议层 `agent/src/harness/protocol.rs`：请求/事件类型 serde 定义（含确认回传与管理动作枚举）+ 单元测试。
- [x] 1.3 子进程宿主 `agent/src/harness/subprocess.rs`：spawn `uv run python -m opencopilet_harness`、写请求行、按行收事件、超时杀进程；单元测试（用 echo 型假 Python 入口）。
- [x] 1.4 CLI `agent` 命令接子进程宿主（无流式，聚合 done.answer 输出；error 事件输出到 stderr）；`opencopilet agent "你好"` 端到端可用。

## 期 2：事件协议完备（流式 + 过程 + 确认 + 停止条件）

- [x] 2.1 Python 侧流式：agent_factory 用 Deep Agents stream 模式产出 token 事件；todos_update / tool_call / tool_result / subagent_start / subagent_done 事件。
- [x] 2.2 confirm.py：危险工具包装器 → confirm_request 挂起等 confirm_response；危险清单随请求传入。
- [x] 2.3 MCP 接入：请求里的 mcp_servers 经 langchain-mcp-adapters 直连（streamable-http）；连接失败降级为 error 事件不中断。
- [x] 2.4 停止条件：max_rounds=50 / timeout 15min（Rust 侧也兜底杀进程）/ subagent 深度 1 传入 create_deep_agent。
- [x] 2.5 CLI 消费：token 逐段打印；todos/工具/子 agent 事件打灰色过程行；confirm_request 终端 y/N；`opencopilet agent` 手动验证。

## 期 3：GUI 常驻服务 + Python 存储替换

- [x] 3.1 storage.py：sessions.db（tasks 表 + SqliteSaver，WAL）；task.create/list/delete/set_model/messages 管理动作接入 __main__ --serve。
- [x] 3.2 service.rs：常驻服务管理器（拉起/健康检查 ping/崩溃重启/退出清理）；storage_client.rs：任务 CRUD IPC 客户端。
- [x] 3.3 agent_session.rs 重写：GUI 对话走常驻服务；token 追加当前消息；过程事件 → ChatMessage::Info；confirm_request → 现有确认条；每任务 workspace_root=~/OpenCopilet/workspace/task-<id>。
- [x] 3.4 app_state.rs/main.rs 切换：任务列表/新建/删除/模型选择改走 storage_client；删除 db.rs、restore_history 改 IPC；降级路径（服务不可用→空态+横幅+重试）。
- [ ] 3.5 GUI 手动验证清单（任务持久化、重启恢复、确认、流式、工作区隔离——沙箱无法合成点击，需用户手动跑 `env -u NODE_OPTIONS target/debug/opencopilet-gui`）。

## 期 4：清理与收尾

- [x] 4.1 删除 loop_.rs（Agent/Confirm/TerminalConfirm）、llm/ crate 与 opencopilet-llm 依赖；cli/gui 引用清理。
- [x] 4.2 自动引导：检测 harness/.venv 缺失 → uv sync --frozen（CLI 日志 / GUI Info 消息）；uv 缺失 → 清晰报错+安装指引。
- [x] 4.3 文档：README 更新（架构图、Python 依赖、分发注意）、协议字段说明；旧 history.db 留档说明。
- [x] 4.4 全量验证：cargo build --workspace 零警告 + cargo test --workspace 全绿（34 项，含 harness 集成与 service 集成测试）+ CLI model/tool/mcp 冒烟通过（2026-12-18 自动化部分完成）；GUI 手动清单待用户执行 `env -u NODE_OPTIONS target/debug/opencopilet-gui` 验证后勾选。
