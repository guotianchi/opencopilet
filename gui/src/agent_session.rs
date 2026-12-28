//! Agent 会话后台线程：经 Harness 常驻服务（Python Deep Agents）问答。
//!
//! 每个 GUI 任务一个会话句柄。线程启动常驻服务（首个会话创建，后续复用），
//! 界面经 channel 提问；token 追加「正在生成的 assistant 消息」，过程事件
//! 转 Info 行，confirm_request 转界面确认条（现有 ConfirmRequest UI），
//! done 固化回答。历史回放由 Python 侧 checkpointer 承载（thread_id=task_id）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc::Sender};

use anyhow::Context;
use opencopilet_agent::harness::{
    ChatMessage, ChatRequest, EventPoll, HarnessService, ModelSpec, StopConditions,
};
use opencopilet_common::config;

use crate::app_state::{ConfirmReply, ConfirmRequest};

/// 发往界面的回传：(task_id, role, text)。
///
/// 带 task_id 让 UI 按「消息属于哪个任务」路由，而不是错误地挂到当前选中任务。
/// role 为 "file" 时 text = 工作区内文件路径，UI 转 ChatMessage::FileCard。
pub type AnswerEvent = (u64, String, String);

/// 发往界面的提问请求（从 UI 线程）。
pub struct ChatRequest_ {
    pub text: String,
    /// 用户点名挂载的 skill（斜杠命令解析；空=模型自主渐进加载）。
    pub pinned_skills: Vec<String>,
    /// 执行模式（fast | auto | extreme）；每轮随消息透传，不重建会话。
    pub execution_mode: String,
    /// 本轮取消标志：停止按钮置 true 后，事件循环在下一个事件边界中断本轮。
    pub cancel: Arc<AtomicBool>,
}

/// 全局共享常驻服务：首个 Agent 会话启动，进程退出随 Drop 清理。
type SharedService = std::sync::Arc<std::sync::Mutex<Option<HarnessService>>>;

static SERVICE: std::sync::OnceLock<SharedService> = std::sync::OnceLock::new();

fn shared_service() -> &'static SharedService {
    SERVICE.get_or_init(|| std::sync::Arc::new(std::sync::Mutex::new(None)))
}

/// 取或启动常驻服务；失败返回错误文本（GUI 降级横幅）。
fn ensure_service() -> Result<(), String> {
    // 测试模式：不起真实 Python 服务（OPENCOPILET_NO_HARNESS=1）。
    // 必须先于 ping 复用检查：静态里可能有前序遗留的活服务，不能绕过本开关。
    if std::env::var("OPENCOPILET_NO_HARNESS").as_deref() == Ok("1") {
        return Err("测试模式：Harness 服务已禁用".into());
    }
    let mut guard = shared_service().lock().unwrap_or_else(|e| e.into_inner());
    // 已有连接先 ping；ping 失败丢掉重建（崩溃恢复）。
    if let Some(svc) = guard.as_mut() {
        if svc.ping() {
            return Ok(());
        }
        *guard = None;
    }
    let mut svc = HarnessService::start().map_err(|e| format!("{e:#}"))?;
    // serve 启动含 langchain import（约 2s）；ping 宽限 60s。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        if svc.ping() {
            break;
        }
        if std::time::Instant::now() > deadline {
            return Err("Harness 服务启动超时（60s 无 ping 响应）".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    *guard = Some(svc);
    Ok(())
}

/// 借出共享服务执行一个管理动作（task.* 等）。
///
/// 服务未运行时先启动（含 60s ping 宽限）；失败透传错误给调用方降级。
pub fn with_service<T>(f: impl FnOnce(&mut HarnessService) -> anyhow::Result<T>) -> anyhow::Result<T> {
    ensure_service().map_err(anyhow::Error::msg)?;
    let mut guard = shared_service().lock().unwrap_or_else(|e| e.into_inner());
    let svc = guard
        .as_mut()
        .ok_or_else(|| anyhow::anyhow!("Harness 服务不可用"))?;
    f(svc)
}

/// 按模型名取三件套（model_name=None 时用配置第一个）。
fn resolve_model(model_name: Option<&str>) -> Result<ModelSpec, String> {
    let cfg = config::load().map_err(|e| format!("加载配置失败：{e:#}"))?;
    let model = match model_name.and_then(|name| cfg.model_by_name(name)) {
        Some(m) => m.clone(),
        None => cfg
            .active_model()
            .cloned()
            .ok_or("尚未配置大模型，请先在设置窗口添加模型")?,
    };
    Ok(ModelSpec {
        name: model.name,
        base_url: model.base_url,
        api_key: model.api_key,
    })
}

/// Agent 会话句柄：UI 侧持有，向后台线程发消息。
pub struct AgentSession {
    pub chat_tx: Sender<ChatRequest_>,
    /// spawn 时捕获的模型名快照（供模型切换比对）。
    model_name: Option<String>,
    /// Drop 时 detach（channel 关闭自然结束线程）。
    _handle: std::thread::JoinHandle<()>,
}

impl std::fmt::Debug for AgentSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentSession").finish_non_exhaustive()
    }
}

