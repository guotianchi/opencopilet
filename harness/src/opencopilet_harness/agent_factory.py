"""agent_factory：把请求装配成 Deep Agents 可执行体与流式运行器。

期 2：模型 + 内置工具 + 本地文件系统 + MCP 直连 + 危险工具确认。
事件发射见 events.py；确认桥见 confirm.py。
"""

from __future__ import annotations

import asyncio
import base64
import os
from typing import Any

# LocalShellBackend 在模块级导入（docling 后端的类定义需要它作基类）。
# deepagents 依赖在 harness venv 中必装，此处导入成本可控。
from deepagents.backends.local_shell import LocalShellBackend
from langchain.agents.middleware.types import AgentMiddleware

from .confirm import ConfirmBridge, DangerousToolConfirmMiddleware
from .cancellation import check_cancelled
from .docling_read import convert_document_or_error, is_docling_supported
from .browser_tools import BROWSER_TOOLS
from .events import (
    args_summary,
    event_info,
    event_skill_loaded,
    event_subagent_done,
    event_subagent_start,
    event_tool_result,
    event_todos_update,
    event_token,
    status_of,
    summarize_content,
)
from .protocol import ChatRequest, McpServerSpec
from .usage_recorder import UsageRecorder
from .web_search import internet_search


def _build_mcp_tools(servers: list[McpServerSpec]) -> tuple[list[Any], list[str]]:
    """经 langchain-mcp-adapters 直连 streamable-http 服务；失败的服务降级为提示。

    返回 (tools, warnings)；get_tools 是 async，用 asyncio.run 驱动。
    """
    tools: list[Any] = []
    if not servers:
        return tools, []
    try:
        from langchain_mcp_adapters.client import MultiServerMCPClient
    except ImportError as e:
        return [], [f"langchain-mcp-adapters 未安装：{e}"]

    connections: dict[str, Any] = {
        s.name: {"url": s.url, "transport": "streamable_http", "headers": s.headers}
        for s in servers
    }
    try:
        client = MultiServerMCPClient(connections)

        async def _collect():
            return await client.get_tools()

        tools = asyncio.run(_collect())
    except Exception as e:  # noqa: BLE001 - 连接失败降级，不中断请求
        return [], [f"连接 MCP 服务失败：{e}"]
    return tools, []


def _usage_callbacks(req: ChatRequest) -> list[Any]:
    """用量采集回调（每次 LLM 调用结束写 usage_log）；采集失败不影响执行。

    sessions.db 路径与 Storage 同源（HOME 优先，测试隔离生效）。
    """
    try:
        from .storage import default_db_path

        return [
            UsageRecorder(
                default_db_path(),
                req.model.name,
                req.task_id,
            )
        ]
    except Exception:  # noqa: BLE001 - 统计挂不上就放弃，不挡对话
        return []


