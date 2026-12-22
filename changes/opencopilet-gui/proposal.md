# Proposal: opencopilet-gui

用 gpui 给 opencopilet 增加桌面 GUI：界面布局与 WorkBuddy 主界面一致，可视化配置大模型与 MCP，左侧任务列表 + 中间页签（Agent 对话 / CLI 终端）。

## 范围

### 新增 crate

`gui/`（`opencopilet-gui`），加入 workspace members。依赖：`gpui 0.3`（官方独立版，2026-12 发布，已验证可解析）、`opencopilet-llm`、`opencopilet-mcp`、`opencopilet-agent`、`opencopilet-common`。

依赖方向：`common ← llm/mcp ← agent ← gui`，`cli` 保持不动。

### 界面布局（对齐 WorkBuddy 主界面）

- **左侧边栏**：顶部「新建任务」按钮；下方任务列表（可点击切换，右键/悬停可关闭）。
- **中间主区域**：页签（tab）形式，每个任务对应一组页签，可切换：
  - **Agent 对话页签**：消息流（用户/助手/工具调用卡片）+ 底部输入框，输入自然语言发送给 Agent 执行；工具调用显示确认按钮（对应 TerminalConfirm 语义，改为界面内 y/n 按钮）。
  - **CLI 页签**：伪终端（输入行 + 滚动输出区），执行 `opencopilet` 子命令（config/connect/tool/agent --help 等），回显 stdout/stderr。复用 `clap` 解析逻辑需要把 `cli` 包的命令处理重构为可库调用（新增 `opencopilet_cli::run(args)` 库入口，保留二进制）。

### 可视化配置

- 「设置」入口（左侧栏底部或页签）：表单编辑 model / base_url / api_key，MCP server 的 url / token（增删改），保存走 `opencopilet-common` 的 `config::save`（0600 权限语义不变）。

### Agent 复用

- 复用 `opencopilet-agent::Agent`（`run_once` / `continue_chat` / `initial_messages`）。
- `Confirm` trait 已有界面友好抽象：GUI 实现 `GuiConfirm`，用异步通道把「待确认调用」发给界面，等待按钮点击。
- 任务 = 一个 `Agent` 实例 + 独立 messages 历史，任务间不共享上下文。

## 非目标

- 不改 `cli`/`agent`/`llm`/`mcp`/`common` 的现有行为（除 `cli` 增加 `run()` 库入口这一最小重构）。
- 不做多窗口、不做 MCP server 连接池管理界面（连接仍按配置在任务启动时建立）。
- 不做终端模拟（无 PTY/颜色转义解析），CLI 页签为「命令 → 文本输出」。

## 验收

1. `cargo build --workspace` 通过，`cargo run -p opencopilet-gui` 启动窗口。
2. 左侧可新建/切换/删除任务；任务对应页签可在 Agent / CLI 间切换。
3. 设置页可编辑并保存大模型与 MCP 配置，重新打开显示已保存值。
4. Agent 页签输入问题能返回回答（需真实 key，手动验收）；CLI 页签能执行 `config show` 等命令并回显。
5. 离线单元测试：配置表单读写、任务列表状态管理、cli `run()` 库入口。

## 风险

- **gpui 0.3 API 文档少**：官方独立版刚发布，API 稳定性风险中等；用最小 surface（列表、按钮、文本输入、页签手动实现）降低耦合。
- **macOS 专用 API**：gpui 在 macOS 用 Metal/objc2，构建时间会明显增长（首次 +5~10 分钟）。
- **GUI 确认交互**：`Confirm` 是同步 `ask()`，GUI 需异步等待用户点击——用 std::sync::mpsc + gpui 后台任务桥接，这是本 change 最复杂的一点。
- **cli 重构**：`main.rs` 拆出库入口需要小心保持 clap 行为不变，用现有二进制 smoke test 兜底。

## 验证方式

- `cargo test --workspace`
- `cargo build --workspace && cargo run -p opencopilet-gui` 手动启动
- 离线可自动化：配置表单、任务状态、cli 库入口单测；GUI 本体与真实 key 对话为手动验收项
