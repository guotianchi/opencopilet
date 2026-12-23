# proposal：Agent 长期记忆（AGENTS.md + MemoryMiddleware）

## Why

当前 harness 每个 chat 请求都会重新 `build_agent`（`harness/src/opencopilet_harness/agent_factory.py:57`），任务 workspace 按 `~/OpenCopilet/workspace/task-{task_id}` 隔离（`gui/src/agent_session.rs:187-189`），跨任务不共享任何上下文。用户偏好、环境约定、长期事实在换任务后全部丢失。

deepagents 0.7.53 原生提供 `memory: list[str]` 参数：传入 AGENTS.md 路径即自动挂载 `MemoryMiddleware`，启动时经 backend 读文件注入 system prompt，并在 `<memory_guidelines>` 中指示 agent 用 `edit_file` 自主维护记忆。经 /grill-me 两轮确认，Q1–Q9 全部按推荐锁定。

## 已锁定的关键决策

| 决策点 | 结论 |
|--------|------|
| Q1 记忆范围 | 跨任务全局共享一份 |
| Q2 实现机制 | 原生 `memory=`（AGENTS.md + MemoryMiddleware），不自建 Store / 向量检索 |
| Q3 写入方式 | agent 自主用 `edit_file` 写入；`edit_file` 不在 `dangerous_tools`，不弹确认 |
| Q4 读取范围 | react 主 agent 与 orchestrator 子任务全部注入（均经 `build_agent`） |
| Q5 文件位置与初始内容 | `~/.config/opencopilet/memory/AGENTS.md`，首启写入三段模板（用户偏好 / 环境与约定 / 长期事实） |
| Q6 改动边界 | 只改 Python（`agent_factory.py`），不动协议 / Rust / GUI |
| Q7 guidelines | 沿用上游默认英文 `MEMORY_SYSTEM_PROMPT` |
| Q8 默认 general-purpose 子 agent | 不注入（上游默认行为），编排子任务因独立 `build_agent` 已覆盖 |
| Q9 验证 | py_compile + mock 断言，不做真实模型 E2E |

## What Changes

`harness/src/opencopilet_harness/agent_factory.py`：

- 新增 `_MEMORY_TEMPLATE`、`_memory_path()`（`expanduser` 成绝对路径，因 `LocalShellBackend(virtual_mode=False)` 不展开 `~`）、`_ensure_memory_file()`（不存在则建目录并写模板，已存在不覆盖——`edit_file` 不会新建文件）。
- `build_agent` 的 `create_deep_agent(...)` 增加 `memory=[_ensure_memory_file()]`。

## 行为说明

- 每次请求重新构建 agent，state 无 `memory_contents`，`MemoryMiddleware.before_agent` 每次从磁盘重读，记忆保存后下一轮即生效。
- `MemoryMiddleware.modify_request` 用 `append_to_system_message` 把 `<agent_memory>` 块追加到现有中文 system prompt 之后，不改写原提示。
- `sessions.db` / `config.toml` / `mcp.json` 同在 `~/.config/opencopilet/`，记忆文件与它们同目录。

## 非目标

- 向量语义检索 / `BaseStore` 结构化记忆（需 embedding 模型配置）
- GUI 查看/编辑记忆入口
- 记忆写入的路径级 HITL 确认
- 默认 general-purpose 子 agent 的记忆注入

## 验收标准

1. `build_agent` 传给 `create_deep_agent` 的 `memory` 为 `~/.config/opencopilet/memory/AGENTS.md` 展开后的绝对路径。
2. 首次调用创建该文件并写入三段模板；已存在时不覆盖其内容。
3. `LocalShellBackend` 能读到该文件；`MemoryMiddleware.before_agent` 能把内容写入 `memory_contents`，`modify_request` 能注入 system prompt。
4. react 主 agent 与 orchestrator 子任务（均经 `build_agent`）都带 `memory=`。
5. `py_compile` 通过；现有 `orchestrator-tests.py` 与 Python mock 验证不回归。

## 风险

- 记忆文件位于 workspace 之外，`write_file`/`edit_file` 对其操作走 `LocalShellBackend` 绝对路径放行逻辑（`virtual_mode=False`），需确认可写。
- 记忆内容会进入 system prompt，体积过大将增加 token 成本；依赖模型按 guidelines 自行控制。
- 上游 `MEMORY_SYSTEM_PROMPT` 为英文，中文模型按其指令执行，效果需实际使用观察。
