# OpenCopilet

大模型 + MCP 工具助手：Rust 接口层（CLI / GUI）+ Python Deep Agents 执行核心。

## 架构

```
┌──────────────────────────────────────────────────────┐
│  Rust 接口层                                          │
│  ├─ cli/   opencopilet 二进制（model/mcp/tool/agent） │
│  └─ gui/   opencopilet-gui 桌面应用（gpui）            │
└───────────────┬──────────────────────────────────────┘
                │ stdio 行分隔 JSON 协议
                │ （agent/src/harness/protocol.rs
                │  ↔ harness/src/opencopilet_harness/protocol.py）
┌───────────────▼──────────────────────────────────────┐
│  Python 执行核心（harness/，uv 管理）                  │
│  ├─ agent_factory.py  create_deep_agent 装配         │
│  ├─ confirm.py        危险工具确认中间件              │
│  ├─ storage.py        sessions.db（任务 + 对话状态）  │
│  ├─ events.py         流式事件发射                    │
│  └─ __main__.py       单次模式 / --serve 常驻模式     │
└──────────────────────────────────────────────────────┘
```

- **CLI**：每个 `agent` 请求起一个 Python 子进程（接受冷启动），Rust 在内存里维护多轮历史。
- **GUI**：共用一个 `--serve` 常驻服务（`agent/src/harness/service.rs` 管理）；任务列表与
  对话历史经 IPC 读写 `~/.config/opencopilet/sessions.db`（tasks 表 + LangGraph
  SqliteSaver，thread_id = task_id）。
- **配置权威在 Rust**：模型三件套、MCP 服务、危险工具清单随每个请求传给 Python。
- **HITL**：危险工具调用时 Python 发 `confirm_request` 挂起，Rust 弹终端 y/N（CLI）
  或确认条（GUI），回传 `confirm_response` 后继续。

## 构建与运行

```sh
# Rust 侧（workspace：common / mcp / agent / cli / gui）
cargo build --workspace
cargo test --workspace

# Python 侧（首次构建/运行会自动 `uv sync --frozen`；也可手动）
cd harness && uv sync

# CLI
./target/debug/opencopilet model add ...   # 配置模型
./target/debug/opencopilet agent "你好"    # 单次问答
./target/debug/opencopilet agent           # REPL

# GUI
env -u NODE_OPTIONS ./target/debug/opencopilet-gui
```

`uv` 未安装时：`curl -LsSf https://astral.sh/uv/install.sh | sh`。

## Python 依赖（harness/pyproject.toml）

- `deepagents`（ReAct + Harness：todos 规划 / 虚拟文件系统 / 子 agent / 停止条件）
- `langgraph` + `langgraph-checkpoint-sqlite`（对话状态持久化）
- `langchain-openai`（模型接入，streaming）
- `langchain-mcp-adapters`（MCP streamable-http 直连）

## 分发注意

- GUI/CLI 分发需携带 `harness/` 目录；运行时按 exe 同级目录或
  `OPENCOPILET_HARNESS_DIR` 定位（当前按仓库布局推导）。
- `.venv` 缺失时自动 `uv sync --frozen`（需要 `uv.lock` 与网络或本地缓存）。
- 每任务工作区：`~/OpenCopilet/workspace/task-<id>`（CLI 为当前目录）。

## 协议（stdio 行分隔 JSON）

请求（Rust → Python）核心字段：`type:"request"`、`id`、`action`（chat / ping /
task.create / task.list / task.delete / task.set_model / task.messages）、`model`、
`messages`、`workspace_root`、`mcp_servers`、`dangerous_tools`、`stop`、`task_id`。
字段宽松解析：未知字段忽略，向后兼容。

事件（Python → Rust）：`token` / `tool_call` / `tool_result` / `todos_update` /
`subagent_start` / `subagent_done` / `confirm_request` / `done` / `error` /
`result`（管理动作）。确认回传：`{"type":"confirm_response","id":…,"confirm_id":…,"allow":bool}`。
双端单一来源：`protocol.rs` ↔ `protocol.py` 修改需同步。

## 存储

- 新存储：`~/.config/opencopilet/sessions.db`（Python 侧；tasks 元数据 + LangGraph
  checkpoint，WAL）。删除任务即删全部对话状态。
- 旧 `~/.config/opencopilet/history.db`（GUI rusqlite）已弃用且**不迁移**；升级后
  GUI 任务列表来自 sessions.db，旧对话记录保留在原文件中留档，可手动删除。
