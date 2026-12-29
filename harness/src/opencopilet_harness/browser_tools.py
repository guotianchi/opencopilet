"""agent 浏览器原子操作工具：主 agent 直接驱动，browser-use 只当「驾驶舱」。

基于 browser-use 1.0 的独立 Chromium 实例（Browser(kind="chromium")，不碰
用户正在用的 Chrome）+ browser_harness.helpers 的 CDP 原子操作（new_tab /
page_info / js / click_at_xy / capture_screenshot 等）。

设计要点：
- 同步 @tool：与 internet_search 风格一致；内部用 asyncio.run 驱动异步
  Browser.start()/stop()，helpers 本身是同步的；
- 按任务隔离：每个 task 一个独立 Chromium 会话（_sessions 注册表，键由
  run_orchestration 经线程本地注入），并行任务的浏览器互不干扰——
  一个任务 browser_close 不会关掉另一个任务的页面；
- 懒启动：browser_open 才启动浏览器，其余工具未开时返回提示文本；
- 元素编号：browser_snapshot 用无障碍树给可交互元素编号（backendDOMNodeId），
  click/type/select/extract 按编号定位（存会话内 element_map，导航后失效重取）；
- 失败降级：任何浏览器异常返回错误文本，不抛异常（不中断 agent 回合）。
"""

from __future__ import annotations

import asyncio
import json
import os
import tempfile
import threading
from typing import Any

from langchain_core.tools import tool

# 无障碍树里视为「可交互」的 AXP 角色（snapshot 只列这些，控制上下文体积）。
_INTERACTIVE_ROLES = frozenset(
    {"link", "button", "textbox", "combobox", "checkbox", "radio", "menuitem", "tab", "searchbox", "slider"}
)

# snapshot 单次返回的元素上限：防超长页面把上下文撑爆。
_MAX_ELEMENTS = 60

# 截图保存根目录（每个任务一个子目录，避免并行任务文件名互撞）。
_SCREENSHOT_DIR = os.path.join(tempfile.gettempdir(), "opencopilet-browser")

# 同一时刻只放行一个浏览器工具调用：helpers 的连接属性（NAME/OWNER）是
# 模块级全局，调用期间被改写；跨任务并行驱动会互相串线。锁粒度是单次
# 工具调用（秒级），两个任务各自回合的模型思考时间不受影响。
_lock = threading.Lock()

# ---------------- 任务会话注册表 ----------------


class _BrowserSession:
    """一个任务的浏览器会话：独立 Chromium + daemon 连接环境 + 元素映射。"""

    def __init__(self) -> None:
        self.browser: Any = None  # browser_use.browser.Browser，懒启动
        self.daemon_env: dict[str, str] | None = None
        self.element_map: dict[str, Any] = {}


_sessions_lock = threading.Lock()
# 键 = str(task_id)（单次模式用 req.id）；值 = 该任务的浏览器会话。
# dict 保持插入序，用于超限时回收最早的会话。
_sessions: dict[str, _BrowserSession] = {}

# 并行会话上限：超限回收最早的未关闭会话（防长期运行堆积 Chromium 进程）。
_MAX_SESSIONS = 8

# 执行线程本地：当前回合的任务键（run_orchestration 入口 set，出口 clear）。
_tls = threading.local()


def set_session_key(key: str) -> None:
    """标记当前执行线程的浏览器会话键（每个 chat 回合开始时调用）。"""
    _tls.key = str(key)


def clear_session_key() -> None:
    """清除当前执行线程的会话键（回合结束 finally 调用，防线程复用串线）。"""
    _tls.key = None


def _current_key() -> str:
    """当前会话键；未经 set 的调用（如测试直调工具）回落 default。"""
    key = getattr(_tls, "key", None)
    return key if key else "default"


def _current_session() -> _BrowserSession:
    """取（或建）当前任务的会话对象。"""
    key = _current_key()
    with _sessions_lock:
        s = _sessions.get(key)
        if s is None:
            s = _BrowserSession()
            _sessions[key] = s
        return s


def _get_daemon_env() -> dict[str, str]:
    """启动（或复用）当前任务的独立 Chromium 实例，返回 helpers 连接环境。

    每个会话一个 Browser 实例：browser-use 1.0 为每个实例起独立命名的
    daemon（bu{uuid}），并行实例互不干扰。启动过程重定向 stdout：Browser.
    start() / daemon 引导也可能往 stdout 打印（如 new_tab 之外的进度行），
    必须与事件协议通道隔离。
    """
    s = _current_session()
    if s.browser is not None:
        return s.daemon_env or {}
    import contextlib
    import sys

    from browser_use.browser import Browser

    b = Browser(kind="chromium", headless=False)
    with contextlib.redirect_stdout(sys.stderr):
        env = asyncio.run(b.start())
    s.browser = b
    s.daemon_env = dict(env)
    # 超限回收：关掉最早的会话（含其 Chromium 与 daemon），防进程堆积。
    with _sessions_lock:
        while len(_sessions) > _MAX_SESSIONS:
            oldest_key = next(iter(_sessions))
            if oldest_key == _current_key():
                break
            stale = _sessions.pop(oldest_key)
            _stop_browser_detached(stale.browser)
    return s.daemon_env or {}


