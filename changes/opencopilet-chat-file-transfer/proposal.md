# Proposal: 对话文件操作（粘贴文件输入 + 生成文件展示）

## 范围

双向文件通道，全部围绕每任务工作区（`~/OpenCopilet/workspace/task-<id>`）：

1. **输入**：对话输入框直接 ⌘V 粘贴文件（Finder 复制的文件/图片）→
   复制进工作区 → 用户消息附「附件」标记 → agent 按文字说明用既有
   文件系统工具读取操作
2. **输出**：agent 在工作区生成文件后，对话窗口展示文件卡片
   （图标按扩展名匹配、点击用系统默认程序打开）

## 关键技术点（已核实）

- gpui-component `Textarea` 自带 `on_paste(handler)` 拦截器：粘贴文件时
  剪贴板是 `ClipboardEntry::ExternalPaths`（含真实文件路径），返回
  `true` 吞掉默认文本插入，把路径交给应用层处理
- gpui `cx.open_with_system(path)` 可用系统默认程序打开文件
- agent 写文件经 `write_file`/`execute`（已在 dangerous_tools 确认清单），
  产物天然落在工作区目录

## 设计

### 输入侧（粘贴文件）

- `AppTask` 新增 `attachments: Vec<Attachment>`（`{source_path, name,
  size}`）；输入框 `on_paste` 拦截 `ExternalPaths`：校验存在→复制到
  工作区 `inbox/` 子目录（重名加序号）→ 附件条显示在输入框上方
  （文件名+大小+×移除），粘贴图片文件同样按路径处理
- 发送时：`ChatMessage::User` 正文前自动加一行附件说明
  （「[附件] inbox/<name>（<size>），文件在工作区，请先读取再按以下要求处理…」），
  agent 用现有 `read_file`/`execute` 读工作区文件，无需改 Python 协议
- 输入框上方附件条（每条：图标+文件名+×）；随消息发送后清空

### 输出侧（生成文件卡片）

- 事件通道复用既有 `tool_result`：Rust `agent_session.rs` 在事件循环里
  对 `write_file`/`edit_file` 的成功 `tool_result` 提取目标路径，同时
  在 done 事件后扫描一次工作区新增文件兜底
- `ChatMessage` 新增 `FileCard { name, path, kind }` 变体：assistant
  消息后追加文件卡片；图标按扩展名映射（pdf/doc/xls/md/code/图片/
  压缩包/默认），点击卡片调 `cx.open_with_system(path)`
- 去重：同一任务内已展示过的路径不再重复推卡片

### 消息持久化

- 附件说明行随消息正文进 checkpointer，历史回放自然带出
- FileCard 不持久化（`from_task_message` 返回 None 同 Info）；
  历史任务的产物文件在需要时可经工作区目录重扫恢复展示（非本期目标）

## 非目标

- 不做文件夹粘贴/拖拽（仅 Finder 复制的单/多文件）
- 不做图片内容多模态识别（粘贴的 .png 等图片文件作为文件交给 agent，
  不进视觉通道）
- 不解析 checkpoint 历史里的文件卡片（历史回放无卡片）

## 验收

- [ ] Finder 复制文件 → 输入框 ⌘V → 输入框上方出现附件条，文件被复制
      进 `workspace/task-<id>/inbox/`
- [ ] 附件与文字一起发送：用户消息带附件说明行，agent 能读到内容并按
      文字要求处理（冒烟：粘贴 txt 说明"总结这个文件"→ agent 正确总结）
- [ ] × 可移除未发送的附件；重名文件自动加序号不覆盖
- [ ] agent 生成文件（如"生成一个 CSV"）→ 对话窗出现文件卡片，图标与
      扩展名匹配，点击用系统默认程序打开
- [ ] 多文件一次粘贴全部入列；非文件粘贴（普通文本）行为不变

## 风险

- `ExternalPaths` 在 macOS 是拷贝语义路径，粘贴后源文件可能被移动 →
  粘贴时立即复制进工作区，不依赖源路径长期存在
- done 后工作区扫描兜底可能把中间产物也标成卡片 → 仅扫描本轮新增文件
  且过滤常见中间目录（`__pycache__` 等）；主通道仍是 write_file/edit_file
- 打开文件依赖系统默认程序关联（无关联时静默失败）→ 失败时入 Info 提示

## 验证

- `cargo test --workspace`：附件说明组装、inbox 重名策略、扩展名图标
  映射、tool_result 路径提取、去重逻辑单测
- Python 无改动（协议不变，无需 Python 测试）
- GUI 手工冒烟：粘贴文件发送 → agent 读取处理；生成文件 → 卡片展示
  → 点击打开
