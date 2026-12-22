# Proposal: opencopilet-settings-window

## Why

设置项增多（多模型 + 多 MCP + 工具）后，主窗口内的单页表单无法承载列表化管理；用户需要独立设置窗口与分页导航，并要求在 Agent 对话与 CLI 两个入口都能选择模型。

## What Changes

1. 设置独立窗口：右上角「⚙ 设置」打开新窗口，左栏「模型 / MCP 服务 / 工具配置」三页签；主窗口旧内嵌设置页移除。
2. 多模型：`Config.models: Vec<ModelConfig>`（旧 `model` 字段兼容迁移）；模型页「+ 新建模型」表单展开式编辑，列表行右侧编辑/删除。
3. MCP 页：「编辑配置文件」按钮调用系统默认编辑器打开 `~/.config/opencopilet/config.toml`（不存在则先创建带示例注释的模板，0600），新建/编辑/删除直接在文件 `[servers]` 段进行；列表只读展示 + 刷新按钮。
4. 工具配置页：只读扫描 `~/.agent/skills/` 子目录列表（名称 + SKILL.md 首行描述），目录缺失显示空态。
5. 模型选择器：Agent 输入框右下角显示当前模型，点击弹菜单选择（每任务记忆，tasks 表加 model_name 列）；CLI 新增 `agent --model <name>`，`config show` 展示多模型。

## Scope

- 影响文件：`common/src/config.rs`、`cli/src/lib.rs`、`agent/src/lib.rs`（装配取模型处）、`gui/src/db.rs`、`gui/src/app_state.rs`、`gui/src/agent_session.rs`、`gui/src/settings_window.rs`（新建）、`gui/src/main.rs`
- 不做：编辑弹窗（用表单展开）、多会话并发不同模型的热切换（新会话生效）

## Acceptance

- `cargo test --workspace` 全绿（common/cli/db/app_state 新增测试）
- 手动：设置新窗口三页签可用；模型/MCP 增删改重启仍在；Agent 输入框右下角切换模型生效；CLI `agent --model` 生效；工具页列出技能

## Risks

- models 迁移：旧配置首次读取自动迁移，写回为新格式；旧版本二进制读新配置会忽略 models（可接受的向前不兼容）
- tasks 加列：ALTER TABLE ADD COLUMN，旧库自动升级
- ~/.agent/skills 不存在：空态提示，不报错