/// 后台会话线程的模型快照：会话线程捕获 spawn 时的模型名，
/// 任务切换模型后需比对并重建会话（rebuild 语义由 AppState 侧实现）。
impl AgentSession {
    /// 会话线程绑定的模型名快照（供模型切换比对）。
    pub fn model_name(&self) -> Option<&str> {
        self.model_name.as_deref()
    }

    /// 启动后台会话线程。
    ///
    /// * `answers`：回答回传通道（UI 每帧轮询）；role: "assistant" | "error" | "info"
    /// * `confirms`：确认请求通道（UI 每帧轮询并渲染按钮）。
    /// * `model_name`：任务选择的模型名；None 或未命中时用配置第一个模型。
    /// * `task_id`：任务 id（= Python 侧 thread_id，对话历史存 checkpointer）。
    pub fn spawn(
        answers: Sender<AnswerEvent>,
        confirms: Sender<ConfirmRequest>,
        model_name: Option<&str>,
        task_id: u64,
    ) -> anyhow::Result<Self> {
        // 服务可用性提前暴露：spawn 失败走现有「会话启动失败」Info 路径。
        ensure_service().map_err(anyhow::Error::msg)?;
        let model_name_snapshot = model_name.map(str::to_string);
        let model_name = model_name_snapshot.clone();

        let (chat_tx, chat_rx) = std::sync::mpsc::channel::<ChatRequest_>();
        let handle = std::thread::spawn(move || {
            // 会话线程：循环发请求、消费事件流。
            while let Ok(req) = chat_rx.recv() {
                if let Err(e) = run_turn(
                    &answers,
                    &confirms,
                    &model_name,
                    task_id,
                    &req.text,
                    &req.pinned_skills,
                    &req.execution_mode,
                    &req.cancel,
                ) {
                    let _ = answers.send((task_id, "error".into(), format!("{e:#}")));
                }
            }
        });
        Ok(Self {
            chat_tx,
            model_name: model_name_snapshot,
            _handle: handle,
        })
    }

    /// 提问（UI 线程调用）。
    pub fn ask(
        &self,
        text: String,
        pinned_skills: Vec<String>,
        execution_mode: String,
        cancel: Arc<AtomicBool>,
    ) -> bool {
        self.chat_tx
            .send(ChatRequest_ {
                text,
                pinned_skills,
                execution_mode,
                cancel,
            })
            .is_ok()
    }
}

impl Drop for AgentSession {
    fn drop(&mut self) {
        // 断开 channel 结束线程；常驻服务全局共享，随进程退出清理。
    }
}

/// 判断错误是否为模型 API 类错误（配置错/额度/认证/超时等）。
fn is_model_api_error(raw: &str) -> bool {
    let markers = [
        "Error code: 4",
        "Error code: 5",
        "APIConnection",
        "APITimeout",
        "RateLimit",
        "Authentication",
        "内网错误",
        "内部错误",
        "Connection error",
        "timed out",
        "connect error",
        "SSL",
        "404",
        "429",
        "401",
        "403",
        "500",
        "502",
        "503",
    ];
    markers.iter().any(|m| raw.contains(m))
}

