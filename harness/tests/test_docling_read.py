"""docling_read 与 DoclingShellBackend 的单测。

真造小文件（python-docx/openpyxl 都在 docling 依赖里），覆盖：
- 扩展名分派（支持/不支持/大小写）
- docx → Markdown（标题与表格）
- xlsx → Markdown 表格
- 纯文本走原逻辑逐字节一致（不经 docling）
- 失败降级（损坏文档返回错误/None，不抛异常）
- 截断保护
"""

from __future__ import annotations

import os
import tempfile

import pytest

from opencopilet_harness.agent_factory import DoclingShellBackend
from opencopilet_harness.docling_read import (
    MAX_MARKDOWN_BYTES,
    convert_document_or_error,
    is_docling_supported,
)


def _make_docx(path: str) -> None:
    from docx import Document

    doc = Document()
    doc.add_heading("季度报告", level=1)
    doc.add_paragraph("这是测试段落内容。")
    table = doc.add_table(rows=2, cols=2)
    table.cell(0, 0).text = "项目"
    table.cell(0, 1).text = "数值"
    table.cell(1, 0).text = "销售额"
    table.cell(1, 1).text = "100万"
    doc.save(path)


def _make_xlsx(path: str) -> None:
    from openpyxl import Workbook

    wb = Workbook()
    ws = wb.active
    ws.title = "数据"
    ws.append(["城市", "人口"])
    ws.append(["上海", "2487万"])
    ws.append(["北京", "2189万"])
    wb.save(path)


def _make_corrupt_docx(path: str) -> None:
    # docx 本质是 zip：写入非法字节让它解析失败。
    with open(path, "wb") as f:
        f.write(b"this is not a zip archive")


@pytest.mark.filterwarnings("ignore::DeprecationWarning")
class TestExtensionDispatch:
    def test_supported_extensions(self):
        for ext in (".docx", ".xlsx", ".pptx", ".pdf", ".html", ".htm"):
            assert is_docling_supported(f"a{ext}") is True
        assert is_docling_supported("B.PDF") is True  # 大小写不敏感

    def test_unsupported_extensions(self):
        for name in ("a.txt", "a.py", "a.png", "noext", "a.docx.bak"):
            assert is_docling_supported(name) is False

    def test_unsupported_type_returns_none_none(self):
        assert convert_document_or_error("whatever.txt") == (None, None)


@pytest.mark.filterwarnings("ignore::DeprecationWarning")
class TestConversion:
    def test_docx_to_markdown(self, tmp_path):
        path = str(tmp_path / "test.docx")
        _make_docx(path)
        markdown, error = convert_document_or_error(path)
        assert error is None
        assert markdown is not None
        assert "季度报告" in markdown
        assert "销售额" in markdown
        assert "|" in markdown  # 表格转成了 Markdown 表

    def test_xlsx_to_markdown(self, tmp_path):
        path = str(tmp_path / "test.xlsx")
        _make_xlsx(path)
        markdown, error = convert_document_or_error(path)
        assert error is None
        assert markdown is not None
        assert "上海" in markdown
        assert "2487万" in markdown

    def test_corrupt_docx_degrades_with_error(self, tmp_path):
        path = str(tmp_path / "broken.docx")
        _make_corrupt_docx(path)
        markdown, error = convert_document_or_error(path)
        assert markdown is None
        assert error is not None
        assert "docling" in error

    def test_missing_file_returns_none(self, tmp_path):
        assert convert_document_or_error(str(tmp_path / "ghost.docx")) == (None, None)


@pytest.mark.filterwarnings("ignore::DeprecationWarning")
class TestTruncation:
    def test_oversized_markdown_truncated(self, tmp_path, monkeypatch):
        import opencopilet_harness.docling_read as dr

        path = str(tmp_path / "big.docx")
        _make_docx(path)
        # monkeypatch 截断阈值到 10 字节强制走截断分支
        monkeypatch.setattr(dr, "MAX_MARKDOWN_BYTES", 10)
        markdown, error = dr.convert_document_or_error(path)
        assert error is None
        assert markdown is not None
        assert len(markdown.encode("utf-8")) <= 10 + len(dr._TRUNCATION_NOTE.encode("utf-8"))
        assert "已截断" in markdown


@pytest.mark.filterwarnings("ignore::DeprecationWarning")
class TestDoclingShellBackend:
    def _backend(self, root: str) -> DoclingShellBackend:
        return DoclingShellBackend(
            root_dir=root, virtual_mode=False, inherit_env=True, timeout=120
        )

    def test_docx_read_returns_markdown(self, tmp_path):
        path = str(tmp_path / "t.docx")
        _make_docx(path)
        result = self._backend(str(tmp_path)).read(path)
        assert result.error is None
        assert result.file_data is not None
        assert "季度报告" in result.file_data["content"]
        assert result.file_data["encoding"] == "utf-8"
        assert result.total_lines == len(result.file_data["content"].splitlines())

    def test_corrupt_docx_read_returns_error_result(self, tmp_path):
        path = str(tmp_path / "b.docx")
        _make_corrupt_docx(path)
        result = self._backend(str(tmp_path)).read(path)
        assert result.error is not None
        assert result.file_data is None

    def test_text_file_bytes_identical_to_parent(self, tmp_path):
        raw = "print('你好 世界')\n".encode("utf-8")
        path = str(tmp_path / "t.py")
        with open(path, "wb") as f:
            f.write(raw)
        backend = self._backend(str(tmp_path))
        result = backend.read(path)
        assert result.error is None
        # 纯文本走父类：内容去掉行号格式化后与原字节一致（父类 read 返回
        # 带行号的展示文本？不对——FilesystemBackend.read 返回原始未格式
        # 化内容，行号由 middleware 层加）。
        assert raw.decode("utf-8") in result.file_data["content"]

    def test_missing_file_error_passthrough(self, tmp_path):
        result = self._backend(str(tmp_path)).read(str(tmp_path / "ghost.txt"))
        assert result.error is not None
