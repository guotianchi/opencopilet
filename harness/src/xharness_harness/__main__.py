"""入口：无参 = 单次模式；--serve = 常驻模式（GUI 用）。

单次：stdin 一行请求 → stdout 事件流 → 退出。
常驻：asyncio 读循环持续收请求（chat / ping / task.* 管理动作）。
stdin 是唯一输入源：请求行与 confirm_response 都从同一个读循环分派，
避免两个读者抢数据。确认挂起期间 ping 仍会响应（chat 在执行线程）。
"""

from __future__ import annotations

import asyncio
import json
import sys
import threading

from .cancellation import TurnCancelled, check_cancelled, clear, event_for, request_cancel
from .events import emit_line
from .confirm import ConfirmBridge
from .langsmith_config import apply_from_config
from . import skills as skill_market
from .orchestrator import run_orchestration
from .protocol import decode_line, event_error, result_err, result_ok


def _handle_manage(req, storage) -> str:
    """task.create / task.list / task.delete / task.set_model / task.messages / ping。"""
    payload = req.payload if isinstance(req.payload, dict) else {}
    if req.action == "ping":
        return result_ok(req.id, {"ok": True})
    if req.action == "task.create":
        task = storage.create_task(
            str(payload.get("title", "新任务")),
            payload.get("model_name"),
            str(payload.get("execution_mode", "auto")),
        )
        return result_ok(req.id, task)
    if req.action == "task.list":
        return result_ok(req.id, storage.list_tasks())
    if req.action == "task.delete":
        ok = storage.delete_task(int(payload.get("id", 0)))
        # 并行改造：任务删除时同步回收其浏览器会话（独立 Chromium 实例），
        # 防止被删任务的浏览器进程残留（后台线程停止，不阻塞管理动作）。
        try:
            from . import browser_tools

            browser_tools.close_session(str(payload.get("id", 0)))
        except Exception:  # noqa: BLE001 - 回收失败不影响任务删除
            pass
        return result_ok(req.id, {"deleted": ok})
    if req.action == "task.set_model":
        ok = storage.set_model(int(payload.get("id", 0)), payload.get("model_name"))
        return result_ok(req.id, {"updated": ok})
    if req.action == "task.set_mode":
        ok = storage.set_mode(int(payload.get("id", 0)), str(payload.get("execution_mode", "auto")))
        return result_ok(req.id, {"updated": ok})
    if req.action == "task.rename":
        ok = storage.rename(int(payload.get("id", 0)), str(payload.get("title", "")))
        return result_ok(req.id, {"updated": ok})
    if req.action == "task.messages":
        return result_ok(req.id, storage.load_messages(int(payload.get("id", 0))))
    if req.action == "task.update_answer":
        ok = storage.update_last_answer(
            int(payload.get("id", 0)), str(payload.get("answer", ""))
        )
        return result_ok(req.id, {"updated": ok})
    if req.action == "usage.stats":
        # 参数：start_ms / end_ms（epoch 毫秒，含端），granularity = hour | day。
        stats = storage.usage_stats(
            int(payload.get("start_ms", 0)),
            int(payload.get("end_ms", 0)),
            str(payload.get("granularity", "day")),
        )
        return result_ok(req.id, stats)
    if req.action == "skill.list":
        return result_ok(req.id, skill_market.list_installed())
    if req.action == "skill.search":
        try:
            return result_ok(req.id, skill_market.search(str(payload.get("query", ""))))
        except Exception as e:  # noqa: BLE001
            return result_err(req.id, str(e))
    if req.action == "skill.install":
        try:
            res = skill_market.install(
                str(payload.get("repo", "")), str(payload.get("skill", ""))
            )
        except Exception as e:  # noqa: BLE001
            res = {"ok": False, "error": str(e)}
        if res.get("ok"):
            return result_ok(req.id, res)
        return result_err(req.id, str(res.get("error", "安装失败")))
    if req.action == "skill.uninstall":
        res = skill_market.uninstall(str(payload.get("name", "")))
        if res.get("ok"):
            return result_ok(req.id, res)
        return result_err(req.id, str(res.get("error", "卸载失败")))
    return result_err(req.id, f"未知管理动作：{req.action}")


def _spawn_confirm_reader(bridge: ConfirmBridge) -> None:
    """单次模式的 confirm_response 后台读者（独占 stdin 到请求结束）。"""

    def reader() -> None:
        for line in sys.stdin:
            line = line.strip()
            if not line:
                continue
            try:
                obj = json.loads(line)
            except json.JSONDecodeError:
                continue
            if obj.get("type") == "confirm_response":
                bridge.push_response(str(obj.get("confirm_id", "")), bool(obj.get("allow")))

    threading.Thread(target=reader, daemon=True).start()


