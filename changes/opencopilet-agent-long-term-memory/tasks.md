# Tasks: opencopilet-agent-long-term-memory

按依赖顺序执行。验证命令统一在仓库根运行。

- [x] 1 **记忆路径与初始化**：`harness/src/opencopilet_harness/agent_factory.py` 新增 `_MEMORY_TEMPLATE`、`_memory_path()`（expanduser 绝对路径）、`_ensure_memory_file()`（首次建目录写模板，已存在不覆盖）。**验证**：`memory-tests.py` 的 `MemoryFileTests` 3 用例通过（首次创建模板 / 已存在不覆盖 / 绝对路径）。

- [x] 2 **接入 build_agent**：`create_deep_agent(...)` 增加 `memory=[_ensure_memory_file()]`。**验证**：`memory-tests.py` 的 `BuildAgentMemoryTests` 断言 `memory` 为展开后的绝对路径；react 与 orchestrator 子任务均经 `build_agent` 命中。

- [x] 3 **注入链路验证**：断言 `MemoryMiddleware.before_agent` 能把记忆文件内容读入 `memory_contents`、注入 system prompt（不依赖真实模型）。**验证**：`memory-tests.py` 的 `MemoryInjectTests` 通过。

- [x] 4 **回归验证**：`orchestrator-tests.py`（在 `harness` 目录执行）4/4 全绿；`cargo test --workspace` 33 通过 0 失败。**验证**：命令输出见本 change 目录 `verification.log`。