def build_agent(req: ChatRequest, bridge: ConfirmBridge | None = None,
                checkpointer: Any = None):
    """按请求装配 Deep Agent。返回 (agent, warnings)。

    bridge 非空且请求带 dangerous_tools 时挂确认中间件；
    checkpointer 非空时挂 LangGraph SqliteSaver（thread_id=task_id）。
    """
    from langchain_openai import ChatOpenAI
    from langchain.agents.middleware import TodoListMiddleware
    from deepagents import create_deep_agent
    from deepagents.backends.local_shell import LocalShellBackend
    from pydantic import SecretStr

    warnings: list[str] = []
    os.makedirs(req.workspace_root, exist_ok=True)
    # 不再 os.chdir：进程 cwd 是全局状态，多任务并行时会互相踩。
    # deepagents 后端（FilesystemBackend/LocalShellBackend）按 root_dir
    # 自解析文件路径与 shell 工作目录（cwd=str(self.cwd)），不依赖进程 cwd。

    llm = ChatOpenAI(
        model=req.model.name,
        base_url=req.model.base_url,
        api_key=SecretStr(req.model.api_key),
        streaming=True,
        # 流式响应也下发 usage（OpenAI 系 stream_options.include_usage）；
        # 实测三个配置端点均支持且在末帧返回 usage。
        stream_usage=True,
        callbacks=_usage_callbacks(req),
        # 子任务要产出完整清单/长文档；不设上限时兼容端点的默认输出额度
        # 会在中途切断（表现为"仅包含 1 个景点/1 项美食"式截断）。
        # 16384：生成 PPT/长文档的脚本（如 pptxgenjs 生成脚本）单次可达
        # 17K+ 字符，8192 会在 write_file 参数中途截断——流被切断后不完整
        # 的 tool_call 无法解析，端点把它降级成纯文本 content，图把这截
        # 残文当最终回答直接结束（表现为"任务结束但没生成文件"）。
        max_tokens=16384,
        # 单次 LLM 请求超时：防慢端点/挂死的请求阻塞整轮（取消检查只在
        # 事件边界生效，请求必须自己能超时返回）。
        timeout=max(30, int(req.stop.timeout_sec)),
    )

    mcp_tools, mcp_warnings = _build_mcp_tools(req.mcp_servers)
    warnings.extend(mcp_warnings)

    # 外网搜索：Tavily。强度档位由 GUI 写入 config.toml，工具每次调用自行读盘，
    # 因此这里无需把档位随请求传入（见 web_search._read_level）。
    tools = [internet_search, *mcp_tools, *BROWSER_TOOLS]

    # skill 目录（固定 ~/.agents/skills/，与 Rust 侧 scan_skills 同源）。
    # 存在才传给 create_deep_agent（挂 SkillsMiddleware，渐进式按需加载）。
    skill_dirs = _skill_dirs(req.workspace_root)

    middleware: list[Any] = [
        # todos 规划：deepagents 0.7 默认栈不含 write_todos，显式挂载
        TodoListMiddleware(),
        # 写入位置硬约束：先于 HITL 确认拦截工作区外写文件，避免弹窗后又落盘到桌面
        WorkspaceWriteGuardMiddleware(req.workspace_root),
    ]
    if bridge is not None and req.dangerous_tools:
        middleware.append(
            DangerousToolConfirmMiddleware(
                bridge, frozenset(req.dangerous_tools), float(req.stop.timeout_sec)
            )
        )

    # 执行后端：DoclingShellBackend（LocalShellBackend + docling 文档转
    # Markdown）。read_file 对 docx/xlsx/pptx/html/pdf 返回可读文本，
    # 其余类型与 execute/写文件行为与 LocalShellBackend 一致。
    # 注：这是无沙箱的本地 shell + 文件系统访问，仅适用于可信开发环境。
    backend = DoclingShellBackend(
        root_dir=req.workspace_root,
        virtual_mode=False,
        inherit_env=True,
        timeout=max(30, int(req.stop.timeout_sec)),
    )

    agent = create_deep_agent(
        model=llm,
        tools=tools,
        system_prompt=(
            "你是 OpenCopilet 助手，可以调用 MCP 工具、文件系统工具、浏览器工具与外网搜索完成任务。"
            "需要时效性或外部事实时调用 internet_search（可传 time_range 限定 day/week/"
            "month/year 缩小时间范围），并用它给出的 URL 作为信息来源。"
            "接到复杂任务先用 write_todos 拆解清单，逐项推进并保持清单更新。"
            "读取 docx/xlsx/pptx/html/pdf 等文档时直接 read_file，返回的是转换后的"
            " Markdown（含标题与表格结构），无需额外解析脚本。"
            "运行 skill 中的脚本时：脚本位于该 skill 的 scripts/ 子目录，用 SKILL.md "
            "path 字段指向的绝对路径拼出绝对脚本路径再 execute，不要用相对路径"
            "（当前工作目录是任务工作区，不含 skill 脚本）。"
            "浏览器操作：需要真实网页交互（点击/填表/登录态页面）时用 browser_* 工具。"
            "流程固定为 browser_open(url) → browser_snapshot() 拿元素编号 → 按"
            "编号 browser_click / browser_type → browser_extract 抽取内容 → 结束后 "
            "browser_close。页面变化（点击跳转/提交）后必须重新 snapshot 再操作。"
            "纯静态公开信息优先 internet_search 或 read_file，不要开浏览器。"
            "不要主动登录用户账号或提交含个人信息的表单——这些操作会触发用户确认弹窗，"
            "等待用户允许后再继续。"
            f"【文件输出硬性约束】当前任务工作区是 {req.workspace_root}。"
            "本轮生成的一切文件——最终交付物（docx/pptx/xlsx/pdf/图片/报告等）、"
            "生成脚本、中间数据、临时文件——都必须写入该工作区内部，"
            "严禁写到桌面（Desktop）、下载目录（Downloads）、用户主目录根目录或项目源码目录；"
            "即使 skill 或历史记忆提到桌面/其它目录，也一律以本工作区为准。"
            "用 execute 运行脚本或重定向输出时，输出路径同样必须拼到该工作区内，"
            "不要使用 ~/Desktop、~/Downloads 或裸文件名写到当前目录之外。"
            "最终回答必须给出交付文件在工作区内的绝对路径（不要只写文件名），"
            "确保界面文件卡片能指向真实生成的产物。"
        ),
        middleware=middleware,
        checkpointer=checkpointer,
        skills=skill_dirs,
        memory=[_ensure_memory_file()],
        backend=backend,
    )
    return agent, warnings


