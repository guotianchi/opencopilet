//! Agent 会话后台线程：经 Harness 常驻服务（Python Deep Agents）问答。
//!
//! 每个 GUI 任务一个会话句柄。线程启动常驻服务（首个会话创建，后续复用），
//! 界面经 channel 提问；token 追加「正在生成的 assistant 消息」，过程事件
//! 转 Info 行，confirm_request 转界面确认条（现有 ConfirmRequest UI），
//! done 固化回答。历史回放由 Python 侧 checkpointer 承载（thread_id=task_id）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc::Sender};

use anyhow::Context;
use xharness_agent::harness::{
    ChatMessage, ChatRequest, HarnessEvent, HarnessService, ModelSpec, StopConditions,
    storage_client,
};
use xharness_common::config;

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

/// 全局共享常驻服务 + 中央分发器：多任务并行的事件多路复用。
///
/// 结构：一条 Python 常驻服务连接，专职分发线程持有它循环收事件，
/// 按 req.id 把事件投递到对应请求的 per-request channel；run_turn 从
/// 自己的 channel 收事件（不再独占连接）。管理动作（task.*）走旁路
/// channel + 超时，与长轮次并发互不阻塞——这是「执行中任务卡死新建/
/// 其它任务」卡死问题的修复核心。
type SharedService = std::sync::Arc<std::sync::Mutex<Option<HarnessService>>>;

static SERVICE: std::sync::OnceLock<SharedService> = std::sync::OnceLock::new();

fn shared_service() -> &'static SharedService {
    SERVICE.get_or_init(|| std::sync::Arc::new(std::sync::Mutex::new(None)))
}

/// 分发线程存活标志：服务 EOF / 读线程异常时置 false，供 ensure_dispatcher
/// 检测并重建服务（否则静态里永远握着死连接，GUI 永久失联）。
static DISPATCHER_ALIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// req.id 全局计数器：同毫秒内多个请求不碰撞（task_id 已在 id 里，但
/// 同一任务「排队中」的第二个请求仍会同 task_id+millis，counter 兜底）。
static REQ_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn next_req_id(task_id: u64) -> String {
    let n = REQ_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("req-{task_id}-{ms}-{n}")
}

/// 单个请求的接收端：run_turn / with_service 各持有一个，从分发线程收自己
/// 的事件。发送端在分发线程的注册表里，请求结束（done/error/丢弃）时注销。
type ReqRx = std::sync::mpsc::Receiver<HarnessEvent>;
/// 分发线程侧的发送端 + 注册表条目。
type ReqTx = std::sync::mpsc::Sender<HarnessEvent>;

/// 注册表：req.id → 发送端。分发线程独占（Mutex 只护插入/移除）。
type Registry = std::sync::Arc<std::sync::Mutex<std::collections::HashMap<String, ReqTx>>>;

fn registry() -> &'static Registry {
    static REG: std::sync::OnceLock<Registry> = std::sync::OnceLock::new();
    REG.get_or_init(|| std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())))
}

