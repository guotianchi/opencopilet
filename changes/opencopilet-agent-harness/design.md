# Design: opencopilet-agent-harness

> 设计树经 grilling 四轮确认（2026-12-18），本文记录落地形态。路线 B：Python Deep Agents 为执行核心，Rust 收缩为接口层。

## 1. 架构总览

```
┌─────────────┐   stdio 行 JSON   ┌──────────────────────────────┐
│ CLI (Rust)  │──(子进程,每请求)──▶│                              │
└─────────────┘                   │  opencopilet_harness (Python) │
┌─────────────┐   stdio 行 JSON   │  Deep Agents + LangGraph      │
│ GUI (Rust)  │──(常驻 --serve)──▶│  sessions.db (SQLite WAL)     │
└─────────────┘                   └──────────────┬───────────────┘
                                                 │ 直连
                                          ┌──────▼───────┐
                                          │ MCP 服务(远程) │
                                          └──────────────┘
```

- Rust 是唯一配置权威：每请求传 model 三件套 / mcp_servers / dangerous_tools / stop 条件 / workspace_root。Python 无状态读配置（除 sessions.db 持久化）。
- CLI 子进程：`opencopilet agent` → spawn `uv run python -m opencopilet_harness`（cwd=当前目录，workspace_root=cwd）→ 写请求行 → 流式收事件 → 进程退出。
- GUI 常驻服务：MainWindow 启动时拉起 `--serve`，ping 健康检查，崩溃自动重启（带退避），应用退出时清理。所有对话与任务管理走此通道。

## 2. 事件协议（双端单一来源：protocol.py / protocol.rs）

行分隔 JSON（每行一个对象，UTF-8）。字段向后兼容：未知字段忽略。

### 2.1 请求（Rust → Python）

```json
{"type":"request","id":"req-1","action":"chat","task_id":7,
 "model":{"name":"gpt-4o","base_url":"…","api_key":"…"},
 "workspace_root":"/abs/path",
 "mcp_servers":[{"name":"github","url":"…","headers":{"Authorization":"Bearer …"}}],
 "dangerous_tools":["write_file","shell"],
 "stop":{"max_rounds":50,"timeout_sec":900,"subagent_depth":1},
 "messages":[{"role":"user","content":"…"}]}
```

- `messages`：完整历史（GUI 从 sessions.db 读出回放，CLI 单条）。role ∈ user/assistant。
- 管理动作：`task.create{title,model_name}` / `task.list{}` / `task.delete{id}` / `task.set_model{id,model_name}` / `task.messages{id}` / `ping{}`。响应 `{"type":"result","id":…,"ok":true,"data":…}` 或 `result`+`ok:false`+`message`。

### 2.2 事件（Python → Rust）

| type | 字段 | 触发 |
|------|------|------|
| token | text | LLM 流式输出片段 |
| tool_call | name, args | 工具开始执行 |
| tool_result | name, ok, result | 工具执行完成 |
| todos_update | todos[{content,status}] | write_todos 调用 |
| subagent_start / subagent_done | task / summary | task 工具派生/回收 |
| confirm_request | confirm_id, summary | 危险工具待确认（Python 挂起） |
| done | answer | 请求完成 |
| error | message | 失败（含部分失败） |

Rust → Python 确认回传：`{"type":"confirm_response","id":"req-1","confirm_id":"c1","allow":true}`。

### 2.3 顺序保证

单请求内事件按发生序；确认挂起期间 Python 不产出该请求的后续事件，但 ping 与其他请求的管理动作仍响应（常驻模式 asyncio 双任务：读循环 + 执行队列）。

## 3. Python 侧组成