class DoclingShellBackend(LocalShellBackend):
    """LocalShellBackend + docling：read_file 对文档类型返回 Markdown。

    docx/xlsx/pptx/html/pdf 经 docling 转 Markdown（模型可读的标题/表格
    结构）；其余类型（纯文本、图片 base64、音视频）走父类原逻辑。
    转换失败返回错误 ReadResult（模型可改走 execute），不抛异常。
    """

    def read(self, file_path: str, offset: int = 0, limit: int = 2000):
        if is_docling_supported(file_path):
            from deepagents.backends.protocol import FileData, ReadResult

            markdown, error = convert_document_or_error(file_path)
            if error is not None:
                return ReadResult(error=error)
            if markdown is not None:
                lines = markdown.splitlines()
                return ReadResult(
                    file_data=FileData(content=markdown, encoding="utf-8"),
                    total_lines=len(lines),
                    start_line=1,
                    end_line=len(lines),
                    next_offset=len(lines),
                )
        return super().read(file_path, offset=offset, limit=limit)


class WorkspaceWriteGuardMiddleware(AgentMiddleware):
    """禁止 write_file / edit_file 写到任务工作区外。

    模型即使忽略 system prompt（或被 skill/长期记忆误导写到桌面），
    这里也会拦截并回一条可自纠的 ToolMessage，避免污染用户目录、
    同时保证文件卡片能指向工作区内的真实产物。
    """

    WRITE_TOOLS = frozenset({"write_file", "edit_file"})

    @property
    def name(self) -> str:
        return "workspace_write_guard"

    def __init__(self, workspace_root: str) -> None:
        self._root = os.path.realpath(workspace_root)

    def _violation(self, args: dict[str, Any]) -> str | None:
        path = args.get("file_path") or args.get("path")
        if not isinstance(path, str) or not path.strip():
            return None
        expanded = os.path.expanduser(path.strip())
        candidate = (
            expanded
            if os.path.isabs(expanded)
            else os.path.join(self._root, expanded)
        )
        real = os.path.realpath(candidate)
        try:
            inside = os.path.commonpath([self._root, real]) == self._root
        except ValueError:  # 不同盘符等
            inside = False
        if inside:
            return None
        return f"禁止写到任务工作区外：{path}。请写入 {self._root} 内的路径。"

    def wrap_tool_call(self, request: Any, handler: Any) -> Any:
        call = request.tool_call
        name = call.get("name") or ""
        if name not in self.WRITE_TOOLS:
            return handler(request)
        violation = self._violation(call.get("args") or {})
        if violation is None:
            return handler(request)
        from langchain_core.messages import ToolMessage

        return ToolMessage(
            content=violation,
            tool_call_id=call.get("id") or "",
            name=name,
            status="error",
        )

    async def awrap_tool_call(self, request: Any, handler: Any) -> Any:
        return self.wrap_tool_call(request, handler)


def _skill_dirs(workspace_root: str) -> list[str]:
    """渐进式加载的 skill 源目录：固定 ~/.agents/skills/（与 Rust scan_skills 同源）。

    create_deep_agent 的 skills 参数接受目录路径列表，SkillsMiddleware 扫描其
    子目录中的 SKILL.md 并渐进式披露（先列清单、按需 read_file 加载）。
    测试注入：workspace 下若存在 .agents/skills 则优先（避免污染真实 HOME）。
    """
    ws_candidate = os.path.join(workspace_root, ".agents", "skills")
    if os.path.isdir(ws_candidate):
        return [ws_candidate]
    home = os.path.expanduser("~")
    home_candidate = os.path.join(home, ".agents", "skills")
    if os.path.isdir(home_candidate):
        return [home_candidate]
    return []


# 长期记忆：跨任务全局共享的 AGENTS.md（用户偏好 / 环境约定 / 长期事实）
_MEMORY_TEMPLATE = "# 用户偏好\n\n# 环境与约定\n\n# 长期事实\n"


def _memory_path() -> str:
    """长期记忆文件绝对路径（~/.config/opencopilet/memory/AGENTS.md）。

    LocalShellBackend 不展开 `~`，必须在此 expanduser 成绝对路径。
    """
    return os.path.expanduser("~/.config/opencopilet/memory/AGENTS.md")