def run_once_stdio() -> int:
    line = sys.stdin.readline()
    if not line.strip():
        print(event_error("req-0", "空的请求输入"), flush=True)
        return 1
    try:
        req = decode_line(line)
    except Exception as e:  # noqa: BLE001 - 协议错误要回传给 Rust 侧
        print(event_error("req-0", f"请求解析失败：{e}"), flush=True)
        return 1

    bridge = ConfirmBridge(req.id)
    if req.dangerous_tools:
        _spawn_confirm_reader(bridge)

    # 单次模式入口：按 config.toml 注入 LangSmith 追踪环境变量。
    apply_from_config()

    try:
        # 双模式编排：router 判定 plan/react；plan 走拆解-执行-验收-重规划循环。
        # 子任务与 react 直连均复用 build_agent+run_streaming。
        answer = run_orchestration(req, bridge, checkpointer=None)
    except Exception as e:  # noqa: BLE001
        print(event_error(req.id, f"执行失败：{e}"), flush=True)
        return 1

    from .protocol import event_done

    print(event_done(req.id, str(answer)), flush=True)
    return 0


async def _serve_asyncio() -> int:
    """常驻模式：单读循环分派请求与确认回传；chat 在执行线程跑。"""
    from .storage import Storage

    storage = Storage()
    loop = asyncio.get_running_loop()
    reader = asyncio.StreamReader()
    protocol = asyncio.StreamReaderProtocol(reader)
    await loop.connect_read_pipe(lambda: protocol, sys.stdin)

    # 当前 chat 的确认桥；confirm_response 行投给它（无 chat 时忽略）
    active_bridges: dict[str, ConfirmBridge] = {}

    async def run_chat(req) -> None:
        bridge = ConfirmBridge(req.id)
        active_bridges[req.id] = bridge

        def _next_response(timeout: float):
            import queue as _q

            try:
                return bridge.responses.get(timeout=timeout)
            except _q.Empty:
                return None

        bridge.next_response = _next_response  # type: ignore[method-assign]

        try:
            # 双模式编排：router 判定 plan/react，plan 走拆解-执行-验收循环。
            # 内层子任务复用 build_agent+run_streaming；主图状态落 checkpointer。
            answer = await loop.run_in_executor(
                None, run_orchestration, req, bridge, storage.checkpointer
            )
            from .protocol import event_done

            emit_line(event_done(req.id, str(answer)))
        except TurnCancelled:
            # 用户主动停止：静默退出（GUI 已发「已停止」终态消息并恢复按钮）。
            pass
        except Exception as e:  # noqa: BLE001
            emit_line(event_error(req.id, f"执行失败：{e}"))
        finally:
            active_bridges.pop(req.id, None)
            clear(req.id)

    while True:
        line = await reader.readline()
        if not line:
            break
        try:
            obj = json.loads(line.decode("utf-8"))
        except (json.JSONDecodeError, UnicodeDecodeError) as e:
            emit_line(event_error("req-0", f"请求解析失败：{e}"))
            continue

        # 确认回传：投给对应请求的桥
        if obj.get("type") == "confirm_response":
            bridge = active_bridges.get(str(obj.get("id", "")))
            if bridge is not None:
                bridge.push_response(str(obj.get("confirm_id", "")), bool(obj.get("allow")))
            continue

        # 取消指令：置位取消标志；执行线程在下一个事件边界抛 TurnCancelled
        # 静默中止（不发 done/error，GUI 已自行发过「已停止」终态消息）。
        # 请求未在执行时标志不存在，过期取消被忽略。
        if obj.get("type") == "cancel":
            request_cancel(str(obj.get("id", "")))
            continue

        try:
            req = decode_line(line.decode("utf-8"))
        except Exception as e:  # noqa: BLE001
            emit_line(event_error("req-0", f"请求解析失败：{e}"))
            continue

        if req.action != "chat":
            # 关键：管理动作异常（如外部清空/损坏 sessions.db 导致的 sqlite3
            # 错误）必须就地回 error 事件，绝不能让未捕获异常穿透 asyncio
            # 循环打死常驻服务——否则一次坏请求就导致整个 GUI 永久失联。
            try:
                if req.action.startswith("skill."):
                    raw = await loop.run_in_executor(None, _handle_manage, req, storage)
                else:
                    raw = _handle_manage(req, storage)
            except Exception as e:  # noqa: BLE001
                raw = event_error(req.id, f"管理动作 {req.action} 失败：{e}")
            emit_line(raw)
            continue
        event_for(req.id)  # 预建取消标志：cancel 先于/并发于执行开始也生效
        # 每次收 chat 请求前重新读盘注入：GUI 改配置后下一次请求即生效（热生效）。
        apply_from_config()
        asyncio.create_task(run_chat(req))

    storage.close()
    return 0


def run_serve() -> int:
    try:
        return asyncio.run(_serve_asyncio())
    except KeyboardInterrupt:
        return 0


def main() -> int:
    if "--serve" in sys.argv[1:]:
        return run_serve()
    return run_once_stdio()


if __name__ == "__main__":
    sys.exit(main())
