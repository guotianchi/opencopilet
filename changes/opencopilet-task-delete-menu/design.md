# Design: opencopilet-task-delete-menu

## 数据层

- `db::delete_task(conn, id)`：`unchecked_transaction` 内先删 `messages`（按 task_id）再删 `tasks`（按 id），提交；失败返回 Err 由调用方记日志

## 状态层

- `AppState::delete_task(id)`：移除 `task_agents`（Drop 掉会话通道，后台线程自然退出）、`cli_outputs`、`tasks.retain`；删除当前任务时 active_task 取前一个任务，否则取新的第一个，空则 None；随后调用 `db::delete_task`

## 界面

- 任务列表由 `.children(map)` 改为 `flat_map`：每个任务行后可跟一个内联菜单行（`task_menu_open == Some(id)` 时）
- 任务行布局改 flex 行：标题 flex_1 + 「⋯」按钮；「⋯」on_click 里 `cx.stop_propagation()` 防止触发行选中，并切换 `task_menu_open`
- 菜单行：圆角深色块，「🗑 删除」红字，点击调 `AppState::delete_task` 并关闭菜单
- 内联流式菜单（非绝对定位）：无重叠/裁剪问题，实现最稳

## 取舍

- 不做二次确认（用户未要求；删除后重启不复活即数据层生效）
- 点击其他任务行时顺带关闭已开菜单
