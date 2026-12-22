# Proposal: opencopilet-chat-history-and-settings-move

## Why

当前 GUI 的 Agent 对话记录只存在内存里，关闭窗口即丢失，用户无法回看历史会话；设置入口放在左侧栏中部，位置偏离常规桌面应用的顶部工具栏习惯，不易发现。把对话记录持久化到 SQLite 可以在重启后恢复任务列表与消息流，把设置按钮挪到窗口标题栏右上角符合 macOS 应用布局惯例。

## What Changes

1. Agent 对话记录持久化：`rusqlite`（bundled）落库到 `~/.config/opencopilet/history.db`，表 `tasks(id, title, created_at)` 与 `messages(id, task_id, role, content, created_at)`；用户消息在 `send_draft` 写入，assistant/info 在 `poll_agent` 写入（UI 线程单一写入口）；`AppState::new` 时读库恢复任务与消息；DB 错误只降级（eprintln）不阻塞对话。
2. 设置按钮迁移：从左侧栏移除「⚙ 设置」，改放到应用标题栏右端（右上角），点击行为复用现有 `open_settings` 逻辑。

## Scope

- 影响文件：`gui/Cargo.toml`（+rusqlite）、`gui/src/db.rs`（新建）、`gui/src/app_state.rs`、`gui/src/main.rs`
- 不改动：`common/llm/mcp/agent/cli` 各 crate、CLI 页签输出（保持内存）、Agent 会话线程（不持久化跨进程上下文）

## Acceptance

- `cargo test --workspace` 全绿（基线 25 通过）
- 新增 DB roundtrip 单测（临时 HOME 隔离）
- 手动：发消息后重启 GUI，任务与消息仍在；右上角设置按钮可打开设置页

## Risks

- rusqlite bundled 首次编译约 +1–2 分钟
- 历史恢复后 task_agents 为空，再提问新起会话（预期）
- DB 写失败丢该条历史（降级可接受）
