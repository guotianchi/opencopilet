"""LangSmith 追踪配置注入：读 config.toml 的 [langsmith] 段，写进程环境变量。

LangChain/LangGraph 内建 auto-tracing：进程环境存在 LANGSMITH_TRACING=true +
LANGSMITH_API_KEY 时自动上报（langsmith 是 langchain-core 传递依赖，零业务代码）。
GUI 设置窗口写盘后，serve 模式在每次收到 chat 请求前重新读盘注入——配置热生效。

并发注意：apply_from_config 可能被多个并行 chat 请求的执行线程同时调用。
os.environ 写入虽线程安全，但「先清后设」的序列交错会让另一线程短暂看到
未启用的中间态。因此按「配置指纹变化才写」节流：指纹未变直接跳过，
绝大多数请求（用户没改配置）零 environ 写入。
"""

from __future__ import annotations

import os
import sys
import threading
import tomllib
from pathlib import Path

# LANGSMITH_PROJECT 固定值：所有 trace 聚在该 project 下，不做进 GUI 配置。
PROJECT_NAME = "opencopilet"

# 上次应用的配置指纹（None = 尚未应用过）+ 写锁：并行线程只有指纹变化
# 的那个真正改 environ，其余直接跳过。
_applied_fingerprint: str | None = None
_fingerprint_lock = threading.Lock()


def _config_path() -> Path:
    home = os.environ.get("HOME", str(Path.home()))
    return Path(home) / ".config" / "opencopilet" / "config.toml"


def _read_config(path: Path) -> tuple[bool, str]:
    """读配置，返回 (enabled, api_key)；缺失/损坏按未启用。"""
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
    return enabled, api_key


def apply_from_config() -> bool:
    """按 config.toml 注入/清除 LangSmith 环境变量。返回是否已启用追踪。

    失败行为：配置缺失/损坏按未启用处理；开关开但 key 为空视为未启用
    （仅 stderr 一行警告，不打断 agent 执行）。

    节流：配置指纹（enabled|api_key）与上次相同时不重复写 environ——
    并行 chat 请求同时到达时只有第一个真正改环境，其余零开销跳过。
    """
    enabled, api_key = _read_config(_config_path())
    if enabled and not api_key:
        print("[langsmith] 已启用但 API key 为空，追踪保持关闭", file=sys.stderr)  # noqa: T201
        enabled = False

    fingerprint = f"{enabled}|{api_key if enabled else ''}"
    global _applied_fingerprint
    with _fingerprint_lock:
        if fingerprint == _applied_fingerprint:
            return enabled
        if enabled:
            os.environ["LANGSMITH_TRACING"] = "true"
            os.environ["LANGSMITH_API_KEY"] = api_key
            os.environ.setdefault("LANGSMITH_PROJECT", PROJECT_NAME)
        else:
            _unset()
        _applied_fingerprint = fingerprint
    return enabled


def reset_applied_fingerprint() -> None:
    """测试辅助：忘记上次指纹，下次 apply_from_config 强制重写 environ。"""
    global _applied_fingerprint
    with _fingerprint_lock:
        _applied_fingerprint = None


def _unset() -> None:
    """关闭时移除环境变量（同一进程里「开了又关」也能立即生效）。"""
    for var in ("LANGSMITH_TRACING", "LANGSMITH_API_KEY", "LANGSMITH_PROJECT"):
        os.environ.pop(var, None)
