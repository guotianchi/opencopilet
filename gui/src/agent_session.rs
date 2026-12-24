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
    ChatMessage, ChatRequest, HarnessService, ModelSpec, StopConditions,
};
use opencopilet_common::config;

use crate::app_state::ConfirmRequest;

/// 发往界面的回传：(task_id, role, text)。
///
/// 带 task_id 让 UI 按「消息属于哪个任务」路由，而不是错误地挂到当前选中任务。
pub type AnswerEvent = (u64, String, String);

/// 发往界面的提问请求（从 UI 线程）。
pub struct ChatRequest_ {
    pub text: String,
    /// 用户点名挂载的 skill（斜杠命令解析；空=模型自主渐进加载）。
    pub pinned_skills: Vec<String>,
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
    /// Drop 时 detach（channel 关闭自然结束线程）。
    _handle: std::thread::JoinHandle<()>,
}

impl std::fmt::Debug for AgentSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentSession").finish_non_exhaustive()
    }
}

impl AgentSession {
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
        let model_name = model_name.map(str::to_string);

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
                    &req.cancel,
                ) {
                    let _ = answers.send((task_id, "error".into(), format!("{e:#}")));
                }
            }
        });
        Ok(Self {
            chat_tx,
            _handle: handle,
        })
    }

    /// 提问（UI 线程调用）。
    pub fn ask(&self, text: String, pinned_skills: Vec<String>, cancel: Arc<AtomicBool>) -> bool {
        self.chat_tx
            .send(ChatRequest_ {
                text,
                pinned_skills,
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

/// 跑一轮对话：发 chat 请求、消费事件流到 done/error。
fn run_turn(
    answers: &Sender<AnswerEvent>,
    confirms: &Sender<ConfirmRequest>,
    model_name: &Option<String>,
    task_id: u64,
    text: &str,
    pinned_skills: &[String],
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
    let dangerous = vec!["write_file".to_string(), "shell".to_string()];
    let workspace = std::env::var("HOME")
        .map(|home| format!("{home}/OpenCopilet/workspace/task-{task_id}"))
        .unwrap_or_else(|_| std::env::temp_dir().join(format!("task-{task_id}")).to_string_lossy().into_owned());

    let req = ChatRequest::chat(
        format!("req-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()),
        model,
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
    );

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
    // 子任务中间输出的行缓冲（channel=info 的 token 聚合为整行后进活动日志）。
    let mut sub_log = String::new();
    loop {
        // 停止按钮：命中取消标志即结束本轮（尽力中断，事件边界生效）。
        if cancel.load(Ordering::Relaxed) {
            let _ = answers.send((task_id, "assistant".into(), "⏹ 已停止".into()));
            return Ok(());
        }
        let ev = {
            let svc = svc_guard
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("Harness 服务不可用"))?;
            match svc.next_event() {
                Ok(Some(ev)) => ev,
                Ok(None) => anyhow::bail!("Harness 服务意外退出（EOF）"),
                Err(e) => return Err(e),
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
                let mark = if ev.tool_ok.unwrap_or(true) { "✓" } else { "✗" };
                let result = ev.result.clone().unwrap_or_default();
                let _ = answers.send((task_id, "info".into(), format!("{mark} {name}：{result}")));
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
                let reason = ev.summary.clone().unwrap_or_default();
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
                // 发确认请求到界面，阻塞等用户点击。
                let (reply_tx, reply_rx) = std::sync::mpsc::channel::<bool>();
                let _ = confirms.send(ConfirmRequest {
                    summary: summary.clone(),
                    reply: reply_tx,
                });
                let allow = reply_rx.recv().unwrap_or(false);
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
                // 终态：固化回答（stream 阶段的半成品已由 UI 替换）。
                // final_answer 为空时回退用已累积的流文本，避免回答整体消失。
                let answer = match ev.answer {
                    Some(a) if !a.is_empty() => a,
                    _ => streaming.clone(),
                };
                let _ = answers.send((task_id, "assistant".into(), answer));
                return Ok(());
            }
            "error" => {
                anyhow::bail!(ev.message.unwrap_or_else(|| "未知错误".into()));
            }
            _ => {}
        }
    }
}