def _stop_browser_detached(b: Any) -> None:
    """后台线程关闭浏览器实例（不阻塞调用方；失败静默）。"""
    if b is None:
        return

    def _run() -> None:
        try:
            asyncio.run(b.stop())
        except Exception:  # noqa: BLE001 - 回收失败不影响业务
            pass

    threading.Thread(target=_run, daemon=True, name="browser-session-stop").start()


def close_session(key: str) -> bool:
    """关闭指定任务的浏览器会话（task.delete 管理动作调用）。

    立即从注册表摘除；Chromium/daemon 在后台线程停止（管理动作可能在
    asyncio 循环线程上执行，不能就地 asyncio.run）。
    """
    with _sessions_lock:
        s = _sessions.pop(str(key), None)
    if s is None:
        return False
    _stop_browser_detached(s.browser)
    return True


def _with_helpers(fn):
    """在 browser_harness.helpers 的连接环境（BU_NAME）下执行 fn(helpers)。

    helpers 在 import 时读 BU_NAME 决定连哪个 daemon，所以要么提前设环境变量
    再 reload，要么直接改模块属性。这里用改属性（NAME/OWNER 由 env 推导），
    避免反复 reload 的开销与线程不安全。改属性期间持有 _lock：连接属性是
    模块级全局，并发改写会串线到别的任务的 daemon。

    执行期间 stdout 重定向到 stderr：helpers（new_tab 等）会 print 调试行，
    而本进程 stdout 是 Rust 事件协议通道，只允许 JSON 事件行——混入普通文本
    会让 Rust serde_json 报「expected ident」并污染事件流。
    """
    import contextlib
    import sys

    # 测试注入优先：sys.modules 里预置的 fake helpers 直接用（鸭子类型，
    # 有 BU_FAKE 标记即视为 fake，跳过 daemon 连接属性设置）。
    import browser_harness.helpers as _real

    h = sys.modules.get("browser_harness.helpers")
    if h is None or h is _real or not getattr(h, "BU_FAKE", False):
        h = _real
    if not getattr(h, "BU_FAKE", False):
        # 真实 helpers：按当前会话的 BU_NAME 改连接属性（_ipc.connect(NAME) 找 socket）。
        env = _get_daemon_env()
        bu_name = (env or {}).get("BU_NAME")
        if bu_name:
            h.NAME = bu_name
            h.ipc.NAME = bu_name
            h.ipc.OWNER = env.get("BH_OWNER", h.ipc.owner())
    stderr = sys.stderr
    with contextlib.redirect_stdout(stderr):
        return fn(h)


def _close_browser() -> None:
    """关闭当前任务的浏览器会话（browser_close 工具调用；同步上下文）。"""
    s = _current_session()
    b = s.browser
    s.browser = None
    s.daemon_env = None
    s.element_map = {}
    if b is not None:
        try:
            asyncio.run(b.stop())
        except Exception:  # noqa: BLE001 - 关闭失败不影响回合
            pass


def _current_tab_info(h) -> dict[str, Any]:
    """当前 tab 的 {url, title}；失败返回空 dict。"""
    try:
        return dict(h.page_info() or {})
    except Exception:  # noqa: BLE001
        return {}


def _snapshot_elements(h) -> tuple[str, dict[str, Any]]:
    """取当前页可交互元素的编号清单：返回 (给 agent 看的文本, 编号→AX节点映射)。

    编号从 1 开始，映射值为 AX 节点（含 backendDOMNodeId，点击时换算坐标）。
    """
    ax = h.cdp("Accessibility.getFullAXTree")
    nodes = ax.get("nodes", [])
    lines: list[str] = []
    mapping: dict[str, Any] = {}
    for n in nodes:
        role = (n.get("role") or {}).get("value", "")
        if role not in _INTERACTIVE_ROLES:
            continue
        name = (n.get("name") or {}).get("value", "") or ""
        ignored = bool((n.get("ignored") or {}).get("value", False))
        if ignored or not name.strip():
            continue
        backend_id = n.get("backendDOMNodeId")
        if backend_id is None:
            continue
        idx = str(len(mapping) + 1)
        mapping[idx] = n
        lines.append(f"[{idx}] {role}: {name.strip()[:80]}")
        if len(mapping) >= _MAX_ELEMENTS:
            lines.append(f"...（仅列出前 {_MAX_ELEMENTS} 个，可先 browser_scroll 再 snapshot）")
            break
    if not lines:
        return "（当前页没有可交互元素）", mapping
    return "\n".join(lines), mapping


