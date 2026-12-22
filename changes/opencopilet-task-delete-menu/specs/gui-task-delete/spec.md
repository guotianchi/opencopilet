# Spec: gui-task-delete-menu

## ADDED Requirements

### Requirement: 任务行 ⋯ 菜单与删除

GUI SHALL 在左侧栏每个任务行右侧显示「⋯」按钮；点击弹出含「删除」项的菜单；点击「删除」后该任务从界面与 SQLite 持久化数据中移除。

#### Scenario: 打开行菜单

- **WHEN** 用户点击某任务行右侧的「⋯」
- **THEN** 该行下方出现含「删除」项的菜单
- **AND** 不触发任务切换

#### Scenario: 删除任务

- **WHEN** 用户在菜单中点击「删除」
- **THEN** 该任务从任务列表移除，后台会话与 CLI 输出一并清理
- **AND** `tasks` 与 `messages` 表中该任务数据被删除（单事务）
- **AND** 删除的是当前任务时，选中切到相邻任务（无相邻则为空态）

#### Scenario: 关闭菜单

- **WHEN** 菜单打开后用户点击其他任务行或再次点「⋯」
- **THEN** 菜单关闭