/// 启动（或复用）常驻服务 + 分发线程。成功后所有事件都由分发线程路由。
///
/// 返回 true 表示服务可用（新建或已存活的连接）；false 表示启动失败。
fn ensure_dispatcher() -> Result<(), String> {
    // 测试模式：不起真实 Python 服务（XHARNESS_NO_HARNESS=1）。
    if std::env::var("XHARNESS_NO_HARNESS").as_deref() == Ok("1") {
        return Err("测试模式：Harness 服务已禁用".into());
    }
    let mut guard = shared_service().lock().unwrap_or_else(|e| e.into_inner());
    // 已有连接先确认「子进程存活 + 分发线程存活」；任一失效则清掉重建
    // （恢复旧 ensure_service 的崩溃重启语义）。
    if guard.as_mut().is_some_and(|svc| svc.is_running())
        && DISPATCHER_ALIVE.load(std::sync::atomic::Ordering::Acquire)
    {
        return Ok(());
    }
    *guard = None;
    DISPATCHER_ALIVE.store(false, std::sync::atomic::Ordering::Release);
    let mut svc = HarnessService::start().map_err(|e| format!("{e:#}"))?;
    // serve 启动含 langchain import（约 2s）；ping 宽限 60s。
    // ping 走 manage()（读线程 channel），必须在分发线程接管前完成。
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
    // 分发线程接管：从读线程 channel 收事件，按 id 投递到注册表。
    // EOF/错误时清空注册表（所有等待方收到 Disconnected → 报「服务退出」）。
    let reg = registry().clone();
    let ev_rx = svc.take_event_rx();
    // 先置存活（持锁期间无外部请求），再 spawn：避免分发线程先 EOF 置 false、
    // 随后被这里的 store(true) 覆盖成「假活」。
    DISPATCHER_ALIVE.store(true, std::sync::atomic::Ordering::Release);
    if let Err(e) = std::thread::Builder::new()
        .name("harness-dispatcher".into())
        .spawn(move || loop {
            match ev_rx.recv() {
                Ok(Ok(Some(ev))) => {
                    let tx = reg
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&ev.id)
                        .cloned();
                    if let Some(tx) = tx {
                        let _ = tx.send(ev); // 接收端已丢弃（超时/取消）→ 忽略
                    }
                    // 无注册的事件（过期取消的确认回执等）直接丢弃。
                }
                _ => {
                    // 服务 EOF / 读线程错误 / 通道断开：断开所有等待方，
                    // 并标记分发器已死，下次请求会重建服务与分发线程。
                    DISPATCHER_ALIVE.store(false, std::sync::atomic::Ordering::Release);
                    reg.lock().unwrap_or_else(|e| e.into_inner()).clear();
                    break;
                }
            }
        })
    {
        DISPATCHER_ALIVE.store(false, std::sync::atomic::Ordering::Release);
        return Err(e.to_string());
    }
    *guard = Some(svc);
    Ok(())
}

/// 注册一个请求 id，返回接收端。必须在持有 send 锁的窗口内调用（见 dispatch_send）。
fn register_req(req_id: &str) -> (ReqRx, ReqTx) {
    let (tx, rx) = std::sync::mpsc::channel::<HarnessEvent>();
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(req_id.to_string(), tx.clone());
    (rx, tx)
}

/// 注销请求（轮次结束 / 超时 / 取消后调用，防止注册表泄漏）。
fn unregister_req(req_id: &str) {
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(req_id);
}

/// 借出共享服务发送一行请求（chat / manage / cancel / confirm_response），
/// 返回请求 id。发送锁只包住「写 stdin + 注册表登记」这一瞬，事件由分发
/// 线程路由——这是与旧「全轮持锁」的本质区别。
fn dispatch_send(f: impl FnOnce(&mut HarnessService, &str) -> anyhow::Result<()>, req_id: &str) -> anyhow::Result<ReqRx> {
    let (rx, _tx) = {
        // 注册先行：Python 响应可能快于发送返回（管理动作）。
        let (rx, tx) = register_req(req_id);
        let mut guard = shared_service().lock().unwrap_or_else(|e| e.into_inner());
        let svc = guard
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("Harness 服务不可用"))?;
        match f(svc, req_id) {
            Ok(()) => (rx, tx),
            Err(e) => {
                unregister_req(req_id);
                return Err(e);
            }
        }
    };
    Ok(rx)
}

/// 管理动作统一入口：发请求（借发送锁）→ 按超时收自己的 result 事件。
///
/// timeout 到仍无 result：报「服务忙」（并行轮次不阻塞管理动作的确定性）。
fn manage_call(
    action: &str,
    payload: Option<serde_json::Value>,
    timeout: std::time::Duration,
) -> anyhow::Result<HarnessEvent> {
    ensure_dispatcher().map_err(anyhow::Error::msg)?;
    let req_id = next_req_id(0);
    let rx = dispatch_send(
        |svc, id| {
            let req = ChatRequest::manage(id, action, payload);
            svc.send(&req)
        },
        &req_id,
    )?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            unregister_req(&req_id);
            anyhow::bail!("管理动作 {action} 超时（服务忙或无响应）");
        }
        match rx.recv_timeout(remaining) {
            Ok(ev) if ev.kind == "result" || ev.kind == "error" => {
                unregister_req(&req_id);
                return Ok(ev);
            }
            Ok(_ev) => continue, // 过程事件（管理动作不应有，保守跳过）
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                unregister_req(&req_id);
                anyhow::bail!("管理动作 {action} 超时（服务忙或无响应）");
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                unregister_req(&req_id);
                anyhow::bail!("Harness 服务意外退出");
            }
        }
    }
}

