"""危险工具确认：AgentMiddleware 拦截工具调用，确认请求经 stdout 挂起、stdin 回传。

设计见 design.md §3 confirm.py：
- 名单命中（request.dangerous_tools）时发 confirm_request 事件并阻塞等 confirm_response；
- 超时（stop.timeout_sec）视为拒绝；
- 确认往返的行协议由 __main__ 的读线程解析。
"""

from __future__ import annotations

import queue
import re
import threading
import time
from typing import Any

from langchain.agents.middleware.types import AgentMiddleware

from .events import args_summary, event_confirm_request

# execute 工具里默认放行的只读命令（仅查看，不写盘、不执行代码、不联网改状态）。
# 命中首 token 即放行；列表外的命令仍走 HITL 确认。
READONLY_COMMANDS = frozenset(
    {
        # 目录/文件浏览
        "ls", "ll", "la", "l", "pwd", "tree", "find", "stat", "file",
        "du", "df", "wc",
        # 内容查看
        "cat", "head", "tail", "less", "more", "nl", "bat", "jq", "sed",
        "grep", "rg", "egrep", "fgrep",
        # 只读文本过滤/管道下游
        "sort", "uniq", "cut", "tr", "column", "tac", "rev", "comm",
        "join", "paste", "fold", "expand", "base64", "shasum", "md5", "md5sum",
        "sha256sum", "basename", "dirname", "realpath", "readlink",
        # 搜索/比对
        "which", "where", "whereis", "locate", "mdfind", "diff", "cmp",
        # 系统/环境信息
        "whoami", "id", "uname", "date", "uptime", "env", "hostname",
        "printenv", "echo", "ps", "top", "lsof", "sw_vers", "system_profiler",
        # 版本与清单查询（子命令另行限定）
        "git", "pip", "pip3", "npm", "cargo", "mvn",
    }
)

# 查询类工具命令在白名单内，但这些参数会写盘/改状态，命中即拦截。
# 以元组给出前缀：token 以其开头即视为命中（-exec 覆盖 -execdir 等）。
_FORBIDDEN_FLAGS: dict[str, tuple[str, ...]] = {
    "find": ("-delete", "-exec", "-ok", "-fprint", "-fls"),
    "sed": ("-i", "--in-place"),  # 就地改写文件
    "yq": ("-i", "--in-place"),
    "date": ("-s", "--set"),  # 设置系统时间
}

# 仅"命令本身 + KEY=VALUE 赋值/无参数"才只读；带任意实参即执行/设置。
_NO_ARG_COMMANDS = frozenset({"env", "hostname"})

# 有子命令的工具只放行查询类子命令；`git config --get/--list` 只读，
# 其余 config（写配置）仍拦截。
_READONLY_SUBCOMMANDS: dict[str, frozenset[str]] = {
    "git": frozenset({"status", "log", "diff", "show", "branch", "remote", "ls-files", "rev-parse", "describe"}),
    "pip": frozenset({"list", "show", "freeze", "check"}),
    "pip3": frozenset({"list", "show", "freeze", "check"}),
    "npm": frozenset({"list", "ls", "view", "outdated", "search"}),
    "cargo": frozenset({"metadata", "tree", "search"}),
    "mvn": frozenset({"help:effective-pom", "dependency:tree"}),
}


# 不写文件的重定向（丢弃 stderr/stdout 到 /dev/null、合并 stderr 到 stdout），
# 只读命令常用 2>/dev/null；先剥离再检查剩余重定向。
_HARMLESS_REDIR = re.compile(r"(?:[12]?>+\s*/dev/null|2>&1|&>\s*/dev/null)", re.IGNORECASE)
# 命令分隔符：逐段判定，任一段非只读即整体拦截。
_SEGMENT_SPLIT = re.compile(r";|&&|\|\||\|")


