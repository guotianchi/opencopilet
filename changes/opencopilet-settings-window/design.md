# Design: opencopilet-settings-window

## 数据层（common/src/config.rs）

- `Config { models: Vec<ModelConfig>, servers: HashMap<...> }`，`#[serde(default)]`
- 旧格式兼容：自定义 Deserialize 不可行（字段名不同），改为保留 `model: Option<ModelConfig>`（`#[serde(default)]`）作为「迁移源」：
  - `Config::normalized()`：读取后若 `models` 空且 `model` 有值，迁入首位；保存时写 `models` 并清掉 `model`
  - 简化：`load()` 后统一归一化；`save()` 前置 `model = None`
- 新增 `active_model(&self) -> Option<&ModelConfig>`（第一个）

## CLI

- `config set model/base_url/api_key`：作用于 models[0]（无则创建）
- `config show`：遍历 models 各打一组；servers 不变
- `agent --model <name>`：按名查找，未命中报错列出可选；未传用 active_model

## GUI 数据层（db.rs）

- tasks 表迁移：`ALTER TABLE tasks ADD COLUMN model_name TEXT`（启动时检查列存在再执行；用 `table_info` 查询）
- DbTask 增加 model_name: Option<String>；insert_task 带上；restore 回读

## GUI 状态（app_state.rs）

- `AppTask.model_name: Option<String>`
- `send_draft` 把选中模型名传 `AgentSession::spawn(config, model_name: Option<&str>)`
- 删除旧 settings_form/settings_status/settings 相关方法与测试

## 设置窗口（settings_window.rs 新建）

- `SettingsWindowState { active_page: SettingsPage, model_edit: Option<ModelEdit>, mcp_edit: Option<McpEdit>, skills: Vec<SkillInfo> }`
- 三页共用一个窗口根组件 `SettingsWindow`；`cx.open_window` 创建；输入框复用 gpui-component InputState（每字段一个实体，随编辑态重建即可，编辑态生命周期短）
- 模型/MCP 编辑：列表上方表单区（新建或编辑时展开），保存/取消按钮
- 工具扫描：`std::fs::read_dir(~/.agent/skills)`，子目录名即技能名，读 `<dir>/SKILL.md` 首行非 `#` 行或首个 `# ` 标题做描述

## 模型选择器（main.rs）

- 输入框行容器右下角：模型名按钮 + 内联菜单（任务菜单同款 occlude 模式）
- 菜单项 = 配置中的全部模型名；选中写 `AppTask.model_name`
- `task_models` 缓存于 AppState::tasks

## 取舍

- 编辑用表单展开（用户未指定弹窗）
- 会话进行中不换模型（下次提问生效）
