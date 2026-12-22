# Proposal: 渐进式加载 skill 并按自然语言调用

## 范围

用户可用斜杠命令 `/skill <指令>` 在对话输入框里点名加载 `~/.agents/skills/`
中的某个 skill 并让它按自然语言指令执行。skill 目录固定为 `~/.agents/skills/`
（与 Rust 侧 `scan_skills` 同源），不支持句中混用、一次只 pin 单个 skill。

## 验收

- [x] `/skill 指令` 命中已知 skill → 把 `/skill ` 前缀剥离后作为消息正文，`pinned_skills=[skill]` 随请求下发
- [x] `/skill` 开头但未命中 → 消息流提示"未找到 skill：xxx"，不发起 agent 调用
- [x] 敲 `/` 弹出前缀匹配的 skill 候选，点击把 `/skill ` 填入输入框
- [x] Python 侧 `create_deep_agent(skills=[~/.agents/skills])` 装配 SkillsMiddleware（渐进式加载）
- [x] 检测到模型 read_file 命中某 SKILL.md → 回传 `skill_loaded` 事件，界面显示"已加载 skill：xxx"
- [x] 普通消息 `pinned_skills` 为空，模型按清单自主渐进加载

## 做法

- Rust 协议：`ChatRequest` 新增 `pinned_skills: Vec<String>`（空时省略序列化）
- GUI：`settings_window::parse_slash_command` 解析斜杠命令；`submit_agent` 在发送前解析；
  `agent_pane` 提供 `/` 触发的前缀候选补全
- GUI 会话：`ChatRequest_` 携带 `pinned_skills`，`run_turn` 透传给 `ChatRequest::chat`
- Python 协议：`ChatRequest.pinned_skills` 解析；`agent_factory._skill_dirs` 读取 skill 源目录，
  传给 `create_deep_agent(skills=...)`；`run_streaming` 检测 read_file 命中 SKILL.md → `event_skill_loaded`
- 事件：`events.py` 新增 `event_skill_loaded`，Rust `HarnessEvent` 复用已有 `name` 字段解析

## 风险

- `~/.agents/skills` 不存在 → skills 为空，功能自动关闭，不影响普通对话
- pin 失败（源目录无该 skill）→ deepagents 的 `before_model` 静默跳过，不中断会话
- GUI 冒烟需真实 HOME 与 Python 环境，沙箱无法自动化验证

## 验证

- `cargo test --workspace`（全绿，含协议/解析/装配单测）
- Python 语法检查 + 协议 decode + `_skill_dirs`/`_extract_skill_read` 逻辑验证