- **agent_factory.py**：`create_deep_agent(model=ChatOpenAI(base_url,api_key,model), tools=[…mcp…], system_prompt=…)`；停用默认文件系统后端改绑 workspace_root 的本地盘后端；subagent 递归深度=stop.subagent_depth。
- **confirm.py**：工具包装器，`name in dangerous_tools` 时发 confirm_request 并 `await` 响应行；超时（= stop.timeout_sec）视为拒绝。
- **storage.py**：`sessions.db`（WAL）：`tasks(id INTEGER PK, title TEXT, created_at INTEGER, model_name TEXT)` + `langgraph.checkpoint.sqlite.SqliteSaver`（thread_id=task_id）。task.messages 从 checkpointer 线程状态读出映射为 `{role,content}`。
- **workspace.py**：本地盘文件系统后端，根=workspace_root，路径越界拒绝。
- **__main__.py**：无参=单次（stdin 一行请求→stdout 事件→退出）；`--serve`=常驻（asyncio 读循环）。

## 4. Rust 侧组成（agent/src/harness/）

- **protocol.rs**：Request/Event/ConfirmResponse/ManageAction serde 类型 + 测试（与 protocol.py 样例对拍）。
- **subprocess.rs**：`HarnessSubprocess::spawn(python_cmd, req) -> impl Stream<Event>`；内部：写请求行 → BufReader 按行解析 → done/error 结束；超时与 panic 保护。
- **service.rs**：`HarnessService`（GUI）：start/ensure_running/restart_with_backoff/shutdown；连接复用同一 stdio 通道，请求 id 关联响应；ping 健康检查。
- **storage_client.rs**：`task.create/list/delete/set_model/messages` 的类型化封装（GUI 用）。

环境引导（期 4）：`harness/.venv` 缺失 → `uv sync --frozen`（cwd=harness/）；uv 不存在 → 错误提示 `curl -LsSf https://astral.sh/uv/install.sh | sh`。

## 5. 消费端接线

- **CLI**（cli/src/lib.rs handle_agent）：事件循环——token→print!；todos/subagent/tool→灰色过程行（stderr）；confirm_request→终端 y/N→confirm_response；done→answer；error→stderr+exit code 1。
- **GUI**（agent_session.rs 重写）：
  - 会话改由 HarnessService 承载：发 chat 请求（messages=历史+新输入），token 追加「正在生成的 assistant 消息」，done 固化，error→Info 消息。
  - 过程事件→`ChatMessage::Info`（现有通道）。
  - confirm_request→`ConfirmRequest`（现有确认条 UI）→confirm_response。
  - app_state：tasks 来自 storage_client.task.list；new_task/delete_task/set_task_model 改 IPC；restore_history→task.messages；db.rs/chrono rusqlite 删除。
  - 降级：service 启动失败→tasks 空 + 状态横幅 + 重试按钮。

## 6. 删除清单与保留项

- 删：`agent/src/loop_.rs`（Agent/Confirm/TerminalConfirm）、`llm/` crate（workspace 成员与 gui/cli 依赖行）、`gui/src/db.rs`、rusqlite、`opencopilet-llm` 依赖。
- 留：`Tool` trait + `local_tools.rs` + `mcp_tools.rs` + `mcp/` crate（`opencopilet tool` 仍走 Rust 直连）；Rust 本地工具与 Python 内置工具短期重复（thin，文档标注）。
- `llm` 暂留改删：grilling Q4 最终用户选 A（一并删除）。

## 7. 测试与验证

- 单元：protocol.rs serde 往返；subprocess.rs 假入口对拍；storage_client 类型化封装。
- 集成：`cargo test --workspace`；CLI 端到端（隔离 HOME + 假 MCP url 的失败降级路径）；GUI 手动清单。
- 手动清单：CLI 流式/过程行/y/N/停止条件；GUI 任务持久化、重启恢复、确认条、流式、工作区隔离、降级横幅。

## 8. 分期

期 1 脚手架+单次 chat → 期 2 事件协议完备（CLI 完整体验）→ 期 3 GUI 常驻+存储替换 → 期 4 删除清理+引导+文档。每期结束可验证（见 tasks.md）。
