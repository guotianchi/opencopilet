"""工作区写约束中间件单测：生成文件不得落到桌面/HOME 根目录。"""

from __future__ import annotations

from types import SimpleNamespace

from opencopilet_harness.agent_factory import WorkspaceWriteGuardMiddleware


def _invoke(mw: WorkspaceWriteGuardMiddleware, name: str, args: dict, called: list):
    request = SimpleNamespace(tool_call={"name": name, "args": args, "id": "tc-1"})
    return mw.wrap_tool_call(request, lambda req: called.append(req.tool_call) or "ok")


def test_allows_paths_inside_workspace(tmp_path) -> None:
    ws = tmp_path / "task-1"
    ws.mkdir()
    mw = WorkspaceWriteGuardMiddleware(str(ws))
    called: list = []

    assert _invoke(mw, "write_file", {"file_path": str(ws / "report.docx")}, called) == "ok"
    assert _invoke(mw, "write_file", {"file_path": "out/report.md"}, called) == "ok"
    assert _invoke(mw, "edit_file", {"file_path": str(ws / "gen.py")}, called) == "ok"
    assert len(called) == 3


def test_blocks_desktop_home_root_and_traversal(tmp_path, monkeypatch) -> None:
    ws = tmp_path / "task-1"
    ws.mkdir()
    desktop = tmp_path / "Desktop"
    desktop.mkdir()
    monkeypatch.setenv("HOME", str(tmp_path))
    mw = WorkspaceWriteGuardMiddleware(str(ws))
    called: list = []

    for path in (
        "~/Desktop/北京天气.docx",
        str(desktop / "report.docx"),
        "~/generate_report.py",
        "../Desktop/report.docx",
    ):
        res = _invoke(mw, "write_file", {"file_path": path}, called)
        assert res.status == "error"
        assert "禁止写到任务工作区外" in res.content
        assert str(ws) in res.content
    assert called == []


def test_does_not_touch_other_tools(tmp_path) -> None:
    mw = WorkspaceWriteGuardMiddleware(str(tmp_path))
    called: list = []
    assert _invoke(mw, "read_file", {"file_path": "~/Desktop/existing.docx"}, called) == "ok"
    assert _invoke(mw, "execute", {"command": "python3 gen.py"}, called) == "ok"
    assert len(called) == 2