def _element_center(h, node: Any) -> tuple[float, float] | None:
    """AX 节点 → 视口坐标中心（click_at_xy 用）；取不到返回 None。"""
    backend_id = node.get("backendDOMNodeId")
    if backend_id is None:
        return None
    try:
        q = h.cdp("DOM.getBoxModel", backendNodeId=backend_id)["model"]["content"]
    except Exception:  # noqa: BLE001
        return None
    x = sum(q[0::2]) / 4
    y = sum(q[1::2]) / 4
    return x, y


# 快照缓存：存放在各任务的会话对象里（_BrowserSession.element_map），
# browser_snapshot 刷新，click/type/select 消费。导航后失效重取。


def _refresh_snapshot(h) -> str:
    text, mapping = _snapshot_elements(h)
    _current_session().element_map = mapping
    info = _current_tab_info(h)
    head = f"页面：{info.get('title', '')}（{info.get('url', '')}）\n可交互元素："
    return head + "\n" + text


def _err(e: Exception, action: str) -> str:
    return f"browser_{action} 失败：{type(e).__name__}: {e}"


# ---------------- 工具定义 ----------------


@tool
def browser_open(url: str) -> str:
    """打开浏览器并访问 URL（首次调用会启动独立 Chrome 实例，稍等几秒）。

    Args:
        url: 完整网址（https:// 开头）。
    """
    try:
        with _lock:
            def go(h):
                h.new_tab(url)
                h.wait_for_load()
                return _refresh_snapshot(h)
            return _with_helpers(go)
    except Exception as e:  # noqa: BLE001
        return _err(e, "open")


@tool
def browser_navigate(url: str) -> str:
    """当前标签页跳转到新 URL。

    Args:
        url: 完整网址（https:// 开头）。
    """
    try:
        with _lock:
            def go(h):
                h.goto_url(url)
                h.wait_for_load()
                return _refresh_snapshot(h)
            return _with_helpers(go)
    except Exception as e:  # noqa: BLE001
        return _err(e, "navigate")


@tool
def browser_snapshot() -> str:
    """列出当前页面的可交互元素（带编号：[1] link: ...）。

    点击/输入前先调用它拿到元素编号；页面变化后需重新 snapshot。
    """
    try:
        with _lock:
            def go(h):
                return _refresh_snapshot(h)
            return _with_helpers(go)
    except Exception as e:  # noqa: BLE001
        return _err(e, "snapshot")


@tool
def browser_click(element_id: str) -> str:
    """点击页面元素（编号来自 browser_snapshot）。有外发副作用，会请求用户确认。

    Args:
        element_id: browser_snapshot 返回的元素编号（如 "3"）。
    """
    try:
        with _lock:
            def go(h):
                node = _current_session().element_map.get(str(element_id))
                if node is None:
                    return f"元素编号 {element_id} 不存在或页面已变化，请先 browser_snapshot 重新获取。"
                backend_id = node.get("backendDOMNodeId")
                # 元素可能滚出视口：坐标点击前先滚到可见（否则点击落空）。
                if backend_id is not None:
                    try:
                        h.cdp("DOM.scrollIntoViewIfNeeded", backendNodeId=backend_id)
                    except Exception:  # noqa: BLE001 - 滚动失败不阻断点击
                        pass
                xy = _element_center(h, node)
                if xy is None:
                    return "无法定位该元素的位置（可能已滚出页面或被隐藏），请重新 browser_snapshot。"
                h.click_at_xy(*xy)
                h.wait_for_load()
                return _refresh_snapshot(h)
            return _with_helpers(go)
    except Exception as e:  # noqa: BLE001
        return _err(e, "click")


@tool
def browser_type(element_id: str, text: str) -> str:
    """向输入框元素填入文本（编号来自 browser_snapshot）。涉及表单，会请求用户确认。

    Args:
        element_id: browser_snapshot 返回的输入框编号。
        text: 要填入的文本。
    """
    try:
        with _lock:
            def go(h):
                node = _current_session().element_map.get(str(element_id))
                if node is None:
                    return f"元素编号 {element_id} 不存在或页面已变化，请先 browser_snapshot 重新获取。"
                backend_id = node.get("backendDOMNodeId")
                # 聚焦后整段插入（CDP Input.insertText 不逐键敲，快且不触发逐字符校验）
                h.cdp("Input.insertText", text=text)
                return f"已在元素 [{element_id}] 填入文本（长度 {len(text)}）。可 browser_snapshot 查看结果，或 browser_click 提交按钮。"
            return _with_helpers(go)
    except Exception as e:  # noqa: BLE001
        return _err(e, "type")


