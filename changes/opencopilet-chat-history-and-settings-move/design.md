# Design: opencopilet-chat-history-and-settings-move

## 数据层（gui/src/db.rs）

- rusqlite 0.37（bundled），库文件 `~/.config/opencopilet/history.db`，WAL 模式
- 表 `tasks(id INTEGER PRIMARY KEY, title TEXT, created_at INTEGER)`、
  `messages(id INTEGER PRIMARY KEY AUTOINCREMENT, task_id INTEGER, role TEXT, content TEXT, created_at INTEGER)`
- 索引 `idx_messages_task(task_id, created_at)`；open 幂等（IF NOT EXISTS）

## 接入点

- `AppState.db: Option<Connection>`（UI 线程单一写入口，无并发竞争）
- `AppState::open_with_history()`：open → restore_history（恢复 tasks/messages/next_id/active_task）；任何 DB 错误降级为内存运行
- `send_draft` 落 user 消息；`poll_agent` 落 assistant/info/error；`new_task` 落任务记录
- 失败策略：持久化错误仅 eprintln，不阻塞对话

## 设置入口迁移

- 左侧栏移除「⚙ 设置」块；标题栏行末新增同 id `open-settings` 按钮（hover/选中样式保留，行为复用 open_settings + push_settings_form）

## 备选与取舍

- 后台线程直写 DB（否决：多线程写竞争，需额外互斥）
- 恢复会话上下文（否决：超出范围，消息历史已可恢复）