/// GUI 侧管理动作传输：实现 storage_client::ManageTransport，事件经分发线程。
pub struct DispatcherTransport;

impl xharness_agent::harness::storage_client::ManageTransport for DispatcherTransport {
    fn manage_call(&mut self, action: &str, payload: Option<serde_json::Value>) -> anyhow::Result<HarnessEvent> {
        manage_call(action, payload, std::time::Duration::from_secs(10))
    }
}

/// 借出分发传输执行一个管理动作（替代旧 with_service；调用方零改动迁移：
/// `with_service(|svc| storage_client::task_list(svc))` → `with_dispatch(|t| task_list(t))`）。
pub fn with_dispatch<T>(f: impl FnOnce(&mut DispatcherTransport) -> anyhow::Result<T>) -> anyhow::Result<T> {
    let mut t = DispatcherTransport;
    f(&mut t)
}

/// 并行轮次上限：同时最多 3 个 chat 轮次，超出在会话线程排队。
const CHAT_CONCURRENCY: usize = 3;

/// 并行许可计数器（Mutex<usize> 即可：acquire 占一个名额，drop 归还）。
static CHAT_PERMITS: std::sync::OnceLock<std::sync::Arc<std::sync::Mutex<usize>>> =
    std::sync::OnceLock::new();

fn chat_permits() -> &'static std::sync::Arc<std::sync::Mutex<usize>> {
    CHAT_PERMITS.get_or_init(|| std::sync::Arc::new(std::sync::Mutex::new(CHAT_CONCURRENCY)))
}