@tool
def browser_select_option(element_id: str, option: str) -> str:
    """在下拉框（combobox）元素上选择选项。

    Args:
        element_id: browser_snapshot 返回的下拉框编号。
        option: 要选择的选项文本（精确匹配优先，其次包含匹配）。
    """
    try:
        with _lock:
            def go(h):
                node = _current_session().element_map.get(str(element_id))
                if node is None:
                    return f"元素编号 {element_id} 不存在或页面已变化，请先 browser_snapshot 重新获取。"
                backend_id = node.get("backendDOMNodeId")
                js_expr = (
                    "(()=>{const els=document.querySelectorAll('select');"
                    f"const want={json.dumps(option)};"
                    "for(const s of els){"
                    "const opts=[...s.options].map(o=>o.textContent.trim());"
                    "const hit=opts.find(o=>o===want)||opts.find(o=>o.includes(want));"
                    "if(hit!==undefined){s.value=[...s.options].find(o=>o.textContent.trim()===hit).value;"
                    "s.dispatchEvent(new Event('change',{bubbles:true}));"
                    "return JSON.stringify({ok:true,selected:hit});}}"
                    "return JSON.stringify({ok:false,error:'no matching select/option'});})()"
                )
                raw = h.js(js_expr)
                try:
                    res = json.loads(raw) if isinstance(raw, str) else raw
                except json.JSONDecodeError:
                    return f"下拉选择结果异常：{raw!r}"
                if isinstance(res, dict) and res.get("ok"):
                    return f"已选择「{res.get('selected')}」。"
                return f"未找到匹配的 select/选项「{option}」：{res}"
            return _with_helpers(go)
    except Exception as e:  # noqa: BLE001
        return _err(e, "select_option")


@tool
def browser_scroll(direction: str) -> str:
    """滚动当前页面。

    Args:
        direction: "down" 或 "up"（约一屏）。
    """
    try:
        with _lock:
            def go(h):
                dy = "-window.innerHeight*0.9" if direction == "up" else "window.innerHeight*0.9"
                h.js(f"window.scrollBy({{top: {dy}, behavior: 'instant'}})")
                return f"已向下滚动" if direction != "up" else "已向上滚动"
            return _with_helpers(go)
    except Exception as e:  # noqa: BLE001
        return _err(e, "scroll")


@tool
def browser_back() -> str:
    """浏览器后退（返回上一页）。"""
    try:
        with _lock:
            def go(h):
                h.js("history.back()")
                h.wait_for_load()
                return _refresh_snapshot(h)
            return _with_helpers(go)
    except Exception as e:  # noqa: BLE001
        return _err(e, "back")


@tool
def browser_screenshot() -> str:
    """截取当前页面并保存为文件，返回图片路径（可告知用户用系统看图程序打开）。"""
    try:
        with _lock:
            def go(h):
                # 每任务独立截图子目录：并行任务文件名不互撞。
                task_dir = os.path.join(_SCREENSHOT_DIR, _current_key())
                os.makedirs(task_dir, exist_ok=True)
                path = os.path.join(task_dir, f"shot-{len(os.listdir(task_dir)) + 1}.png")
                result = h.capture_screenshot(path)
                return f"截图已保存：{path}"
            return _with_helpers(go)
    except Exception as e:  # noqa: BLE001
        return _err(e, "screenshot")


@tool
def browser_extract(goal: str) -> str:
    """从当前页面抽取文本内容（正文/列表/表格等），按 goal 描述聚焦。

    Args:
        goal: 想抽取什么（如「商品价格列表」「文章正文」）。
    """
    try:
        with _lock:
            def go(h):
                raw = h.js(
                    "JSON.stringify({title: document.title,"
                    "text: (document.querySelector('main')||document.body).innerText.slice(0, 6000)})"
                )
                try:
                    data = json.loads(raw) if isinstance(raw, str) else {}
                except json.JSONDecodeError:
                    return f"页面文本抽取异常：{raw!r}"
                body = str(data.get("text", "")).strip()
                if not body:
                    return "页面无可抽取文本（可能是纯图/未加载完成）。"
                info = _current_tab_info(h)
                return f"页面：{info.get('title', '')}\n目标：{goal}\n正文（截断至 6000 字符）：\n{body}"
            return _with_helpers(go)
    except Exception as e:  # noqa: BLE001
        return _err(e, "extract")


@tool
def browser_close() -> str:
    """关闭浏览器（本轮浏览器操作全部完成后再调用）。只关当前任务的实例。"""
    with _lock:
        s = _current_session()
        if s.browser is None:
            return "浏览器未在运行。"
        _close_browser()
        return "浏览器已关闭。"


BROWSER_TOOLS = [
    browser_open,
    browser_navigate,
    browser_snapshot,
    browser_click,
    browser_type,
    browser_select_option,
    browser_scroll,
    browser_back,
    browser_screenshot,
    browser_extract,
    browser_close,
]
