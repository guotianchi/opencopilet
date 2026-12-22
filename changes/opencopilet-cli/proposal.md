# Proposal: opencopilet

## 背景

当前 `rust-scaffold` 是单 crate 的 Rust 练习骨架（`src/` 下全是 Rust 基础语法示例）。目标是把它重构为一个 workspace，开发 `opencopilet`：一个类 opencode 的 CLI 工具，能配置 OpenAI 兼容大模型、引导连接远程 GitHub MCP 服务、通过 CLI 命令操作 MCP 工具，并提供 agent 能力（自然语言驱动 MCP + 本地工具调用）。

## 范围

### 包含的决策（已与用户逐轮确认）

- 项目形态：workspace + 五个 package，现有 `src/` 练习代码全部删除
- 应用名：`opencopilet`
- 依赖：`clap`（derive）、`anyhow`
- 包结构：`common` / `llm` / `mcp` / `agent` / `cli`，依赖单向 `common ← llm/mcp ← agent ← cli`
- LLM：OpenAI 兼容协议 + `Provider` trait，可指向本地 Ollama
- 模型角色：两者都做——先做 CLI 直调 MCP，再加 agent 层
- MCP：用官方 `rmcp` crate；远程 HTTP + PAT（`https://api.githubcopilot.com/mcp/`）；配置支持多个 server，`connect` 引导默认连 GitHub
- 配置：`~/.config/opencopilet/config.toml`，token 明文存储，文件权限 0600，`.gitignore` 防止误提交
- agent 工具：MCP 工具 + 完整本地工具（读写文件、执行 shell）
- 权限：危险操作（shell / 写删文件）打印摘要并等待 `y/n` 确认，只读操作自动执行
- 对话：先 `agent "问题"` 单次问答，再加无参 REPL 多轮对话
- 测试：接真实服务集成测试（用户验收时提供 API key 与 GitHub PAT）

### 明确排除（非目标）

- OAuth 授权流程（首版 PAT）
- MCP server 端实现（本项目只做 client）
- TUI / 桌面端 / Web / 多会话并行
- 插件系统、skill 文件、自定义 slash command
- 撤销/重做

## 验收标准

1. `cargo build --workspace` 与 `cargo test --workspace` 通过（离线可跑的单元测试）
2. `opencopilet config set model/base_url/api_key`、`config show` 可用，配置文件权限为 0600
3. `opencopilet connect github` 引导输入 PAT，写入用户级配置
4. `opencopilet tool list` 能列出 GitHub MCP 工具；`opencopilet tool call <name> --input '{...}'` 能直调并返回结果
5. `opencopilet agent "问题"` 单次问答：LLM 产出工具调用 → 执行（危险操作有 `y/n` 确认）→ 结果回灌 → 循环到最终回答
6. `opencopilet agent` 无参进入 REPL，保留多轮上下文
7. 真实密钥下：用 GitHub MCP 查询一个仓库的 open issues，端到端走通（此项依赖用户提供 key/PAT，无密钥时仅验证到阶段 3 并显式标注该验收项未完成）

## 风险

- **密钥依赖**：集成测试与端到端验收需要用户提供的 OpenAI 兼容 API key 和 GitHub PAT。无密钥时只能验证到阶段 3，不能在测试中伪造 pass。
- **第三方 API 演进**：`rmcp`（约 3.6.0）与 OpenAI tools/tool_calls 格式仍在演进，封装代码可能需要按实际 API 调整。实现时以 crates.io 当前版本与官方 README 为准。
- **删除不可恢复**：当前目录不是 git 仓库，`src/` 旧代码删除后不可通过 git 恢复。用户已明确「现有代码可以删除」。
- **token 明文**：用户明确要求不走环境变量、明文写入配置。以 0600 权限 + `.gitignore` 降低泄露风险，但仍是已知风险，记录在案。
- **危险工具权限**：shell / 写删文件操作依赖 `y/n` 人工确认；自动执行路径仅限只读工具。若 LLM 产出越权调用，由确认环节拦截。
