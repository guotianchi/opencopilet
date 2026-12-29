"""截断工具调用检测：模型输出额度中途截断的回答要给出可见提示。"""

from __future__ import annotations

import base64

from opencopilet_harness.agent_factory import (
    _sanitize_final_answer,
    looks_like_truncated_tool_call,
)

# 与 agent_factory 相同的调用标记（base64 规避显示层吞字符）
MARKER = base64.b64decode("PHRvb2xfY2FsbD4=").decode()


def test_detects_truncated_tool_call_in_answer() -> None:
    text = "现在编写脚本。" + MARKER + "write_file<param_key>file_path"
    assert looks_like_truncated_tool_call(text) is True
    sanitized = _sanitize_final_answer(text)
    assert sanitized.startswith("[提示]")
    assert "被截断" in sanitized
    # 原文保留，便于用户/模型看上下文
    assert MARKER in sanitized


def test_normal_answer_untouched() -> None:
    text = "已完成。Word 文档已生成：/ws/report.docx\n\n[文件: /ws/report.docx]"
    assert looks_like_truncated_tool_call(text) is False
    assert _sanitize_final_answer(text) == text


def test_empty_answer_untouched() -> None:
    assert _sanitize_final_answer("") == ""