def _is_readonly_segment(seg: str) -> bool:
    """判定单条命令（无分隔符）是否为只读。"""
    cmd = _HARMLESS_REDIR.sub(" ", seg.strip())
    if not cmd:
        return True  # 如尾随的 `;` 产生的空段
    # 剩余写重定向、后台、命令替换、反引号、进程替换均视为不安全
    if any(marker in cmd for marker in (">", "<", "|", "&", "`", "$(", "\n")):
        return False
    tokens = cmd.split()
    # 跳过 sudo 与 KEY=VALUE 环境变量赋值，取真正的命令头
    while tokens and (tokens[0] == "sudo" or "=" in tokens[0]):
        tokens = tokens[1:]
    if not tokens:
        return False
    head = tokens[0].rsplit("/", 1)[-1]  # 去掉 /usr/bin/ 等路径前缀
    rest = tokens[1:]
    if head not in READONLY_COMMANDS:
        return False
    if head == "env":
        # env 无参打印环境；env KEY=V CMD 会执行 CMD
        return not rest or all("=" in t for t in rest)
    if head == "hostname":
        # hostname 无参打印主机名；带参为设置主机名
        return not rest
    for flag, prefixes in _FORBIDDEN_FLAGS.items():
        if head == flag and any(t.startswith(p) for t in rest for p in prefixes):
            return False
    if head in _READONLY_SUBCOMMANDS:
        if not rest or rest[0] not in _READONLY_SUBCOMMANDS[head]:
            # git config 只有 --get / --list 形态只读
            if not (head == "git" and rest and rest[0] == "config"
                    and ("--get" in rest or "--list" in rest)):
                return False
    return True


def _is_readonly_execute(args: dict[str, Any]) -> bool:
    """execute(command=...) 是否为默认放行的只读命令。

    按 `;` / `&&` / `||` / `|` 分段，每段都只读才放行：
    - `du -sh ~/.cache/uv 2>/dev/null`、`du -sh * | sort -hr | head` 均放行；
    - `du ...; rm -rf ...` 中 rm 段非只读，整体仍需 HITL 确认；
    - 命令替换 `$( )` / 反引号 / 多行脚本不走放行。
    """
    command = args.get("command")
    if not isinstance(command, str):
        return False
    cmd = command.strip()
    if not cmd:
        return False
    # 命令替换、反引号、多行、进程替换可能藏任意写操作，直接不放行
    if any(marker in cmd for marker in ("`", "\n", "$(", "<(", ">(")):
        return False
    segments = _SEGMENT_SPLIT.split(cmd)
    return bool(segments) and all(_is_readonly_segment(seg) for seg in segments)


class ConfirmBridge:
    """confirm_request / confirm_response 的跨线程桥。

    __main__ 的 stdin 读线程把响应放入 `responses`；执行线程在 `ask`
    里发事件后阻塞等待。confirm_id 单调递增。
    """

    def __init__(self, req_id: str) -> None:
        self.req_id = req_id
        self._counter = 0
        self._lock = threading.Lock()
        self.responses: "queue.Queue[tuple[str, bool]]" = queue.Queue()

    def push_response(self, confirm_id: str, allow: bool) -> None:
        self.responses.put((confirm_id, allow))

    def next_response(self, timeout: float) -> tuple[str, bool] | None:
        try:
            return self.responses.get(timeout=timeout)
        except queue.Empty:
            return None


class DangerousToolConfirmMiddleware(AgentMiddleware):
    """`name in dangerous_tools` 的工具调用先确认再执行；拒绝返回错误 ToolMessage。"""

    @property
    def name(self) -> str:
        return "dangerous_tool_confirm"

    def __init__(self, bridge: ConfirmBridge, dangerous: frozenset[str], timeout_sec: float) -> None:
        self._bridge = bridge
        self._dangerous = dangerous
        self._timeout = timeout_sec

    def _ask(self, name: str, args: dict[str, Any]) -> bool:
        with self._bridge._lock:
            self._bridge._counter += 1
            confirm_id = f"c{self._bridge._counter}"
        event_confirm_request(self._bridge.req_id, confirm_id, f"{name}: {args_summary(args)}")
        got = self._bridge.next_response(timeout=self._timeout)
        if got is None:
            return False  # 超时视为拒绝
        _cid, allow = got
        return allow

    def _rejection(self, name: str, tool_call_id: str) -> Any:
        from langchain_core.messages import ToolMessage

        return ToolMessage(
            content=f"用户拒绝执行危险工具 {name}。",
            tool_call_id=tool_call_id or "",
            name=name,
            status="error",
        )

    def wrap_tool_call(self, request: Any, handler: Any) -> Any:
        name = request.tool_call["name"]
        if name not in self._dangerous:
            return handler(request)
        args = request.tool_call.get("args") or {}
        # 只读命令默认放行：ls/du/cat 等纯查看操作不打扰用户确认。
        if name == "execute" and _is_readonly_execute(args):
            return handler(request)
        if not self._ask(name, args):
            return self._rejection(name, request.tool_call["id"] or "")
        return handler(request)

    async def awrap_tool_call(self, request: Any, handler: Any) -> Any:
        # 协议层是同步 stdin 读线程；异步路径复用同步桥（阻塞点在执行线程）。
        return self.wrap_tool_call(request, handler)
