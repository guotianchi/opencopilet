# Tasks: opencopilet

按依赖顺序执行，每个阶段附带验证方式。验证命令统一在 workspace 根运行。

- [x] 1 **workspace 骨架与旧代码清理**：根 `Cargo.toml` 改为 `[workspace]` + `members = ["common","llm","mcp","agent","cli"]` + `resolver = "2"`；删除 `src/` 下全部旧文件；创建五个 package 最小骨架（各含 `Cargo.toml` 与 `src/lib.rs`，cli 为 `src/main.rs`）；cli 用 clap derive 建 `config`/`connect`/`tool`/`agent` 四个子命令骨架（仅帮助文本）；依赖方向 `common ← llm/mcp ← agent ← cli`，禁止反向或跨层；清理旧 `rand`/`trpl`，按需加入 `clap`/`anyhow`/`serde`/`tokio`/`rmcp` 等。**验证**：`cargo build --workspace`；`cargo run -p opencopilet-cli -- --help` 显示四个子命令。

- [x] 2 **common：配置模型与读写**：定义 `Config`/`ModelConfig`/`McpServerConfig`（servers 用 map 支持多个）；配置路径 `~/.config/opencopilet/config.toml`，用 `toml` 序列化；写入时设置文件权限 0600（Unix）；仓库根 `.gitignore` 加入配置与密钥条目防误提交；单元测试覆盖序列化/反序列化、默认路径、权限检查（不依赖真实用户目录）。**验证**：`cargo test -p opencopilet-common`。

- [x] 3 **cli config 命令**：实现 `opencopilet config set model <name>` / `set base_url <url>` / `set api_key <key>` 与 `config show`（api_key 脱敏）；处理未初始化配置、无效 TOML 等错误路径。**验证**：`cargo run -p opencopilet-cli -- config set model test` 后 `config show` 显示正确；生成文件权限为 0600。

- [x] 4 **mcp：rmcp 客户端封装与多 server 管理**：基于 `rmcp` 实现远程 HTTP transport，连 `https://api.githubcopilot.com/mcp/`，带 `Authorization: Bearer <PAT>`；`McpManager` 按 servers map 管理多个连接；列出工具（name/description/input schema）与调用工具透传 JSON 参数；`connect github` 引导输入 PAT → 写入 `servers.github` → 试连列工具确认；`tool list` / `tool call <name> --input '{...}'` CLI 命令。**验证**：`cargo test -p opencopilet-mcp`（mock HTTP 测协议层）；有 PAT 时 `tool list` 返回真实 GitHub 工具列表。

- [x] 5 **llm：Provider trait 与 OpenAI 兼容实现**：`Provider` trait `chat(messages, tools) -> response`（含文本或 tool_calls）；OpenAI 兼容实现 `POST {base_url}/chat/completions`，序列化 tools/tool_calls，base_url 可指向本地 Ollama；用 `async-trait` + `reqwest`，错误统一进 `anyhow`；单元测试用 mock HTTP server 返回带 tool_call 的响应验证解析。**验证**：`cargo test -p opencopilet-llm`。

- [x] 6 **agent：单次问答循环**：本地工具集（读写文件、执行 shell，统一 Tool trait）；汇总 MCP 工具 schema + 本地工具 schema 传给 LLM；循环——LLM 回文本则结束、回 tool_calls 则执行并回灌结果再继续；权限确认——写文件/删除/shell 打印摘要等 `y/n`，只读自动；`opencopilet agent "<问题>"` 单次入口。**验证**：`cargo test -p opencopilet-agent`（mock Provider 验证循环与确认分支）；有真实 key 时单次问答端到端。

- [x] 7 **agent：REPL 多轮对话**：`opencopilet agent` 无参进入 REPL；保留 messages 历史上下文，每轮复用同一 Provider 与工具集；退出命令（`:quit`/Ctrl-D）、空输入、错误恢复。**验证**：手动 REPL 连续多轮提问，上下文保持。

- [ ] 8 **集成测试与端到端验收**：用真实 API key + GitHub PAT 跑查询指定仓库 open issues；覆盖 config → connect → tool list → agent 完整链路；记录哪些用例依赖真实密钥、哪些可离线；无密钥时不得伪造 pass。**验证**：`cargo test --workspace`；真实密钥下端到端命令序列。

> 任务 8 阻塞：当前会话未提供真实 OpenAI 兼容 API key 与 GitHub PAT。离线 mock 与本地假 LLM 只覆盖协议、循环和 REPL 逻辑，不能替代真实 MCP 握手与端到端验收；需用户提供密钥后补跑。
