# Proposal: opencopilet-browser-tools（agent 浏览器原子操作工具）

## 背景

用户在 grill-me 面试中确定了浏览器操作集成方案：给 opencopilet agent 增加浏览器原子操作工具，主 agent 直接驱动（不启用 browser-use 内部 LLM Agent），browser-use 仅提供 `BrowserSession`（元素自动编号 + 页面可读化）。

## 范围

- 新增 `harness/src/opencopilet_harness/browser_tools.py`：模块级单例 `BrowserSession` + 11 个同步 `@tool`
  - 工具：`browser_open` / `browser_navigate` / `browser_click` / `browser_type` / `browser_snapshot` / `browser_screenshot` / `browser_scroll` / `browser_select_option` / `browser_back` / `browser_extract` / `browser_close`
  - snapshot 返回带编号的可交互元素清单；click/type/select 吃编号
  - 有头模式、channel="chrome"、跨轮保持（会话挂常驻 harness 进程，GUI 退出才回收）
- `harness/pyproject.toml`：加 `browser-use`（锁定版本号）
- `harness/src/opencopilet_harness/agent_factory.py`：工具注册 + system prompt 浏览器说明（不主动登录账号）
- `gui/src/agent_session.rs`：`dangerous` 列表加 `browser_click` / `browser_type` → 走现有确认弹窗

## 验收

1. `pytest tests/` 全过（新增 browser_tools 测试：工具注册数、单例会话、参数校验）
2. `cargo test -p opencopilet-gui` 全过（dangerous 列表断言）
3. GUI 冒烟：对话让 agent 打开网页 → snapshot 返回元素编号 → 点击需确认弹窗 → 关闭浏览器

## 风险

- browser-use 迭代快：锁定版本号，按安装版本适配 API
- Chrome 大版本升级偶发协议不匹配：重装 browser-use 即可
- 填表/点击外发副作用：已进 HITL 确认机制

## 边界

- 不启用 browser-use 的内部 Agent / LLM 决策
- 无头模式、超时自动关、browser_select_option 确认——均留待后续迭代
- 不改 Rust IPC 协议（浏览器工具纯 Python 侧，走现有 tools 通道）