def _ensure_memory_file() -> str:
    """确保记忆文件存在（首次写入模板，已存在不覆盖），返回绝对路径。

    MemoryMiddleware 要求文件已存在（edit_file 不会新建文件）。
    """
    path = _memory_path()
    if not os.path.exists(path):
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as f:
            f.write(_MEMORY_TEMPLATE)
    return path


def run_streaming(
    agent: Any, req: ChatRequest, warnings: list[str], token_channel: str = "stream"
) -> str:
    """流式执行：messages + updates 双模式派生协议事件，返回最终回答。

    token_channel：token 事件回传给 GUI 的 role。主任务直答用 "stream"
    （进聊天区流式渲染）；plan 模式的子任务用 "info"（进活动日志滚动，
    中间结果不在聊天区展示）。
    """
    messages = [{"role": m.role, "content": m.content} for m in req.messages]
    # 对齐 deepagents 编译图时绑定的 recursion_limit=9999：
    # 之前按 max_rounds*2（默认 100）会在复杂任务的长工具循环里触发
    # GraphRecursionError，且显式 config 会覆盖 deepagents 的 9999。
    # 停止条件仍由用户「停止」按钮与 LLM 自然收敛控制。
    config: dict[str, Any] = {"recursion_limit": 9999}
    if req.task_id is not None:
        # 持久会话：线程 = task_id，checkpointer 保存完整状态供 task.messages 回放
        config["configurable"] = {"thread_id": str(req.task_id)}

    final_answer = ""
    subagent_seen = False

    # 初始输入可携带 state 字段：pinned_skills 供 SkillsMiddleware 点名挂载。
    # skill 清单本身由 LocalShellBackend 从真实磁盘直接扫描（见 build_agent），
    # 无需再预填虚拟 files channel。
    initial: dict[str, Any] = {"messages": messages}
    if req.pinned_skills:
        initial["pinned_skills"] = req.pinned_skills
    # 强制重扫 skill：checkpointer 会把上一轮的 skills_metadata 存进 checkpoint，
    # 若残留旧代码时代写入的空清单（[]），SkillsMiddleware 会视为「已加载」而跳过，
    # 模型就永远看不到任何 skill。每轮置回 None 触发 before_agent 重新扫描磁盘。
    if req.task_id is not None:
        initial["skills_metadata"] = None

    # 挂 checkpointer 后历史消息会跨轮累积，节点更新里的 messages 也含历史条目。
    # 记录本轮开始前的消息数，只把新增条目当作本轮事件，避免历史被重复派发
    # （表现为界面同一条回答出现两次）。
    seen_message_ids: set[str] = set()

    def _is_new(msg: Any) -> bool:
        mid = getattr(msg, "id", None)
        if mid is not None and mid in seen_message_ids:
            return False
        if mid is not None:
            seen_message_ids.add(str(mid))
        return True

    # 流启动前先查一次：取消先于执行到达时不发 LLM 请求（白跑一次调用）。
    check_cancelled(req.id)
    for mode, chunk in agent.stream(
        initial,
        config=config,
        stream_mode=["messages", "updates"],
    ):
        # 用户停止：在流 chunk 边界协作式中止（TurnCancelled 静默上抛）。
        check_cancelled(req.id)
        if mode == "messages":
            msg, _meta = chunk
            cls = type(msg).__name__
            # AIMessageChunk：增量文本
            if cls == "AIMessageChunk" or cls.endswith("AIMessageChunk"):
                text = getattr(msg, "content", None)
                if isinstance(text, str) and text:
                    if token_channel == "info":
                        # 子任务中间输出：走活动日志滚动，不进聊天区。
                        event_info(req.id, text)
                    else:
                        event_token(req.id, text)
                continue
            # ToolMessage：工具结果（经 messages 流拿到最终状态）
            if cls == "ToolMessage":
                if not _is_new(msg):
                    continue
                name = getattr(msg, "name", "") or ""
                event_tool_result(
                    req.id, name, status_of(msg), summarize_content(getattr(msg, "content", ""))
                )
                continue
            # 完整 AIMessage（无流式分块的模型）：避免与 token 重复，仅记录
            continue

        # mode == "updates"：节点更新，用于 todos / 子 agent / 最终回答
        if not isinstance(chunk, dict):
            continue
        for _node_name, update in chunk.items():
            if not isinstance(update, dict):
                continue
            # write_todos 调用 → todos_update
            todos = _extract_todos(update)
            if todos is not None:
                event_todos_update(req.id, todos)
            # task 工具（子 agent）开始/结束
            saw_task = _extract_subagent(update)
            if saw_task is not None:
                if not subagent_seen:
                    event_subagent_start(req.id, saw_task)
                    subagent_seen = True
                else:
                    event_subagent_done(req.id, saw_task)
            # read_file 命中 SKILL.md → skill_loaded（渐进式加载的可见提示）
            skill_read = _extract_skill_read(update)
            if skill_read is not None:
                event_skill_loaded(req.id, skill_read)
            # 最终回答：最后一个 AI 消息（仅本轮新增，历史条目已被 _is_new 记过）
            answer = _extract_final_answer(update, _is_new)
            if answer:
                final_answer = answer

    for warning in warnings:
        # MCP 等装配警告：无 token 流阶段可挂时，作为独立 token 前缀输出由 Rust 打过程行
        event_token(req.id, f"[提示] {warning}\n")
    return _sanitize_final_answer(final_answer)


