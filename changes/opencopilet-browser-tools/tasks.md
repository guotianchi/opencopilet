# Tasks: opencopilet-browser-tools

## Tasks

- [x] 1 `harness/pyproject.toml` 加 `browser-use>=1.0,<2.0`；`uv pip install` 装进 venv（实际版本 1.0.12，依赖 browser-harness 0.1.16 + cdp-use）
- [x] 2 新建 `harness/src/opencopilet_harness/browser_tools.py`：模块级单例（`Browser(kind="chromium")` 独立实例、有头、跨轮保持；不碰用户 Chrome——其调试端口需手动授权，改用 fresh chromium）
- [x] 3 会话管理工具：`browser_open(url)` / `browser_navigate(url)` / `browser_back()` / `browser_close()`；全部同步 `@tool`，try/except 返回错误文本不中断回合
- [x] 4 状态读取工具：`browser_snapshot()`（无障碍树 → 编号元素清单，上限 60）/ `browser_screenshot()`（存 /tmp/opencopilet-browser/）/ `browser_extract(goal)`（正文截断 6000 字符）
- [x] 5 交互工具：`browser_click`（先 DOM.scrollIntoViewIfNeeded 再坐标点击，修复视口外元素点击落空）/ `browser_type`（聚焦 + Input.insertText）/ `browser_select_option`（JS 精确/包含匹配 + change 事件）/ `browser_scroll`
- [x] 6 `agent_factory.py` 注册 11 工具（`*BROWSER_TOOLS`）+ system prompt 浏览器段落（流程约定、不主动登录、确认弹窗提示）
- [x] 7 `gui/src/agent_session.rs` 与 `cli/src/lib.rs` 的 `dangerous` 加 `"browser_click"`、`"browser_type"`，走现有确认弹窗
- [x] 8 新增 `harness/tests/test_browser_tools.py`（6 个测试：注册清单、AX 树解析/过滤/截断、坐标换算、daemon 失败转错误文本）
- [x] 9 `pytest tests/` 22 全过；`cargo test -p opencopilet-gui` 32 全过、`-p opencopilet-cli` 2 全过；真实浏览器端到端冒烟通过（example.com 打开→snapshot→点击跳转 iana.org→截图→close）；GUI 冒烟由用户执行

## 验证命令

```
cd harness && .venv/bin/python -m pytest tests/ && cargo test -p opencopilet-gui
```