/// 把 harness 的原始报错展开成用户可读的模型诊断：
/// 模型不可用/配置错误时给出「哪个模型、什么原因、怎么办（含可切换模型列表）」。
/// 非 API 类错误原样返回，不添加噪音。
fn model_error_hint(raw: &str, model: &ModelSpec) -> String {
    if !is_model_api_error(raw) {
        return raw.to_string();
    }
    // 从报错提取原因分类
    let reason = if raw.contains("429") || raw.contains("RateLimit") || raw.contains("usage limit")
    {
        "额度用尽/请求过于频繁"
    } else if raw.contains("404") || raw.contains("Not Found") {
        "接口路径不存在（base_url 配置错误？）"
    } else if raw.contains("401") || raw.contains("Authentication") || raw.contains("Unauthorized")
    {
        "API key 无效或未授权"
    } else if raw.contains("403") || raw.contains("Forbidden") {
        "无访问权限"
    } else if raw.contains("timed out")
        || raw.contains("APITimeout")
        || raw.contains("Connection error")
        || raw.contains("connect error")
        || raw.contains("SSL")
    {
        "网络连接失败或超时"
    } else if raw.contains("500") || raw.contains("502") || raw.contains("503") {
        "模型服务端异常"
    } else {
        "模型服务不可用"
    };
    // 可切换模型：读当前配置，排除出错的那个
    let alternatives = config::load()
        .map(|cfg| {
            cfg.models
                .iter()
                .filter(|m| m.name != model.name)
                .map(|m| m.name.clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let switch_tip = if alternatives.is_empty() {
        "请先在「设置 → 模型」中添加一个可用模型。".to_string()
    } else {
        format!(
            "请点击输入框上方「🤖 模型 ▾」切换到：{}。",
            alternatives.join(" / ")
        )
    };
    format!(
        "⚠️ 模型「{name}」不可用：{reason}\n模型地址：{base}\n原始报错：{raw}\n{switch_tip}",
        name = model.name,
        base = model.base_url,
        raw = raw,
        switch_tip = switch_tip,
    )
}

/// 跑一轮对话：发 chat 请求、消费事件流到 done/error。
/// 卡片链路诊断日志：追加到 /tmp/opencopilet-card-diag.log（临时排查用）。
fn diag_log(line: String) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("/tmp/opencopilet-card-diag.log")
    {
        let _ = writeln!(f, "{}", line);
    }
}

fn run_turn(
    answers: &Sender<AnswerEvent>,
    confirms: &Sender<ConfirmRequest>,
    model_name: &Option<String>,
    task_id: u64,
    text: &str,
    pinned_skills: &[String],
    execution_mode: &str,
    cancel: &Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let model = resolve_model(model_name.as_deref()).map_err(anyhow::Error::msg)?;
    let mcp_specs: Vec<opencopilet_agent::harness::McpServerSpec> = config::load_mcp_servers()
        .map(|file| file.to_server_map())
        .unwrap_or_default()
        .iter()
        .map(|(name, entry)| {
            let mut headers = std::collections::HashMap::new();
            if !entry.token.is_empty() {
                headers.insert("Authorization".to_string(), format!("Bearer {}", entry.token));
            }
            opencopilet_agent::harness::McpServerSpec {
                name: name.clone(),
                url: entry.url.clone(),
                headers,
            }
        })
        .collect();
    // 与 deepagents 内建工具名对齐（LocalShellBackend 装配出 execute 而非 shell）：
    // shell 命令（rm/mv 等删除破坏性操作）、写文件、改文件都需 HITL 确认。
    let dangerous = vec![
        "execute".to_string(),
        "write_file".to_string(),
        "edit_file".to_string(),
    ];
    let workspace = std::env::var("HOME")
        .map(|home| format!("{home}/OpenCopilet/workspace/task-{task_id}"))
        .unwrap_or_else(|_| std::env::temp_dir().join(format!("task-{task_id}")).to_string_lossy().into_owned());
    let workspace_for_events = workspace.clone();

    let req = ChatRequest::chat(
        format!("req-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()),
        model.clone(),
        vec![ChatMessage {
            role: "user".into(),
            content: text.to_string(),
        }],
        workspace,
        mcp_specs,
        dangerous,
        StopConditions::default(),
        Some(task_id),
        pinned_skills.to_vec(),
    )
    .with_execution_mode(execution_mode);

    // 整个轮次独占共享连接（事件流 + 确认回传都走它）。
    let svc_arc = shared_service().clone();
    let mut svc_guard = svc_arc.lock().unwrap_or_else(|e| e.into_inner());
    {
        let svc = svc_guard
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Harness 服务不可用"))?;
        svc.send(&req).context("发送 chat 请求失败")?;
    }

    // 流式消费：token 追加「正在生成」的 assistant 消息，过程事件打 Info。
    let mut streaming = String::new();
    // 「本次始终允许」标志：仅本轮（当前 run_turn 请求）生效，回合结束销毁。
    let mut always_allow = false;
    // 子任务中间输出的行缓冲（channel=info 的 token 聚合为整行后进活动日志）。
    let mut sub_log = String::new();
    // 本轮已展示过的文件卡片路径（tool_result 主通道 + 兜底扫描去重）。
    let mut reported_files: std::collections::HashSet<String> = std::collections::HashSet::new();
    // 本轮产生的文件（按产生顺序编号）：done 时判定「最终文件」后再展示。
    let mut produced_files: Vec<(usize, String)> = Vec::new();
    let mut turn_file_counter: usize = 0;
    // 本轮开始时刻（兜底扫描只认其后新增的文件）。
    let turn_start = std::time::SystemTime::now();
    // 取消置位后无事件的最长等待：LLM 非流式调用可能长时间不产生事件，
    // 协议级 cancel 要等它返回才生效；超过硬超时直接放弃本轮（按钮不卡死）。
    let cancel_grace = std::time::Duration::from_secs(15);
    let mut since_cancel: Option<std::time::Instant> = None;
    loop {
        // 停止按钮：置位取消标志。
        // 1) 先向 Python 发协议级 cancel，让执行流在 stream chunk 边界协作式中止
        //    （真正停止生成，而不是只丢弃后续事件）；
        // 2) 再发「⏹ 已停止」终态消息，UI 收到后才把按钮恢复为「发送」。
        // 服务 hang 住时事件也停了，这里再兜底发一条终止消息，按钮不会永久卡死。
        if cancel.load(Ordering::Relaxed) {
            if let Some(svc) = svc_guard.as_mut() {
                let _ = svc.send_cancel(&req.id);
            }
            // 首次发现取消起计时；硬超时内无终止事件则放弃等待。
            let deadline_passed = since_cancel
                .get_or_insert(std::time::Instant::now())
                .elapsed()
                >= cancel_grace;
            if deadline_passed {
                let _ = answers.send((task_id, "assistant".into(), "⏹ 已停止（请求仍在后台执行，结果将被丢弃）".into()));
                return Ok(());
            }
        } else {
            since_cancel = None;
        }
        // 带超时读取：长超时期间无事件（LLM 慢/无输出）也能回头检查取消标志。
        let ev = {
            let svc = svc_guard
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("Harness 服务不可用"))?;
            match svc.poll_event(std::time::Duration::from_millis(250)) {
                EventPoll::Event(item) => match item? {
                    Some(ev) => ev,
                    None => anyhow::bail!("Harness 服务意外退出（EOF）"),
                },
                EventPoll::Timeout => continue,
            }
        };
        if ev.id != req.id {
            continue; // 其它请求的事件
        }
        match ev.kind.as_str() {
            "token" => {
                if let Some(t) = ev.text {
                    // channel=info：子任务中间输出，进活动日志滚动（聚合成行），
                    // 不进聊天区；聊天区只出现 synthesizer 的最终统一结论。
                    if ev.channel.as_deref() == Some("info") {
                        sub_log.push_str(&t);
                        if t.contains('\n') {
                            let line = sub_log.trim_end().to_string();
                            sub_log.clear();
                            if !line.is_empty() {
                                let _ = answers.send((task_id, "info".into(), line));
                            }
                        }
                        continue;
                    }
                    streaming.push_str(&t);
                    // UI 契约是增量追加（poll_agent 对 stream 做 push_str），
                    // 这里必须发增量片段；发全量会导致消息内容滚雪球重复。
                    let _ = answers.send((task_id, "stream".into(), t));
                }
            }
            "tool_call" => {
                let name = ev.name.clone().unwrap_or_default();
                let args = ev.args.as_ref().map(|a| a.to_string()).unwrap_or_default();
                let _ = answers.send((task_id, "info".into(), format!("⚙ {name}({args})")));
            }
            "tool_result" => {
                let name = ev.name.clone().unwrap_or_default();
                let mark = if ev.tool_ok.or(ev.ok).unwrap_or(true) { "✓" } else { "✗" };
                let result = ev.result.clone().unwrap_or_default();
                let _ = answers.send((task_id, "info".into(), format!("{mark} {name}：{result}")));
                // agent 写文件成功 → 只收集路径，不立即发卡片；
                // done 时统一判定「最终文件」再展示，中间产物不进对话流。
                // 注意：Python 侧 tool_result 的成功位字段名是 "ok"
                //（events.py event_tool_result），protocol.rs 的 tool_ok
                // 是历史遗留别名，始终为 None——必须回退读 ok。
                if name == "write_file" {
                    let success = ev.tool_ok.or(ev.ok).unwrap_or(false);
                    diag_log(format!("[card-diag] write_file tool_result: ok={success:?} tool_ok={:?} ev_ok={:?} result={result:?}", ev.tool_ok, ev.ok));
                    if success {
                        if let Some(path) = extract_written_path(&result, &workspace_for_events) {
                            diag_log(format!("[card-diag] 收集: {path}"));
                            produced_files.push((turn_file_counter, path));
                        } else {
                            diag_log(format!("[card-diag] 提取路径失败: {result}"));
                        }
                    }
                }
            }
            "todos_update" => {
                if let Some(todos) = ev.todos {
                    let lines: Vec<String> = todos
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|t| {
                                    let c = t.get("content")?.as_str()?;
                                    let s = t.get("status").and_then(|s| s.as_str()).unwrap_or("pending");
                                    let mark = match s {
                                        "completed" => "[x]",
                                        "in_progress" => "[~]",
                                        _ => "[ ]",
                                    };
                                    Some(format!("{mark} {c}"))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let _ = answers.send((task_id, "info".into(), format!("清单：{}", lines.join(" / "))));
                }
            }
            "subagent_start" => {
                let task = ev.summary.clone().unwrap_or_default();
                let _ = answers.send((task_id, "info".into(), format!("↳ 子任务开始：{task}")));
            }
            "subagent_done" => {
                let summary = ev.summary.clone().unwrap_or_default();
                let _ = answers.send((task_id, "info".into(), format!("↳ 子任务完成：{summary}")));
            }
            "router_decision" => {
                let mode = ev.mode.clone().unwrap_or_default();
                let reason = ev
                    .reason
                    .clone()
                    .or_else(|| ev.summary.clone())
                    .unwrap_or_default();
                let label = if mode == "plan" { "已判定复杂任务，进入规划" } else { "简单任务，直接执行" };
                let line = if reason.is_empty() { label.to_string() } else { format!("{label}（{reason}）") };
                let _ = answers.send((task_id, "info".into(), format!("☰ {line}")));
            }
            "plan_created" => {
                let items: Vec<String> = ev
                    .plan
                    .as_ref()
                    .and_then(|p| p.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|t| {
                                let title = t.get("title")?.as_str()?;
                                let deps = t
                                    .get("depends_on")
                                    .and_then(|d| d.as_array())
                                    .map(|a| {
                                        a.iter()
                                            .filter_map(|v| v.as_str())
                                            .collect::<Vec<_>>()
                                            .join(",")
                                    })
                                    .unwrap_or_default();
                                let id = t.get("id").and_then(|v| v.as_str()).unwrap_or("");
                                Some(if deps.is_empty() {
                                    format!("  {id} {title}")
                                } else {
                                    format!("  {id} {title}（依赖：{deps}）")
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if items.is_empty() {
                    // planner 兜底（空 plan = 单任务直出），不打列表
                } else {
                    let _ = answers.send((task_id, "info".into(), format!("☰ 任务拆解：\n{}", items.join("\n"))));
                }
            }
            "plan_progress" => {
                let sub_id = ev.name.clone().unwrap_or_default();
                let status = ev.status.clone().unwrap_or_default();
                let summary = ev.result_summary.clone().unwrap_or_default();
                let (mark, label) = match status.as_str() {
                    "running" => ("⚙", "开始"),
                    "done" => ("✓", "完成"),
                    "failed" => ("✗", "失败"),
                    _ => ("·", &status[..]),
                };
                let line = if summary.is_empty() {
                    format!("{mark} 子任务 {sub_id} {label}")
                } else {
                    format!("{mark} 子任务 {sub_id} {label}：{summary}")
                };
                let _ = answers.send((task_id, "info".into(), line));
            }
            "review_result" => {
                // review_result 的 ok 在 HarnessEvent.ok 字段（与 result 事件共用）
                let passed = ev.ok.unwrap_or(false);
                let gaps = ev
                    .gaps
                    .as_ref()
                    .and_then(|g| g.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str())
                            .collect::<Vec<_>>()
                            .join("；")
                    })
                    .unwrap_or_default();
                let rounds_left = ev.rounds_left.unwrap_or(0);
                let line = if passed {
                    "✓ 验收通过".to_string()
                } else if rounds_left > 0 {
                    format!("⚠ 验收未通过（{gaps}），将重新规划（剩余 {rounds_left} 次）")
                } else {
                    format!("⚠ 验收未通过（{gaps}），已达重规划上限，需人工确认")
                };
                let _ = answers.send((task_id, "info".into(), line));
            }
            "confirm_request" => {
                let confirm_id = ev.confirm_id.clone().unwrap_or_default();
                let summary = ev.summary.clone().unwrap_or_default();
                // 「本次始终允许」已生效：后续确认全部自动放行，不再弹条。
                if always_allow {
                    let _ = answers.send((task_id, "info".into(), format!("☑ 已放行（本轮始终允许）：{summary}")));
                    let svc = svc_guard
                        .as_mut()
                        .ok_or_else(|| anyhow::anyhow!("Harness 服务不可用"))?;
                    svc.send_confirm_response(&req.id, &confirm_id, true)
                        .context("发送确认回传失败")?;
                    continue;
                }
                // 发确认请求到界面，阻塞等用户点击。等待期间也响应停止：
                // 取消等价「拒绝危险工具」，本轮继续到自然结束或事件边界退出。
                let (reply_tx, reply_rx) = std::sync::mpsc::channel::<ConfirmReply>();
                let _ = confirms.send(ConfirmRequest {
                    summary: summary.clone(),
                    reply: reply_tx,
                });
                let mut allow = false;
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        break; // 视为拒绝；下一轮循环顶部发终止消息
                    }
                    match reply_rx.recv_timeout(std::time::Duration::from_millis(250)) {
                        Ok(reply) => {
                            match reply {
                                ConfirmReply::Allow => allow = true,
                                ConfirmReply::Deny => allow = false,
                                ConfirmReply::AllowAllThisTurn => {
                                    allow = true;
                                    always_allow = true;
                                }
                            }
                            break;
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                // 协议允许：确认挂起期间该请求无后续事件，此时写回传是安全的。
                let svc = svc_guard
                    .as_mut()
                    .ok_or_else(|| anyhow::anyhow!("Harness 服务不可用"))?;
                svc.send_confirm_response(&req.id, &confirm_id, allow)
                    .context("发送确认回传失败")?;
            }
            "done" => {
                // 子任务日志残行冲刷。
                let rest = sub_log.trim_end().to_string();
                if !rest.is_empty() {
                    let _ = answers.send((task_id, "info".into(), rest));
                    sub_log.clear();
                }
                // 终态回答先拿到：最终文件判定要用它做「回答提及」匹配。
                // final_answer 为空时回退用已累积的流文本，避免回答整体消失。
                let answer = match ev.answer {
                    Some(a) if !a.is_empty() => a,
                    _ => streaming.clone(),
                };
                // 兜底扫描：write_file 事件没带全路径或 agent 用 execute 生成
                // 文件时，扫工作区找到本轮开始后新增的文件补进候选。
                // 注意：scan_new_files 只用 reported 过滤「已展示」，这里
                // **不能**把扫描结果写进 reported——否则下面 final 循环的
                // reported.insert 会返回 false，卡片事件被吞（实测根因）。
                for path in scan_new_files(&workspace_for_events, turn_start, &reported_files) {
                    diag_log(format!("[card-diag] 扫描补进: {path}"));
                    turn_file_counter += 1;
                    produced_files.push((turn_file_counter, path));
                }
                // 只展示「最终文件」：回答文本中提到的文件（模型点名交付的）；
                // 一个都没提到时回退为最后生成的 1 个文件。中间产物不进对话流。
                let final_files = pick_final_files(&produced_files, &answer);
                diag_log(format!("[card-diag] produced={:?} final={:?}", produced_files, final_files));
                let mut file_marks = String::new();
                let mut file_events: Vec<String> = Vec::new();
                for path in final_files {
                    if reported_files.insert(path.clone()) {
                        // 持久化标记行：随回答进 checkpointer，重启后可重建卡片。
                        file_marks.push_str(&format!("\n[文件: {path}]\n"));
                        file_events.push(path);
                    }
                }
                // 先发固化回答（UI 拿它替换流式半成品；标记行由 UI 剥离，
                // 不以文字渲染），再发 file 事件（卡片排在回答之后）。
                // 顺序反了会把卡片插在半成品与固化之间，破坏半成品删除判定。
                let mut persisted = answer;
                if !file_marks.is_empty() {
                    persisted.push_str("\n\n");
                    persisted.push_str(file_marks.trim_end());
                }
                let _ = answers.send((task_id, "assistant".into(), persisted));
                for path in file_events {
                    let _ = answers.send((task_id, "file".into(), path));
                }
                return Ok(());
            }
            "error" => {
                let raw = ev.message.unwrap_or_else(|| "未知错误".into());
                anyhow::bail!("{}", model_error_hint(&raw, &model));
            }
            _ => {}
        }
    }
}

/// 从本轮产物中挑出「最终文件」：回答文本中提到的文件（按产生顺序）；
/// 一个都没提到时回退为最后生成的 1 个文件（最新交付物）。
///
/// 提及匹配用文件名（不含目录），大小写不敏感——回答通常写
/// 「已生成 report.csv」而非完整路径。
fn pick_final_files(
    produced: &[(usize, String)],
    answer: &str,
) -> Vec<String> {
    if produced.is_empty() {
        return Vec::new();
    }
    let answer_lower = answer.to_lowercase();
    let mentioned: Vec<String> = produced
        .iter()
        .filter(|(_, path)| {
            let name = std::path::Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            !name.is_empty() && answer_lower.contains(&name)
        })
        .map(|(_, path)| path.clone())
        .collect();
    if !mentioned.is_empty() {
        return mentioned;
    }
    // 回退：最后生成的 1 个文件（编号最大 = 最新交付物）。
    let last = produced
        .iter()
        .max_by_key(|(seq, _)| *seq)
        .map(|(_, path)| path.clone());
    last.into_iter().collect()
}

/// 从 write_file 的 tool_result 文本提取落盘文件的**绝对路径**。
///
/// deepagents 成功回包形如 `Updated file <路径>`，路径可能是相对工作区的
/// （实测 `hello.txt`、`out/report.md`）也可能是绝对路径。策略：
/// 1. 文本里出现工作区前缀的绝对路径且真实存在 → 直接用；
/// 2. `Updated file <path>` 模式 → 拼到 workspace 下，存在即用；
/// 3. 都不行 → None（兜底扫描会补）。
fn extract_written_path(result: &str, workspace: &str) -> Option<String> {
    let ws = std::path::Path::new(workspace);
    // 1) 结果里出现 workspace 前缀的绝对路径。
    for token in result.split(|c: char| c.is_whitespace() || c == '`' || c == '"' || c == '\'') {
        let t = token.trim_end_matches(|c: char| c == ',' || c == ')' || c == '：' || c == ':');
        if t.starts_with(workspace) && std::path::Path::new(t).is_file() {
            return Some(t.to_string());
        }
    }
    // 2) "Updated file <path>"（或含路径的任意尾行）→ 相对路径拼 workspace。
    for token in result.split_whitespace() {
        let candidate = ws.join(token);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

/// 兜底扫描：递归找工作区内 mtime > turn_start 的文件，排除中间目录与
/// 已报告过的路径。返回新文件绝对路径列表（按修改时间升序）。
fn scan_new_files(
    workspace: &str,
    turn_start: std::time::SystemTime,
    reported: &std::collections::HashSet<String>,
) -> Vec<String> {
    let skip_dirs = ["inbox", "__pycache__", "node_modules", ".git", ".venv", "target"];
    let mut found: Vec<(std::time::SystemTime, String)> = Vec::new();
    let mut stack = vec![std::path::PathBuf::from(workspace)];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                if !skip_dirs.contains(&name.as_str()) {
                    stack.push(p);
                }
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let Ok(mtime) = meta.modified() else { continue };
            if mtime <= turn_start {
                continue;
            }
            let path = p.to_string_lossy().into_owned();
            if reported.contains(&path) {
                continue;
            }
            found.push((mtime, path));
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found.into_iter().map(|(_, p)| p).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_final_files_prefers_mentioned_in_answer() {
        let produced = vec![
            (1, "/ws/inbox/step1.csv".to_string()),
            (2, "/ws/inbox/step2_tmp.txt".to_string()),
            (3, "/ws/report.csv".to_string()),
        ];
        // 回答提到 report.csv → 只出它
        let got = pick_final_files(&produced, "已完成，最终结果在 report.csv 中。");
        assert_eq!(got, vec!["/ws/report.csv".to_string()]);
        // 回答提到多个 → 按产生顺序全出
        let got = pick_final_files(
            &produced,
            "生成了 report.csv 和 step1.csv 两个交付文件。",
        );
        assert_eq!(
            got,
            vec!["/ws/inbox/step1.csv".to_string(), "/ws/report.csv".to_string()]
        );
    }

    #[test]
    fn pick_final_files_falls_back_to_last_produced() {
        let produced = vec![
            (1, "/ws/intermediate.md".to_string()),
            (2, "/ws/final.pdf".to_string()),
        ];
        // 回答没提任何文件名 → 回退最后生成的 1 个
        let got = pick_final_files(&produced, "任务完成，请查看结果。");
        assert_eq!(got, vec!["/ws/final.pdf".to_string()]);
        // 无产物 → 空
        assert!(pick_final_files(&[], "完成").is_empty());
    }

    #[test]
    fn pick_final_files_mention_uses_basename_case_insensitive() {
        let produced = vec![(1, "/ws/Report.CSV".to_string())];
        let got = pick_final_files(&produced, "结果已写入 report.csv。");
        assert_eq!(got, vec!["/ws/Report.CSV".to_string()]);
    }

    #[test]
    fn extract_written_path_finds_workspace_file() {
        let tmp = std::env::temp_dir().join(format!("oc-wp-test-{}", std::process::id()));
        let ws = tmp.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let f = ws.join("out.csv");
        std::fs::write(&f, b"x").unwrap();

        // 结果文本带绝对路径 → 直接命中
        let got = extract_written_path(&format!("已写入 {}", f.display()), ws.to_str().unwrap());
        assert_eq!(got.as_deref(), Some(f.to_str().unwrap()));
        // deepagents 实际回包形态：Updated file <相对路径> → 拼到 workspace
        let got = extract_written_path("Updated file out.csv", ws.to_str().unwrap());
        assert_eq!(got.as_deref(), Some(f.to_str().unwrap()));
        // 子目录相对路径
        let sub = ws.join("out");
        std::fs::create_dir_all(&sub).unwrap();
        let sub_file = sub.join("report.md");
        std::fs::write(&sub_file, b"y").unwrap();
        let got = extract_written_path("Updated file out/report.md", ws.to_str().unwrap());
        assert_eq!(got.as_deref(), Some(sub_file.to_str().unwrap()));
        // 都找不到 → None
        let empty_ws = tmp.join("ws2");
        std::fs::create_dir_all(&empty_ws).unwrap();
        assert_eq!(
            extract_written_path("nothing", empty_ws.to_str().unwrap()),
            None
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn scan_new_files_skips_inbox_and_old_files() {
        let tmp = std::env::temp_dir().join(format!("oc-scan-test-{}", std::process::id()));
        let ws = tmp.join("ws");
        std::fs::create_dir_all(ws.join("inbox")).unwrap();
        std::fs::create_dir_all(ws.join("sub")).unwrap();
        let old = ws.join("old.txt");
        std::fs::write(&old, b"old").unwrap();
        let new_f = ws.join("sub").join("new.md");
        std::fs::write(&new_f, b"new").unwrap();
        let in_inbox = ws.join("inbox").join("att.csv");
        std::fs::write(&in_inbox, b"att").unwrap();
        // 保证 mtime 有差异
        std::thread::sleep(std::time::Duration::from_millis(20));
        let turn_start = std::time::SystemTime::now();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let fresh = ws.join("fresh.json");
        std::fs::write(&fresh, b"{}").unwrap();

        let got = scan_new_files(
            ws.to_str().unwrap(),
            turn_start,
            &std::collections::HashSet::new(),
        );
        assert_eq!(got, vec![fresh.to_string_lossy().into_owned()]);

        // 已报告过的不重复
        let mut reported = std::collections::HashSet::new();
        reported.insert(fresh.to_string_lossy().into_owned());
        assert!(scan_new_files(ws.to_str().unwrap(), turn_start, &reported).is_empty());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn spec(name: &str, base: &str) -> ModelSpec {
        ModelSpec {
            name: name.into(),
            base_url: base.into(),
            api_key: "k".into(),
        }
    }

    #[test]
    fn model_error_hint_classifies_api_errors() {
        let m = spec("DeepSeek-V4-Flash", "https://x.example/api/v1");
        let out = model_error_hint(
            "执行失败：Error code: 429 - Daily usage limit exceeded",
            &m,
        );
        assert!(out.contains("模型「DeepSeek-V4-Flash」不可用"));
        assert!(out.contains("额度用尽"));
        assert!(out.contains("https://x.example/api/v1"));
        assert!(out.contains("原始报错"));

        let out404 = model_error_hint(
            "执行失败：Error code: 404 - 内部错误，请联系管理员",
            &m,
        );
        assert!(out404.contains("base_url 配置错误"));

        let out401 = model_error_hint("执行失败：Error code: 401 - Unauthorized", &m);
        assert!(out401.contains("API key 无效"));
    }

    #[test]
    fn model_error_hint_lists_alternatives_and_passes_through() {
        let m = spec("DeepSeek-V4-Flash", "https://x.example/api/v1");
        // HOME 未配置模型时应提示去设置添加；此处 config::load 可能读到真实配置，
        // 只断言「非 API 错误透传」与「404 提示包含切换指引关键词」。
        let plain = model_error_hint("执行失败：消息解析失败", &m);
        assert_eq!(plain, "执行失败：消息解析失败");

        let out = model_error_hint("执行失败：Error code: 404 - Not Found", &m);
        assert!(
            out.contains("切换到")
                || out.contains("设置 → 模型"),
            "应包含切换指引：{out}"
        );
    }
}