def _extract_todos(update: dict[str, Any]) -> list[dict[str, str]] | None:
    """从节点更新里找 write_todos 的入参清单。"""
    msgs = update.get("messages")
    if not isinstance(msgs, list):
        return None
    for m in msgs:
        if type(m).__name__ not in ("AIMessage", "AIMessageChunk"):
            continue
        for tc in getattr(m, "tool_calls", None) or []:
            if tc.get("name") == "write_todos":
                args = tc.get("args") or {}
                todos = args.get("todos")
                if isinstance(todos, list):
                    return todos
    return None


def _extract_subagent(update: dict[str, Any]) -> str | None:
    """从节点更新里找 task 工具调用描述（子 agent 委派）。"""
    msgs = update.get("messages")
    if not isinstance(msgs, list):
        return None
    for m in msgs:
        for tc in getattr(m, "tool_calls", None) or []:
            if tc.get("name") == "task":
                desc = (tc.get("args") or {}).get("description") or ""
                return str(desc) or args_summary(tc.get("args") or {})
    return None


def _extract_skill_read(update: dict[str, Any]) -> str | None:
    """从节点更新里找 read_file 命中 SKILL.md 的调用（渐进式加载提示）。

    返回 skill 名（父目录名）；未命中返回 None。
    """
    msgs = update.get("messages")
    if not isinstance(msgs, list):
        return None
    for m in msgs:
        for tc in getattr(m, "tool_calls", None) or []:
            if tc.get("name") not in ("read_file", "read"):
                continue
            args = tc.get("args") or {}
            path = str(args.get("path") or args.get("file_path") or "")
            # 末段父目录 + 文件名 SKILL.md → 父目录名即 skill 名
            parent = os.path.basename(os.path.dirname(path))
            if os.path.basename(path).upper() == "SKILL.MD" and parent:
                return parent
    return None


def _extract_final_answer(update: dict[str, Any], is_new: Any = None) -> str:
    """节点更新里最后一条 AI 消息的文本（无工具调用时视为回答）。

    挂 checkpointer 后 update 会带历史消息；给定时用 is_new 过滤，
    只认本轮新增的回答，避免历史回答被再次派发导致界面重复。
    """
    msgs = update.get("messages")
    if not isinstance(msgs, list):
        return ""
    answer = ""
    for m in msgs:
        cls = type(m).__name__
        if cls not in ("AIMessage", "AIMessageChunk"):
            continue
        if getattr(m, "tool_calls", None):
            continue
        if is_new is not None and not is_new(m):
            continue
        content = getattr(m, "content", None)
        if isinstance(content, str) and content.strip():
            answer = content
    return answer


# 截断的 tool_call 降级成纯文本时残片里的调用标记（"<tool_call"+">"）。
# 正常完成的回答不会带它——真实工具调用走 tool_calls 字段，不进 content。
_TOOL_CALL_MARKER = base64.b64decode("PHRvb2xfY2FsbD4=").decode()

def looks_like_truncated_tool_call(answer: str) -> bool:
    """回答是否疑似「输出额度中断的工具调用」残文。

    模型在 write_file 等长参数中途被端点按 max_tokens 截断时，不完整的
    tool_call 无法解析，残文以纯文本 content 落地并可能被当成最终回答。
    特征：正文里出现调用标记 <tool_call...>（正常回答与真实工具调用都
    不会把它写进 content，误报可忽略）。
    """
    return _TOOL_CALL_MARKER in answer


def _sanitize_final_answer(answer: str) -> str:
    """把截断的工具调用残文转成对用户可见的说明，避免假装任务完成。"""
    if answer and looks_like_truncated_tool_call(answer):
        return (
            "[提示] 本次输出在工具调用中途被截断（输出长度达到模型上限），"
            "该步骤没有执行成功。请发送「继续」重试；若反复出现，可把任务"
            "拆成多步（例如先生成脚本，再运行脚本）。\n\n" + answer
        )
    return answer
