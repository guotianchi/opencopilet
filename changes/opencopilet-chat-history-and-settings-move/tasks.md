# Tasks: opencopilet-chat-history-and-settings-move

## Tasks

- [x] 1 `gui/src/db.rs`：SQLite 初始化（建表）+ insert_task/insert_message/load_messages/load_tasks API + 单测（临时 HOME 隔离）
- [x] 2 `gui/src/app_state.rs`：AppState 持有 Mutex&lt;Connection&gt;；send_draft/poll_agent 落库；new() 恢复历史任务与消息；单测更新
- [x] 3 `gui/src/main.rs`：标题栏右上角「⚙ 设置」按钮；左栏移除设置按钮
- [x] 4 全量构建 + cargo test --workspace + 手动验证清单输出
