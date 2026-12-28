# Tasks: opencopilet-chat-file-transfer

## Tasks

- [x] 1 附件模型与粘贴：`app_state.rs` 增 `Attachment` 与
      `AppTask.attachments`；`main.rs` 输入框 `on_paste` 拦截
      `ExternalPaths` → 复制进 `inbox/`（重名加序号）→ 附件条渲染与
      × 移除；单测（重名策略、附件说明组装）
- [x] 2 发送链路：`send_draft`/`agent_session::ask` 带附件 → 用户消息
      注入附件说明行（工作区相对路径+大小+处理指引）；发送后清空附件
- [x] 3 生成文件卡片：`agent_session.rs` 提取 `write_file`/`edit_file`
      成功结果的落盘路径 + done 后工作区新增文件兜底扫描；`ChatMessage::FileCard`
      变体；去重；图标按扩展名映射
- [x] 4 卡片渲染与打开：消息气泡渲染文件卡片（图标+文件名），点击
      `cx.open_with_system`，失败入 Info；单测（路径提取、去重、图标映射）
- [x] 5 全量 `cargo test --workspace`（53 全绿）+ workflow complete
      （GUI 手工冒烟留待用户验证：粘贴→处理；生成→卡片→打开）
