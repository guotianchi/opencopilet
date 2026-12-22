# Tasks: opencopilet-gui

按依赖顺序执行。验证命令统一在 workspace 根运行。

- [x] 1 **cli 库入口重构**：`cli/src/main.rs` 拆出 `run<I: IntoIterator<Item = String>>(args: I) -> Result<()>` 库入口（clap 解析 + 分发逻辑不变），`main()` 调用 `run(std::env::args().skip(1))`；`Cargo.toml` 增加 `[lib]` 段。**验证**：`cargo build -p opencopilet-cli`；二进制 `--help`、`config show` 行为不变；`cargo test --workspace`。

- [x] 2 **gui crate 骨架**：创建 `gui/`（`opencopilet-gui`），workspace members 注册；依赖 gpui 0.3 + 内部包；实现最小 gpui 窗口（标题 + 占位文本）证明平台层可用。**验证**：`cargo build --workspace`；`cargo run -p opencopilet-gui` 手动确认窗口弹出。

- [x] 3 **任务列表与页签骨架**：左侧栏「新建任务」按钮 + 任务列表（选中态、删除）；中间页签容器，每任务含 Agent / CLI 两个页签，可切换；任务状态用 gpui Entity 管理。**验证**：离线单测任务增删/选中状态流转；手动确认界面布局与交互。

- [x] 4 **设置页：可视化配置**：设置表单（model/base_url/api_key 与 MCP server 列表增删改），读写走 `opencopilet-common::config`；保存后 `config show` 可见、文件权限保持 0600。**验证**：临时 HOME 下单测表单保存/回读 roundtrip；手动确认界面。

- [x] 5 **CLI 页签执行**：复用 `opencopilet_cli::run()` 在后台线程执行命令，捕获 stdout/stderr 回显到输出区（避免阻塞 UI）；支持连续多条命令。**验证**：单测 `run()` 捕获输出；手动执行 `config show`、`tool list github` 回显正确。

- [x] 6 **Agent 页签对话**：任务启动时构建 Provider + 连接配置的 MCP server + 汇总工具 + `Agent`；`GuiConfirm` 桥接（后台线程 ask → 界面确认按钮 → 结果回传）；消息流渲染（用户/助手文本/工具调用摘要）；REPL 历史用 `initial_messages` + `continue_chat`。**验证**：mock Provider 单测消息流转；真实 key 手动端到端问答。

- [x] 7 **集成验收**：`cargo test --workspace`；完整手动链路——设置页配 key → 新建任务 → Agent 页签提问 → CLI 页签 `tool list github`；记录依赖真实 key 的手动项。
