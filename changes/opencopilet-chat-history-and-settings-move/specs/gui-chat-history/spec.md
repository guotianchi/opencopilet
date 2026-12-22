# Spec: gui-chat-history-and-settings-entry

## ADDED Requirements

### Requirement: Agent 对话记录持久化

GUI SHALL 把每个任务的对话消息（user/assistant/info）持久化到 SQLite 数据库 `~/.config/opencopilet/history.db`，并在应用启动时恢复任务列表与消息。

#### Scenario: 发送用户消息落库

- **WHEN** 用户在 Agent 页签发送一条消息
- **THEN** `send_draft` 把该消息以 role=user 写入 `messages` 表
- **AND** 写入失败时仅记录日志，消息发送不受影响

#### Scenario: Agent 回答回传落库

- **WHEN** 后台会话线程回传 assistant/info/error 消息且 `poll_agent` 取到
- **THEN** 该消息写入 `messages` 表（role=assistant/info/error）
- **AND** 写入失败时仅记录日志

#### Scenario: 重启恢复历史

- **WHEN** 应用启动且 `history.db` 存在历史数据
- **THEN** 任务列表与各任务消息按时间顺序恢复
- **AND** 后台 Agent 会话不恢复（task_agents 为空），再次提问时新起会话

### Requirement: 设置入口位于标题栏右上角

GUI SHALL 把「⚙ 设置」入口放在应用标题栏右端，并从左侧栏移除该入口。

#### Scenario: 点击右上角设置按钮

- **WHEN** 用户点击标题栏右上角「⚙ 设置」
- **THEN** 打开/关闭设置页（与原左侧栏按钮行为一致）
