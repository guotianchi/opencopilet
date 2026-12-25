"""LangSmith 追踪配置注入：读 config.toml 的 [langsmith] 段，写进程环境变量。

LangChain/LangGraph 内建 auto-tracing：进程环境存在 LANGSMITH_TRACING=true +
LANGSMITH_API_KEY 时自动上报（langsmith 是 langchain-core 传递依赖，零业务代码）。
GUI 设置窗口写盘后，serve 模式在每次收到 chat 请求前重新读盘注入——配置热生效。
"""

from __future__ import annotations

import os
import sys
import tomllib
from pathlib import Path

# LANGSMITH_PROJECT 固定值：所有 trace 聚在该 project 下，不做进 GUI 配置。
PROJECT_NAME = "opencopilet"


def _config_path() -> Path:
    home = os.environ.get("HOME", str(Path.home()))
    return Path(home) / ".config" / "opencopilet" / "config.toml"


def apply_from_config() -> bool:
    """按 config.toml 注入/清除 LangSmith 环境变量。返回是否已启用追踪。

    失败行为：配置缺失/损坏按未启用处理；开关开但 key 为空视为未启用
    （仅 stderr 一行警告，不打断 agent 执行）。
    """
    path = _config_path()
    enabled = False
    api_key = ""
    try:
        with open(path, "rb") as f:
            data = tomllib.load(f)
        ls = data.get("langsmith") or {}
        enabled = bool(ls.get("enabled", False))
        api_key = str(ls.get("api_key", "") or "").strip()
    except FileNotFoundError:
        pass
    except Exception as e:  # noqa: BLE001 - 配置损坏降级为不追踪
        print(f"[langsmith] 读取配置失败，追踪保持关闭：{e}", file=sys.stderr)  # noqa: T201

    if not enabled:
        _unset()
        return False
    if not api_key:
        print("[langsmith] 已启用但 API key 为空，追踪保持关闭", file=sys.stderr)  # noqa: T201
        _unset()
        return False

    os.environ["LANGSMITH_TRACING"] = "true"
    os.environ["LANGSMITH_API_KEY"] = api_key
    os.environ.setdefault("LANGSMITH_PROJECT", PROJECT_NAME)
    return True


def _unset() -> None:
    """关闭时移除环境变量（同一进程里「开了又关」也能立即生效）。"""
    for var in ("LANGSMITH_TRACING", "LANGSMITH_API_KEY", "LANGSMITH_PROJECT"):
        os.environ.pop(var, None)
