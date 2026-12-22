# Proposal: opencopilet-task-delete-menu

## Why

任务列表一旦创建就无法删除，重启后历史任务会一直累积，用户需要移除废弃任务的入口。桌面应用的惯例是在列表行右侧提供「⋯」菜单承载删除等行级操作。

## What Changes

1. 左侧栏每个任务行右侧新增「⋯」按钮；点击出现下拉菜单，菜单含「删除」项；点击「删除」移除该任务。
2. 删除同时作用于内存状态与 SQLite 持久化数据（`gui/src/db.rs` 新增 `delete_task`，单事务删 messages + tasks）；删除当前任务时 active_task 切到相邻任务。

## Scope

- 影响文件：`gui/src/db.rs`、`gui/src/app_state.rs`、`gui/src/main.rs`
- 不做删除二次确认/回收站；不动 Agent 会话与 CLI 逻辑

## Acceptance

- `cargo test --workspace` 全绿（新增 db 删除测试与 AppState 删除测试）
- 手动：点 ⋯ 出菜单 → 删除 → 行消失 → 重启后不复活

## Risks

- DB 删除失败时内存已删但磁盘残留（仅记日志，重启会复活该任务，可再删）
