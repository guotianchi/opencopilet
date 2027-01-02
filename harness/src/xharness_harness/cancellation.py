"""协作式取消：用户点停止后按请求 id 置位，执行流在事件边界检查并中止。

GUI（Rust）发 cancel 行 → serve 读循环置位 → 执行线程在 stream chunk
边界抛 TurnCancelled 静默退出（不发 done/error，不落库）。
TurnCancelled 继承 BaseException：编排层有大量 `except Exception` 兜底
（如 executor 单子任务失败不拖垮整体），普通 Exception 会被吞掉导致
取消后继续跑完剩余子任务。
"""

from __future__ import annotations

import threading

_flags: dict[str, threading.Event] = {}
_lock = threading.Lock()


class TurnCancelled(BaseException):
    """本轮对话被用户主动停止（协作式取消；静默退出，不落库不回传）。"""


def event_for(req_id: str) -> threading.Event:
    """取（或建）请求的取消标志。serve 读循环与执行线程共用。"""
    with _lock:
        ev = _flags.get(req_id)
        if ev is None:
            ev = threading.Event()
            _flags[req_id] = ev
        return ev


def request_cancel(req_id: str) -> bool:
    """置位取消标志；请求不在执行中时返回 False（忽略过期取消）。"""
    with _lock:
        ev = _flags.get(req_id)
    if ev is None:
        return False
    ev.set()
    return True


def is_cancelled(req_id: str) -> bool:
    with _lock:
        ev = _flags.get(req_id)
    return ev is not None and ev.is_set()


def check_cancelled(req_id: str) -> None:
    """事件边界调用：取消标志置位时抛 TurnCancelled 中止执行流。"""
    if is_cancelled(req_id):
        raise TurnCancelled(req_id)


def clear(req_id: str) -> None:
    """请求结束后的清理（run_chat finally）。"""
    with _lock:
        _flags.pop(req_id, None)
