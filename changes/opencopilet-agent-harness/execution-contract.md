# Execution Contract: opencopilet-agent-harness

> 批准来源：grilling 四轮确认完整设计树后，用户明确指示「按照上面的方案，分期执行」。
> 权威执行记录：`.superpowers/sdd/execution-plan.json`（schema_version 2，inline，final review）。

## Intent Lock

Rust 收缩为 CLI/GUI/配置入口 + 桥接层；核心 Agent 替换为 Python Deep Agents（LangChain）的 ReAct+Harness。路线 B：集成 `deepagents` 包；CLI=每请求子进程，GUI=常驻 `--serve` 服务；IPC=stdio 行分隔 JSON 事件流；Rust 为配置权威；HITL=协议级 confirm_request/confirm_response；存储统一 Python 侧 `~/.config/opencopilet/sessions.db`（旧 history.db 不迁移，留档可删）。

## Scope

- In：harness/ Python 脚手架与四要素（todos/虚拟文件系统/子 agent 委派/停止条件）、Rust 协议层与子进程宿主、CLI 流式消费与确认、GUI 常驻服务与存储切换、删除 loop_.rs 与 llm/ crate、自动引导、README。
- Out：旧 history.db 数据迁移、GUI 手动点击验证（沙箱限制，需用户执行）、物理集成（merge/push）。

## Test Obligations

- `cargo test --workspace`：协议层 5 测试、subprocess 2 集成、CLI 8、GUI 11+1、service 集成 1（CRUD 往返）。
- Python 侧：confirm 三路径（allow/deny/超时）单测 + 端到端。
- 完整检查：`cargo build --workspace` 零警告。

## Batches

单波次 serial：1.1→4.4（见 tasks.md 顺序）。

## Constraints

- CLI 每请求接受冷启动；GUI 服务崩溃可重启。
- serve 模式单读循环分派请求与 confirm_response（双读者会抢 stdin 数据）。
- 代理环境不影响本地 fake server 验证（NO_PROXY 含 127.0.0.1）。

## Proof of Completion

- 全部任务勾选（3.5 GUI 手动清单除外，需用户执行并注明）。
- `cargo build --workspace` + `cargo test --workspace` 全绿。
- workflow complete 记录验证或 accepted-risk。
