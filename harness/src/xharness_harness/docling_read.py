"""docling 文档转换：read_file 对文档类型返回 Markdown 而非乱码/base64。

按扩展名分派（docx/xlsx/pptx/html/pdf 等）→ DocumentConverter 转出
Markdown；纯文本与其余类型返回 None（走原读取逻辑）。

设计要点：
- 全局单例 DocumentConverter：版面/表格模型只加载一次（torch 慢）；
- 懒加载：未遇到文档类型不 import docling（torch 加载 1-2 s）；
- 失败降级：加密/损坏文档转换抛错时返回 None（调用方走原逻辑），
  不中断 agent 回合；
- 截断保护：Markdown 超过 MAX_MARKDOWN_BYTES 截断并加提示行，
  防止大表格撑爆模型上下文。
"""

from __future__ import annotations

import logging
import os
import threading

logger = logging.getLogger(__name__)

# docling 可转换的扩展名（小写，含点）。
DOCLING_EXTENSIONS: frozenset[str] = frozenset(
    {".docx", ".xlsx", ".pptx", ".html", ".htm", ".pdf"}
)

# 转换结果上限：超过则截断（read_file 工具层还有自己的 token 限额，
# 这里先行截断避免超大 xlsx 表格把字符串在内存里翻几倍）。
MAX_MARKDOWN_BYTES = 50_000

_TRUNCATION_NOTE = "\n\n[文档内容过长，已截断；完整文件在磁盘上，可用 execute + python 分段读取]"

_converter = None
_converter_lock = threading.Lock()


def is_docling_supported(path: str) -> bool:
    """扩展名是否属于 docling 可转换类型（大小写不敏感）。"""
    return os.path.splitext(path)[1].lower() in DOCLING_EXTENSIONS


def _get_converter():
    """全局单例 DocumentConverter（懒加载，线程安全）。"""
    global _converter
    if _converter is None:
        with _converter_lock:
            if _converter is None:
                from docling.document_converter import DocumentConverter

                _converter = DocumentConverter()
    return _converter


def convert_document(path: str) -> str | None:
    """把文档转成 Markdown；不支持/失败返回 None（调用方降级）。

    首次调用会加载模型（秒级）；首次转换 PDF 还会从 HuggingFace 下载
    ~0.5 GB 模型（失败时 logger.warning 并返回 None）。
    """
    if not os.path.isfile(path):
        return None
    try:
        converter = _get_converter()
        result = converter.convert(path)
        markdown = result.document.export_to_markdown()
    except Exception as e:  # noqa: BLE001 - 任何转换失败都降级，不中断回合
        logger.warning("docling 转换失败 %s：%s", path, e)
        return None
    if not markdown or not markdown.strip():
        return None
    data = markdown.encode("utf-8")
    if len(data) > MAX_MARKDOWN_BYTES:
        cut = data[:MAX_MARKDOWN_BYTES].decode("utf-8", errors="ignore")
        return cut + _TRUNCATION_NOTE
    return markdown


def convert_document_or_error(path: str) -> tuple[str | None, str | None]:
    """转换文档；返回 (markdown, error)。

    与 convert_document 的区别：转换抛错时返回 error 描述（而不是 None），
    让调用方能向模型解释「文档存在但读不了」，模型可改走 execute。
    不支持的类型返回 (None, None)。
    """
    if not is_docling_supported(path) or not os.path.isfile(path):
        return None, None
    try:
        converter = _get_converter()
        result = converter.convert(path)
        markdown = result.document.export_to_markdown()
    except Exception as e:  # noqa: BLE001
        logger.warning("docling 转换失败 %s：%s", path, e)
        return None, f"文档解析失败（docling）：{e}"
    if not markdown or not markdown.strip():
        return None, "文档解析结果为空（可能是扫描件且 OCR 未启用，或空文档）"
    data = markdown.encode("utf-8")
    if len(data) > MAX_MARKDOWN_BYTES:
        cut = data[:MAX_MARKDOWN_BYTES].decode("utf-8", errors="ignore")
        return cut + _TRUNCATION_NOTE, None
    return markdown, None