/// 占用一个并行名额；无余量时自旋等待（会话线程阻塞排队）。
///
/// 排队期间监听取消标志：用户点「停止」立即返回 false，不再干等其它
/// 任务让出名额（否则取消要等一个完整轮次结束才生效）。
fn acquire_chat_permit(cancel: &AtomicBool) -> bool {
    loop {
        {
            let mut n = chat_permits().lock().unwrap_or_else(|e| e.into_inner());
            if *n > 0 {
                *n -= 1;
                return true;
            }
        }
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

/// 归还并行名额。
fn release_chat_permit() {
    let mut n = chat_permits().lock().unwrap_or_else(|e| e.into_inner());
    *n = (*n + 1).min(CHAT_CONCURRENCY);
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
        ensure_dispatcher().map_err(anyhow::Error::msg)?;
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

/// 并行名额守卫：Drop 时归还（run_turn 任意退出路径都释放）。
struct PermitGuard;

impl Drop for PermitGuard {
    fn drop(&mut self) {
        release_chat_permit();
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
    execution_mode: &str,
    cancel: &Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let model = resolve_model(model_name.as_deref()).map_err(anyhow::Error::msg)?;
    let mcp_specs: Vec<xharness_agent::harness::McpServerSpec> = config::load_mcp_servers()
        .map(|file| file.to_server_map())
        .unwrap_or_default()
        .iter()
        .map(|(name, entry)| {
            let mut headers = std::collections::HashMap::new();
            if !entry.token.is_empty() {
                headers.insert("Authorization".to_string(), format!("Bearer {}", entry.token));
            }
            xharness_agent::harness::McpServerSpec {
                name: name.clone(),
                url: entry.url.clone(),
                headers,
            }
        })
        .collect();
    // 与 deepagents 内建工具名对齐（LocalShellBackend 装配出 execute 而非 shell）：
    // shell 命令（rm/mv 等删除破坏性操作）、写文件、改文件都需 HITL 确认。
    // browser_click / browser_type：浏览器点击与填表有外发副作用（提交表单、
    // 触发不可逆动作），需确认；浏览/截图/抽取是只读的，不打扰。
    let dangerous = vec![
        "execute".to_string(),
        "write_file".to_string(),
        "edit_file".to_string(),
        "browser_click".to_string(),
        "browser_type".to_string(),
    ];
    let workspace = std::env::var("HOME")
        .map(|home| format!("{home}/XHarness/workspace/task-{task_id}"))
        .unwrap_or_else(|_| std::env::temp_dir().join(format!("task-{task_id}")).to_string_lossy().into_owned());
    let workspace_for_events = workspace.clone();

    // 并发上限：超出 3 个并行轮次时排队。排队期间该任务 UI 保持
    // 「排队中」提示；拿不到名额不发请求，LLM 端点不被同时打爆。
    // queued 事件先于闸门发出，UI 侧任务行据此显示排队旋转图标。
    let _ = answers.send((task_id, "queued".into(), String::new()));
    if !acquire_chat_permit(cancel) {
        let _ = answers.send((task_id, "assistant".into(), "⏹ 已停止（排队中取消）".into()));
        return Ok(());
    }
    let _permit_guard = PermitGuard;
    let _ = answers.send((task_id, "info".into(), "▶ 开始执行".into()));

    let req = ChatRequest::chat(
        next_req_id(task_id),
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

    // 发送（瞬时持有发送锁）→ 注册 per-req 接收端；事件由中央分发线程
    // 按 req.id 投递到 rx。整个轮次不再独占连接——这是多任务并行的核心。
    let ev_rx = dispatch_send(
        |svc, id| {
            let req = ChatRequest { id: id.to_string(), ..req };
            svc.send(&req)
        },
        &req.id,
    )
    .context("发送 chat 请求失败")?;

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
            // cancel 行经发送锁瞬时发出，不影响其它任务的事件流。
            // 注意：dispatch_send 的第二个参数只是注册表占位键（发出后
            // 立即注销）；协议行必须带 Python 侧 active_bridges 使用的 req.id，
            // 否则确认响应会被 Python 静默丢弃、任务卡死在 confirm._ask。
            let _ = dispatch_send(
                |svc, _| svc.send_cancel(&req.id),
                &format!("cancel-{}", req.id),
            );
            // send_cancel 不产生事件，但注册表会留下条目；立即注销。
            unregister_req(&format!("cancel-{}", req.id));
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
        // 从本请求的 per-req channel 收事件（分发线程按 req.id 投递）。
        // 带超时读取：长超时期间无事件也能回头检查取消标志。
        let ev = match ev_rx.recv_timeout(std::time::Duration::from_millis(250)) {
            Ok(ev) => ev,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                anyhow::bail!("Harness 服务意外退出（事件通道断开）");
            }
        };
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
                    if success {
                        if let Some(path) = extract_written_path(&result, &workspace_for_events) {
                            produced_files.push((turn_file_counter, path));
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
                    let _ = dispatch_send(
                        |svc, _| svc.send_confirm_response(&req.id, &confirm_id, true),
                        &format!("confirm-{}-{confirm_id}", req.id),
                    );
                    unregister_req(&format!("confirm-{}-{confirm_id}", req.id));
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
                // 确认回传经发送锁瞬时发出（confirm_response 行无事件响应）。
                let confirm_key = format!("confirm-{}-{confirm_id}", req.id);
                dispatch_send(
                    |svc, _| svc.send_confirm_response(&req.id, &confirm_id, allow),
                    &confirm_key,
                )
                .context("发送确认回传失败")?;
                unregister_req(&confirm_key);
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
                    turn_file_counter += 1;
                    produced_files.push((turn_file_counter, path));
                }
                // 只展示「最终文件」：回答文本中提到的文件（模型点名交付的）；
                // 一个都没提到时回退为最后生成的 1 个文件。中间产物不进对话流。
                let final_files = pick_final_files(&produced_files, &answer);
                let mut file_marks = String::new();
                let mut file_events: Vec<String> = Vec::new();
                for path in final_files {
                    if reported_files.insert(path.clone()) {
                        // 持久化标记行：随回答进 checkpointer，重启后可重建卡片。
                        file_marks.push_str(&format!("\n[文件: {path}]\n"));
                        file_events.push(path);
                    }
                }
                // 组装持久化回答（回答正文 + 文件标记行），本轮展示与
                // 重启重建共用同一份。
                let mut persisted = answer;
                if !file_marks.is_empty() {
                    persisted.push_str("\n\n");
                    persisted.push_str(file_marks.trim_end());
                }
                // 先回写持久化回答：Python 侧（react 内层 deepagent / plan 的
                // _persist_exchange）在 done 事件前已把不带标记的回答落库，
                // 这里把带标记版本覆写回线程的最后一条 AIMessage，重启后
                // from_task_message 才能解析出文件卡片。失败只降级为
                // 「重启后无卡片」，不影响本轮展示。
                // 回写经分发器旁路（管理动作，10s 超时）；失败只降级为
                // 「重启后无卡片」，不影响本轮展示。
                let _ = with_dispatch(|t| {
                    storage_client::task_update_answer(t, task_id, &persisted)
                });
                // 先发固化回答（UI 拿它替换流式半成品；标记行由 UI 剥离，
                // 不以文字渲染），再发 file 事件（卡片排在回答之后）。
                // 顺序反了会把卡片插在半成品与固化之间，破坏半成品删除判定。
                let _ = answers.send((task_id, "assistant".into(), persisted));
                for path in file_events {
                    let _ = answers.send((task_id, "file".into(), path));
                }
                unregister_req(&req.id);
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

/// 生成脚本等中间源码扩展名：点名与回退选「最终文件」时都优先排除，
/// 避免把生成用的临时脚本当成交付物卡片（用户要脚本时仍会命中全为脚本的分支）。
fn is_helper_source(path: &str) -> bool {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "py" | "js" | "mjs" | "cjs" | "ts" | "sh" | "bash" | "zsh" | "rb" | "pl"
    )
}

/// 从本轮产物中挑出「最终文件」：回答文本中提到的文件（按产生顺序）；
/// 一个都没提到时回退为最后生成的 1 个非脚本文件（最新交付物）。
///
/// 提及匹配用文件名（不含目录），大小写不敏感——回答通常写
/// 「已生成 report.csv」而非完整路径。
///
/// 点名结果里常混有两类非交付物：生成脚本（模型爱补一行
/// 「生成脚本：build_deck.js」）与中间资料（回答末尾爱挂一节
/// 「## 配套文件」列大纲/文案/原始数据）。处理分两级：
/// 1. 按「提及行语境」过滤：提及所在行/紧邻标题带「配套|大纲|文案|草稿|
///    原始|中间|数据|参考|脚本」等词视为中间产物；带「交付|成品|最终|
///    结果|生成」视为交付物。两级都空时才退回全部点名。
/// 2. 语境过滤后剩余的再剔除非脚本；被点名的全是脚本（用户就是要脚本）
///    时才原样返回。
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
        let deliverables: Vec<String> = mentioned
            .iter()
            .filter(|p| is_mentioned_as_deliverable(p, answer))
            .cloned()
            .collect();
        let pool = if deliverables.is_empty() { &mentioned } else { &deliverables };
        let non_helper: Vec<String> = pool
            .iter()
            .filter(|p| !is_helper_source(p))
            .cloned()
            .collect();
        let pool = if non_helper.is_empty() { pool } else { &non_helper };
        return pool.clone();
    }
    // 回退：只在「非脚本产物」里取最后生成的 1 个（最新交付物）。
    // 全是辅助脚本时（例如纯问答中用脚本抓数据、未交付任何文件）不发卡片，
    // 避免把 fetch_weather_now.py 这类中间脚本误当成交付物；
    // 用户明确要脚本时回答会点名脚本名，走上面的 mentioned 分支。
    let non_helper: Vec<&(usize, String)> = produced
        .iter()
        .filter(|(_, path)| !is_helper_source(path))
        .collect();
    let last = non_helper
        .into_iter()
        .max_by_key(|(seq, _)| *seq)
        .map(|(_, path)| path.clone());
    last.into_iter().collect()
}

/// 文件提及行的语境分类：该文件在回答里是按「交付物」还是「中间资料」
/// 提及的。
///
/// 找到文件名出现的每一处，取该行与向上最近的 Markdown 标题行合并成
/// 语境文本：命中「中间语境词」（配套|大纲|文案|草稿|原始|中间|脚本|
/// 参考|素材）的语境按中间产物论；余下语境命中「交付|成品|最终|结果|
/// 生成」或无关键词（中性提及，如「report.csv 已就绪」）都算交付语境。
/// 判定：一处中间语境都无 → 交付物；每处提及都落在中间语境 → 中间产物；
/// 两类语境混有时以交付语境为准（模型常在交付小节之后再补一节配套清单）。
fn is_mentioned_as_deliverable(path: &str, answer: &str) -> bool {
    let name = std::path::Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if name.is_empty() {
        return true;
    }
    const AUX_WORDS: [&str; 9] = [
        "配套", "大纲", "文案", "草稿", "原始", "中间", "脚本", "参考", "素材",
    ];
    const DELIVER_WORDS: [&str; 5] = ["交付", "成品", "最终", "结果", "生成"];
    let mut saw_aux = false;
    let mut saw_other = false;
    for ctx in mention_contexts(answer, &name) {
        let ctx_lower = ctx.to_lowercase();
        if AUX_WORDS.iter().any(|w| ctx_lower.contains(w)) {
            saw_aux = true;
            continue;
        }
        saw_other = true;
        if DELIVER_WORDS.iter().any(|w| ctx_lower.contains(w)) {
            return true;
        }
    }
    // 交付/中性语境存在 → 交付物（混合时以交付语境为准）；
    // 每处提及都落在中间语境 → 排除；无任何可判语境 → 保守展示。
    saw_other || !saw_aux
}

/// 收集 `name` 在 `answer` 中每处提及的语境：提及行 + 向上最近的
/// Markdown 标题行（`#` 开头），拼接为一段语境文本。
fn mention_contexts(answer: &str, name_lower: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut last_heading: Option<String> = None;
    for line in answer.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            last_heading = Some(trimmed.to_string());
        }
        if trimmed.to_lowercase().contains(name_lower) {
            let mut ctx = String::new();
            if let Some(h) = &last_heading {
                ctx.push_str(h);
                ctx.push('\n');
            }
            ctx.push_str(trimmed);
            out.push(ctx);
        }
    }
    out
}

/// 把候选路径限制在任务工作区内：规范化后必须位于 workspace 且是真实文件。
///
/// 注意：Rust 的 `Path::join` 遇到绝对路径会直接返回该绝对路径，旧实现因此
/// 放行了 `/Users/.../generate_xxx.py` 这类工作区外路径，导致文件卡片指向
/// 辅助脚本而非真正产物。这里先用 canonicalize 做包含性校验，再返回原始路径
/// 形式（与 scan_new_files 一致，保证 reported_files 去重稳定）。
fn resolve_in_workspace(ws: &std::path::Path, candidate: &std::path::Path) -> Option<String> {
    let root = ws.canonicalize().ok()?;
    let full = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        ws.join(candidate)
    };
    let real = full.canonicalize().ok()?;
    if !real.starts_with(&root) || !real.is_file() {
        return None;
    }
    Some(full.to_string_lossy().into_owned())
}

