# Tasks: mcpilot

按依赖顺序执行，每个阶段附带验证方式。验证命令统一在 workspace 根运行。

## 1. workspace 骨架与旧代码清理

- 根 `Cargo.toml` 改为 `[workspace]`，`members = ["common", "llm", "mcp", "agent", "cli"]`，`resolver = "2"`
- 删除 `src/` 下全部旧文件（`main.rs`、`lib.rs`、`math.rs`、`math/geometry.rs`、`common/`、`tests.rs`、`bin/`）
- 创建五个 package 的最小骨架：`Cargo.toml` + `src/lib.rs`（cli 为 `src/main.rs`）
- `cli` 建立 clap derive 命令树：`config` / `connect` / `tool` / `agent` 四个子命令骨架（仅帮助文本）
- 依赖方向：`common ← llm/mcp ← agent ← cli`，禁止反向或跨层
- 清理 workspace 依赖：移除旧 `rand`/`trpl`，按需加入 `clap`、`anyhow`、`serde`、`tokio`、`rmcp`、`reqwest` 等

验证：`cargo build --workspace`；`cargo run -p mcpilot-cli -- --help` 显示四个子命令

## 2. common：配置模型与读写

- 定义 `Config`、`ModelConfig`、`McpServerConfig`（支持多个 server 的 map）
- 配置路径 `~/.config/mcpilot/config.toml`，TOML 序列化（`toml` crate）
- 写入时设置文件权限 0600（Unix）
- 仓库根 `.gitignore` 加入配置与密钥相关条目防误提交
- 单元测试：配置序列化/反序列化、默认路径、权限检查（不依赖真实用户目录）

验证：`cargo test -p mcpilot-common`

## 3. cli config 命令

- `mcpilot config set model <name>` / `set base_url <url>` / `set api_key <key>`
- `mcpilot config show`（对 api_key 脱敏显示）
- 错误路径：未初始化配置时的提示、无效 TOML 的提示

验证：`cargo run -p mcpilot-cli -- config set model test` 后 `config show` 显示；检查生成文件权限为 0600

## 4. mcp：rmcp 客户端封装与多 server 管理

- 基于 `rmcp` 实现远程 HTTP transport 客户端，连接 `https://api.githubcopilot.com/mcp/`，`Authorization: Bearer <PAT>`
- `McpManager` 按配置里的 servers map 管理多个连接
- 列出工具（name / description / input schema）、调用工具并透传 JSON 参数
- `connect github` 引导：提示输入 PAT → 写入 `servers.github` 配置 → 试连并列出工具确认
- `tool list` / `tool call <name> --input '{...}'` CLI 命令，输出可读格式

验证：`cargo test -p mcpilot-mcp`（mock HTTP 测试协议层）；有 PAT 时 `tool list` 返回真实 GitHub 工具列表

## 5. llm：Provider trait 与 OpenAI 兼容实现

- `Provider` trait：`chat(messages, tools) -> response`，response 含文本或 tool_calls
- OpenAI 兼容实现：`POST {base_url}/chat/completions`，tools/tool_calls 序列化，支持 base_url 指向本地 Ollama
- 用 `async-trait` + `reqwest`（async）；错误统一进 `anyhow`
- 单元测试：mock HTTP server 返回带 tool_call 的响应，验证解析

验证：`cargo test -p mcpilot-llm`

## 6. agent：单次问答循环

- 本地工具集（读写文件、执行 shell，均实现统一 Tool trait）
- 汇总 MCP 工具 schema + 本地工具 schema 传给 LLM
- 循环：LLM 回复文本 → 结束；LLM 回复 tool_calls → 执行工具 → 结果回灌 → 继续
- 权限确认：写文件/删除/shell 操作打印摘要等待 `y/n`，只读工具自动执行
- `mcpilot agent "<问题>"` 单次入口

验证：`cargo test -p mcpilot-agent`（mock Provider 验证循环与确认分支）；有真实 key 时单次问答端到端

## 7. agent：REPL 多轮对话

- `mcpilot agent` 无参进入 REPL
- 保留对话上下文（messages 历史），每轮复用同一 Provider 与工具集
- 退出命令（`:quit` / Ctrl-D）、空输入处理、错误恢复

验证：手动 REPL 多轮连续提问，上下文保持

## 8. 集成测试与端到端验收

- 用真实 API key + GitHub PAT 跑：查询指定仓库 open issues
- 覆盖：config → connect → tool list → agent 问答完整链路
- 记录哪些用例依赖真实密钥、哪些可离线；无密钥时不得伪造 pass

验证：`cargo test --workspace`；真实密钥下端到端命令序列
