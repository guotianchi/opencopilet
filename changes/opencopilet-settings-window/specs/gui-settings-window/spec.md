# Spec: gui-settings-window-and-model-picker

## ADDED Requirements

### Requirement: 独立设置窗口

GUI SHALL 在点击主窗口右上角「⚙ 设置」时打开独立设置窗口；窗口左栏提供「模型 / MCP 服务 / 工具配置」导航，右侧主面板随选中项切换。主窗口 SHALL 不再包含内嵌设置页。

#### Scenario: 打开设置窗口

- **WHEN** 用户点击右上角「⚙ 设置」
- **THEN** 打开新窗口并默认选中「模型」页

### Requirement: 模型列表管理

设置窗口模型页 SHALL 提供「+ 新建模型」按钮与已配置模型列表；列表行显示模型名，右侧提供编辑与删除按钮。

#### Scenario: 新建模型

- **WHEN** 用户填写模型名 / API 根地址 / API 密钥并保存
- **THEN** 模型加入 `Config.models` 并写入配置文件

#### Scenario: 删除模型

- **WHEN** 用户点击某模型的删除按钮
- **THEN** 该模型从配置移除并持久化

### Requirement: MCP 配置文件编辑

设置窗口 MCP 页 SHALL 提供「编辑配置文件」按钮：配置文件（`~/.config/opencopilet/config.toml`）不存在时先创建带示例注释的模板（0600 权限），然后用系统默认文本编辑器打开；MCP 列表 SHALL 只读展示当前 `[servers]` 配置，并提供「刷新列表」按钮（外部编辑保存后刷新生效）。

#### Scenario: 新建 MCP 服务

- **WHEN** 用户点击「编辑配置文件」并在 `[servers]` 段添加服务后保存
- **THEN** 回到设置窗口点「刷新列表」，新服务出现在列表中

#### Scenario: 修改/删除 MCP 服务

- **WHEN** 用户在配置文件中直接修改或删除 `[servers]` 条目并保存
- **THEN** 回到设置窗口点「刷新列表」，列表反映最新配置

### Requirement: 工具配置列表

工具配置页 SHALL 只读展示 `~/.agent/skills/` 下各子目录（技能名 + SKILL.md 首行描述）；目录不存在或为空时展示空态提示。

#### Scenario: 查看技能列表

- **WHEN** 用户切到「工具配置」页
- **THEN** 列出 `~/.agent/skills/` 下每个子目录（名称与描述）
- **AND** 目录不存在或为空时显示空态提示而非报错

### Requirement: Agent 对话模型选择器

Agent 输入框右下角 SHALL 显示当前任务的模型名按钮；点击弹出模型菜单，选择后记录到该任务（tasks.model_name），下次会话装配使用该模型。

#### Scenario: 切换模型

- **WHEN** 用户在输入框右下角选择另一模型
- **THEN** 该任务后续提问使用所选模型；未指定时回落第一个模型

### Requirement: CLI 模型选择

CLI 的 `agent` 子命令 SHALL 支持 `--model <name>`；`config show` SHALL 列出全部模型名。

#### Scenario: 指定模型运行 agent

- **WHEN** 用户执行 `opencopilet agent --model <name> "提示"`
- **THEN** 使用名为 `<name>` 的模型装配会话
- **AND** 模型不存在时报错并列出全部可选模型名

## Modification: Config.models

`Config` 的单数 `model: Option<ModelConfig>` 字段 SHALL 变为 `models: Vec<ModelConfig>`；读取旧格式（`model` 字段）时自动迁移为列表首项；CLI `config set/show` 继续作用于第一个模型。
