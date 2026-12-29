"""browser_tools 的单测（不起真实浏览器）。

覆盖：
- BROWSER_TOOLS 注册清单（11 个、命名、绑定到模块函数）
- 快照元素解析：AX 树节点 → 编号清单与映射（含忽略项/无名项过滤、上限截断）
- 坐标换算：DOM.getBoxModel content 四点 → 中心点
- 未开浏览器时的连接错误转译为错误文本（_with_helpers 的 daemon 启动失败路径）
"""

from __future__ import annotations

import opencopilet_harness.browser_tools as bt
from opencopilet_harness.browser_tools import (
    BROWSER_TOOLS,
    _MAX_ELEMENTS,
    _element_center,
    _snapshot_elements,
)


def test_browser_tools_registry() -> None:
    names = [t.name for t in BROWSER_TOOLS]
    assert names == [
        "browser_open",
        "browser_navigate",
        "browser_snapshot",
        "browser_click",
        "browser_type",
        "browser_select_option",
        "browser_scroll",
        "browser_back",
        "browser_screenshot",
        "browser_extract",
        "browser_close",
    ]


def test_snapshot_elements_parses_ax_tree() -> None:
    nodes = [
        {"role": {"value": "RootWebArea"}, "name": {"value": "页面"}},
        {"role": {"value": "link"}, "name": {"value": "首页"}, "backendDOMNodeId": 11},
        # 无名元素：跳过
        {"role": {"value": "button"}, "name": {"value": ""}, "backendDOMNodeId": 12},
        # ignored：跳过
        {
            "role": {"value": "textbox"},
            "name": {"value": "搜索"},
            "ignored": {"value": True},
            "backendDOMNodeId": 13,
        },
        # 无 backendDOMNodeId：跳过
        {"role": {"value": "link"}, "name": {"value": "无名号"}},
        {"role": {"value": "combobox"}, "name": {"value": "排序"}, "backendDOMNodeId": 14},
    ]

    class FakeH:
        @staticmethod
        def cdp(method, **params):
            assert method == "Accessibility.getFullAXTree"
            return {"nodes": nodes}

    text, mapping = _snapshot_elements(FakeH())
    assert "[1] link: 首页" in text
    assert "[2] combobox: 排序" in text
    assert set(mapping.keys()) == {"1", "2"}
    assert mapping["1"]["backendDOMNodeId"] == 11


def test_snapshot_elements_truncates_to_limit() -> None:
    nodes = [
        {"role": {"value": "link"}, "name": {"value": f"链接{i}"}, "backendDOMNodeId": i}
        for i in range(100, 100 + _MAX_ELEMENTS + 10)
    ]

    class FakeH:
        @staticmethod
        def cdp(method, **params):
            return {"nodes": nodes}

    text, mapping = _snapshot_elements(FakeH())
    assert len(mapping) == _MAX_ELEMENTS
    assert "仅列出前" in text


def test_element_center_averages_box_content() -> None:
    # DOM.getBoxModel content 四角：(0,0) (10,0) (0,20) (10,20) → 中心 (5,10)
    node = {"backendDOMNodeId": 7}

    class FakeH:
        @staticmethod
        def cdp(method, **params):
            assert method == "DOM.getBoxModel"
            assert params == {"backendNodeId": 7}
            return {"model": {"content": [0, 0, 10, 0, 0, 20, 10, 20]}}

    assert _element_center(FakeH(), node) == (5.0, 10.0)


def test_element_center_missing_backend_node() -> None:
    class FakeH:
        @staticmethod
        def cdp(method, **params):  # pragma: no cover - 不应被调用
            raise AssertionError("cdp should not be called")

    assert _element_center(FakeH(), {}) is None


def test_daemon_failure_returns_error_text(monkeypatch) -> None:
    """daemon 起不来（如环境无浏览器）时返回错误文本而非抛异常。"""
    def boom_env():
        raise RuntimeError("daemon default didn't come up -- check ...")

    monkeypatch.setattr(bt, "_get_daemon_env", boom_env)
    result = bt.browser_navigate.invoke({"url": "https://example.com"})
    assert result.startswith("browser_navigate 失败：RuntimeError")


def test_helpers_stdout_redirected_to_stderr(monkeypatch, capsys) -> None:
    """helpers 的 print（如 new_tab 调试行）必须进 stderr，不污染事件协议通道。

    本进程 stdout 是 Rust 侧 serde_json 事件行通道：混入「new_tab: ...」这类
    普通文本会让 Rust 报 expected ident 并中断事件流（实测 bug）。
    """
    monkeypatch.setattr(bt, "_get_daemon_env", lambda: {"BU_NAME": "bu-test"})
    # FakeH 模拟 helpers 模块对象：带 print 行为的 new_tab，避免真连 daemon socket。
    # BU_FAKE 标记让 _with_helpers 跳过真实 daemon 连接属性设置。
    import types

    fake_helpers = types.SimpleNamespace(
        BU_FAKE=True,
        new_tab=lambda url: print(f"new_tab: F3DB {url}"),
        ipc=types.SimpleNamespace(),
    )
    import sys

    monkeypatch.setitem(sys.modules, "browser_harness.helpers", fake_helpers)
    bt._with_helpers(lambda h: h.new_tab("https://example.com"))
    captured = capsys.readouterr()
    assert captured.out == "", f"stdout 被污染：{captured.out!r}"
    assert "new_tab: F3DB" in captured.err