/// 从 write_file 的 tool_result 文本提取落盘文件的**工作区内绝对路径**。
///
/// deepagents 成功回包形如 `Updated file <路径>`，路径可能是相对工作区的
/// （实测 `hello.txt`、`out/report.md`）也可能是工作区内的绝对路径。
/// 任何逃逸到工作区外的路径（桌面/HOME 根目录/.. 穿越）一律忽略，
/// 由 Python 侧工作区写约束阻止其产生。
fn extract_written_path(result: &str, workspace: &str) -> Option<String> {
    let ws = std::path::Path::new(workspace);
    for token in result.split(|c: char| {
        c.is_whitespace() || c == '`' || c == '"' || c == '\''
    }) {
        let t = token.trim_end_matches(|c: char| {
            c == ',' || c == ')' || c == '：' || c == ':'
        });
        if t.is_empty() {
            continue;
        }
        if let Some(found) = resolve_in_workspace(ws, std::path::Path::new(t)) {
            return Some(found);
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
    fn pick_final_files_mention_drops_helper_script() {
        // 回归：回答在交付物下补「生成脚本：build_deck.js」→ 脚本不算交付物。
        let produced = vec![
            (1, "/ws/task-4/build_deck.js".to_string()),
            (2, "/ws/task-4/财经热点速递.pptx".to_string()),
        ];
        let got = pick_final_files(
            &produced,
            "交付文件：task-4/财经热点速递.pptx\n生成脚本：task-4/build_deck.js",
        );
        assert_eq!(got, vec!["/ws/task-4/财经热点速递.pptx".to_string()]);

        // 被点名的全是脚本（用户就是要脚本）→ 原样保留。
        let produced = vec![
            (1, "/ws/build_deck.js".to_string()),
            (2, "/ws/helper.py".to_string()),
        ];
        let got = pick_final_files(
            &produced,
            "脚本已写好：build_deck.js 与 helper.py",
        );
        assert_eq!(
            got,
            vec!["/ws/build_deck.js".to_string(), "/ws/helper.py".to_string()]
        );

        // 点名只提到脚本、非脚本未被点名 → 也保留脚本（点名优先于回退推断）。
        let produced = vec![
            (1, "/ws/build_deck.js".to_string()),
            (2, "/ws/deck.pptx".to_string()),
        ];
        let got = pick_final_files(&produced, "脚本在 build_deck.js");
        assert_eq!(got, vec!["/ws/build_deck.js".to_string()]);
    }

    #[test]
    fn pick_final_files_drops_auxiliary_section_mentions() {
        // 回归（task-3 实况）：交付小节点名 pptx，回答末尾「## 配套文件」
        // 小节再列大纲/文案/天气数据 → 只有 pptx 算交付物。
        let produced = vec![
            (1, "/ws/task-3/ppt_outline.md".to_string()),
            (2, "/ws/task-3/ppt_copy.md".to_string()),
            (3, "/ws/task-3/beijing_today_weather.md".to_string()),
            (4, "/ws/task-3/beijing_weather.json".to_string()),
            (5, "/ws/task-3/北京今日天气.pptx".to_string()),
        ];
        let answer = "\
# 今日天气 PPT 交付总结

**交付文件**：`/ws/task-3/北京今日天气.pptx`（7 页）

## 配套文件

- **PPT 成品**：`北京今日天气.pptx`
- **大纲**：`ppt_outline.md`（含附表）
- **文案**：`ppt_copy.md`
- **天气数据**：`beijing_today_weather.md`（结构化）/ `beijing_weather.json`（原始）";
        let got = pick_final_files(&produced, answer);
        assert_eq!(got, vec!["/ws/task-3/北京今日天气.pptx".to_string()]);

        // 无小节标题、仅在正文中性提及 → 保守展示（不误杀真交付物）。
        let produced = vec![(1, "/ws/report.csv".to_string())];
        let got = pick_final_files(&produced, "report.csv 已就绪，请查收。");
        assert_eq!(got, vec!["/ws/report.csv".to_string()]);

        // 同一文件既在交付小节又在配套小节出现 → 以交付语境为准，保留。
        let produced = vec![(1, "/ws/deck.pptx".to_string())];
        let answer = "**交付文件**：`deck.pptx`\n\n## 配套文件\n\n- 成品：`deck.pptx`";
        let got = pick_final_files(&produced, answer);
        assert_eq!(got, vec!["/ws/deck.pptx".to_string()]);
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
    fn extract_written_path_rejects_outside_workspace() {
        let tmp = std::env::temp_dir().join(format!("oc-wp-outside-{}", std::process::id()));
        let ws = tmp.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let outside = tmp.join("generate_report.py");
        std::fs::write(&outside, b"x").unwrap();

        // Path::join 遇绝对路径会丢弃 workspace 前缀，回归测试确保不再放行
        assert_eq!(
            extract_written_path(
                &format!("Updated file {}", outside.display()),
                ws.to_str().unwrap()
            ),
            None
        );
        // .. 穿越同样拒绝
        assert_eq!(
            extract_written_path("Updated file ../generate_report.py", ws.to_str().unwrap()),
            None
        );
        // 工作区内文件仍正常识别
        let inside = ws.join("report.docx");
        std::fs::write(&inside, b"y").unwrap();
        assert_eq!(
            extract_written_path(
                &format!("Updated file {}", inside.display()),
                ws.to_str().unwrap()
            )
            .as_deref(),
            Some(inside.to_str().unwrap())
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn pick_final_files_avoids_helper_script_in_fallback() {
        let produced = vec![
            (1, "/ws/gen_report.py".to_string()),
            (2, "/ws/report.docx".to_string()),
        ];
        // 回答未点名时：回退取非脚本产物，而非辅助脚本
        assert_eq!(
            pick_final_files(&produced, "已完成，请查看结果。"),
            vec!["/ws/report.docx".to_string()]
        );
        // 全是辅助脚本且回答未点名（回归：问「北京今天天气」只写了 fetch_weather_now.py）
        // → 纯问答无交付物，不发文件卡片。
        let scripts = vec![(1, "/ws/fetch_weather_now.py".to_string())];
        assert!(pick_final_files(&scripts, "今天北京最高 3℃，夜间 -6℃，无降水。").is_empty());
        // 用户明确要脚本且回答点名 → 走 mentioned 分支，仍展示卡片。
        let scripts = vec![(1, "/ws/tool.py".to_string())];
        assert_eq!(
            pick_final_files(&scripts, "脚本已写好：tool.py"),
            vec!["/ws/tool.py".to_string()]
        );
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
