# Tasks: opencopilet-settings-window

## Tasks

- [x] 1 `common/src/config.rs`：models 列表化 + 旧 model 字段兼容迁移 + CLI config set/show 与 agent --model 适配 + 测试
- [x] 2 `gui/src/db.rs`：tasks 表加 model_name 列（迁移）+ 恢复回读 + 测试
- [x] 3 `gui/src/app_state.rs`：AppTask.model_name、send_draft 按名传模型、agent_session.spawn 接受模型名 + 测试
- [x] 4 `gui/src/settings_window.rs`：设置窗口（左栏三页签 + 模型/MCP 表单展开编辑 + 工具扫描）+ 测试
- [x] 5 `gui/src/main.rs`：设置按钮开新窗口；移除旧内嵌设置页；Agent 输入框右下角模型选择菜单
- [ ] 6 全量构建 + cargo test --workspace + 手动验证清单 + workflow complete
