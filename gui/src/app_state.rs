//! 应用状态：任务列表、页签、消息流；任务持久化经 Harness 常驻服务（IPC）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;

use anyhow::Context;
use opencopilet_agent::harness::storage_client::{self, TaskMessage};

/// 执行模式下拉选项：快速 / 自动 / 极致。
pub const EXECUTION_MODES: [(&str, &str, &str); 3] = [
    ("fast", "⚡ 快速", "跳过路由，直接执行"),
    ("auto", "🔄 自动", "由路由自动判断（默认）"),
    ("extreme", "🔬 极致", "跳过路由，进入规划"),
];

/// 规范化执行模式（非法值回落 auto）。
pub fn normalize_execution_mode(mode: &str) -> String {
    if EXECUTION_MODES.iter().any(|(id, _, _)| *id == mode) {
        mode.to_string()
    } else {
        "auto".to_string()
    }
}

/// 执行模式显示名（如「⚡ 快速」）。
pub fn execution_mode_label(mode: &str) -> &'static str {
    EXECUTION_MODES
        .iter()
        .find(|(id, _, _)| *id == mode)
        .map(|(_, label, _)| *label)
        .unwrap_or("🔄 自动")
}

/// 页签类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppTab {
    Agent,
    Cli,
}

/// 一条对话消息。
#[derive(Debug, Clone)]
pub enum ChatMessage {
    User(String),
    Assistant(String),
    Info(String),
    /// agent 生成的文件卡片（展示层不显示文字版标记行）。
    FileCard(ChatFileCard),
}

/// 一张文件卡片：agent 本轮在工作区生成的文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatFileCard {
    /// 文件名（不含路径）。
    pub name: String,
    /// 工作区内绝对路径（点击打开用）。
    pub path: String,
}

/// assistant 回答里的文件持久化标记行：`[文件: <绝对路径>]`。
///
/// run_turn 把它附在回答尾部随 checkpointer 落库；历史回放时解析成
/// FileCard 卡片（标记行本身不作为文字展示）。前缀刻意用中文方括号
/// 全角无关的 ASCII 形式，便于可靠解析。
pub const FILE_MARK_PREFIX: &str = "[文件: ";

/// 从回答文本拆出文件标记行：返回 (剥离标记后的正文, 文件路径列表)。
pub fn split_file_marks(content: &str) -> (String, Vec<String>) {
    let mut body = String::new();
    let mut paths = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(FILE_MARK_PREFIX) {
            if let Some(path) = rest.strip_suffix(']') {
                let path = path.trim();
                if !path.is_empty() {
                    paths.push(path.to_string());
                    continue; // 标记行不进正文
                }
            }
        }
        body.push_str(line);
        body.push('\n');
    }
    // 去掉剥离标记后尾部多余的空行（标记行常独占尾部若干行）。
    while body.ends_with('\n') {
        body.pop();
    }
    (body, paths)
}

impl ChatMessage {
    /// 从服务端持久化消息重建。
    ///
    /// assistant 消息尾部若带文件标记行（`[文件: 路径]`），标记行剥离后
    /// 正文重建为 Assistant，标记重建为 FileCard（重启后卡片仍存在）。
    fn from_task_message(msg: &TaskMessage) -> Option<Vec<Self>> {
        match msg.role.as_str() {
            "user" => Some(vec![ChatMessage::User(msg.content.clone())]),
            "assistant" => {
                let (body, paths) = split_file_marks(&msg.content);
                let mut out = Vec::new();
                if !body.trim().is_empty() {
                    out.push(ChatMessage::Assistant(body));
                }
                out.extend(paths.into_iter().map(|path| {
                    let name = std::path::Path::new(&path)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.clone());
                    ChatMessage::FileCard(ChatFileCard { name, path })
                }));
                if out.is_empty() { None } else { Some(out) }
            }
            _ => None,
        }
    }
}

/// 扩展名 → 文件类型图标（emoji）。未知扩展名回退「📄」。
pub fn file_icon_for(name: &str) -> &'static str {
    let ext = name
        .rsplit('.')
        .next()
        .filter(|ext| !ext.is_empty() && ext.len() < name.len())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "pdf" => "📕",
        "doc" | "docx" | "rtf" | "odt" => "📘",
        "xls" | "xlsx" | "csv" | "tsv" => "📊",
        "ppt" | "pptx" | "key" => "📽",
        "md" | "markdown" | "txt" | "log" => "📝",
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "heic" => "🖼",
        "mp4" | "mov" | "avi" | "mkv" | "webm" => "🎬",
        "mp3" | "wav" | "aac" | "flac" | "m4a" => "🎵",
        "zip" | "tar" | "gz" | "bz2" | "7z" | "rar" | "tgz" => "🗜",
        "json" | "yaml" | "yml" | "toml" | "xml" | "html" | "css" => "🧾",
        "rs" | "py" | "js" | "ts" | "jsx" | "tsx" | "java" | "go" | "c" | "h" | "cpp"
        | "hpp" | "sh" | "rb" | "php" | "swift" | "kt" | "sql" => "📜",
        "ipynb" => "📒",
        "exe" | "app" | "dmg" | "msi" | "deb" | "rpm" => "⚙️",
        _ => "📄",
    }
}

/// 一个待发送的粘贴附件（已复制进工作区 inbox/）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    /// 工作区内绝对路径（inbox/ 下）。
    pub path: String,
    /// 展示用文件名（不含目录）。
    pub name: String,
    /// 字节数。
    pub size: u64,
}

impl Attachment {
    /// 人类可读大小（B / KB / MB）。
    pub fn size_label(&self) -> String {
        if self.size >= 1024 * 1024 {
            format!("{:.1} MB", self.size as f64 / (1024.0 * 1024.0))
        } else if self.size >= 1024 {
            format!("{:.1} KB", self.size as f64 / 1024.0)
        } else {
            format!("{} B", self.size)
        }
    }
}

/// 把源文件复制进工作区 inbox/ 目录；重名自动追加序号不覆盖。
///
/// 返回附件（路径 + 文件名 + 大小）；源文件缺失/不可读时报错。
pub fn copy_into_inbox(workspace_root: &str, source: &std::path::Path) -> anyhow::Result<Attachment> {
    let inbox = std::path::Path::new(workspace_root).join("inbox");
    std::fs::create_dir_all(&inbox).context("创建 inbox 目录失败")?;
    let name = source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .context("源路径缺少文件名")?;
    let data = std::fs::read(source).with_context(|| format!("读取源文件失败：{}", source.display()))?;
    // 重名加序号：report.csv → report-2.csv → report-3.csv（保留扩展名）。
    let stem = std::path::Path::new(&name)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.clone());
    let ext = std::path::Path::new(&name)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let mut target_name = name.clone();
    let mut n: u32 = 1;
    loop {
        if !inbox.join(&target_name).exists() {
            break;
        }
        n += 1;
        target_name = format!("{stem}-{n}{ext}");
        if n > 9999 {
            anyhow::bail!("inbox 内重名文件过多，无法分配新文件名");
        }
    }
    let target = inbox.join(&target_name);
    std::fs::write(&target, &data).with_context(|| format!("写入失败：{}", target.display()))?;
    Ok(Attachment {
        path: target.to_string_lossy().into_owned(),
        name: target_name,
        size: data.len() as u64,
    })
}

/// 组装带附件的用户消息正文：附件说明行 + 用户原文。
///
/// agent 按指引先用 read_file 读工作区文件，再按文字要求处理。
pub fn compose_message_with_attachments(text: &str, attachments: &[Attachment]) -> String {
    if attachments.is_empty() {
        return text.to_string();
    }
    let mut lines = Vec::new();
    for a in attachments {
        lines.push(format!(
            "- inbox/{}（{}）",
            a.name,
            a.size_label()
        ));
    }
    format!(
        "[附件]\n{}\n以上文件位于任务工作区，请先用 read_file 读取内容，再按以下要求处理：\n{}",
        lines.join("\n"),
        text
    )
}

/// 一条活动日志（Agent 操作流水，类似编码助手的实时操作日志）。
#[derive(Debug, Clone)]
pub struct ActivityEntry {
    /// 图标前缀（⚙ / ✓ / ✗ / ☰ / ↳）。
    pub icon: String,
    pub text: String,
}

/// 一个任务：独立 Agent 会话。
#[derive(Debug, Clone)]
pub struct AppTask {
    pub id: u64,
    pub title: String,
    pub tabs: Vec<AppTab>,
    pub active_tab: AppTab,
    pub messages: Vec<ChatMessage>,
    /// 输入框草稿。
    pub draft: String,
    /// CLI 页签输入草稿（每任务独立，切换任务不串）。
    pub cli_draft: String,
    /// 待发送的粘贴附件（已复制进工作区 inbox/；随消息发送后清空）。
    pub attachments: Vec<Attachment>,
    /// 任务绑定的模型名（None = 用配置第一个模型）。
    pub model_name: Option<String>,
    /// 任务执行模式（fast | auto | extreme）；每任务持久，按消息透传给编排器。
    pub execution_mode: String,
    /// Agent 是否正在执行（提问置位，done/error 复位）。
    pub running: bool,
    /// 排队等待并行名额（queued 事件置位，本轮首个其它事件清除）；
    /// 与 running 同时为 true 时侧栏任务行显示旋转等待图标。
    pub queued: bool,
    /// 当前轮次开始时刻（计算已持续秒数）。
    pub running_since: Option<std::time::Instant>,
    /// 本次轮次的活动流水（实时操作日志；done 后清空）。
    pub activity: Vec<ActivityEntry>,
}

impl AppTask {
    /// 追加一条活动日志（滚动窗口，最多保留 50 条）。
    pub fn push_activity(&mut self, icon: &str, text: String) {
        self.activity.push(ActivityEntry {
            icon: icon.to_string(),
            text,
        });
        if self.activity.len() > 50 {
            self.activity.remove(0);
        }
    }
}

/// 一个任务的 Agent 会话（后台线程；AppTask 可 Clone，会话单独存）。
#[derive(Debug)]
pub struct TaskAgent {
    pub session: crate::agent_session::AgentSession,
}

/// GUI 危险操作确认请求（从后台线程发往界面）。
#[derive(Debug)]
pub struct ConfirmRequest {
    pub summary: String,
    pub reply: std::sync::mpsc::Sender<ConfirmReply>,
}

/// 用户对确认请求的三种答复。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmReply {
    /// 仅放行本次工具调用。
    Allow,
    /// 拒绝本次。
    Deny,
    /// 放行本轮（当前对话请求）内的所有后续确认，回合结束自动失效。
    AllowAllThisTurn,
}

/// 全局应用状态。
pub struct AppState {
    pub tasks: Vec<AppTask>,
    pub active_task: Option<u64>,
    pub next_id: u64,
    /// 每任务的 Agent 后台会话（key = task id；不在 Debug 输出里）。
    pub task_agents: std::collections::HashMap<u64, TaskAgent>,
    /// 每任务的本轮取消标志（停止按钮置 true；run_turn 事件边界检查后结束）。
    pub cancel_flags: std::collections::HashMap<u64, Arc<AtomicBool>>,
    /// 各任务的最近一次模型/执行错误横幅（key = task id，value = 诊断文本）。
    /// 独立于消息流展示，避免被长对话的滚动位置或 Markdown 异步解析遮住；
    /// 按任务隔离——截图/渲染只取 active_task 的条目，删除任务时连带移除，
    /// 避免删任务后新建任务复用 id 又看到旧横幅。
    pub error_banner: std::collections::HashMap<u64, String>,
    /// 待展示的确认请求（Agent 危险操作；界面渲染按钮，点击后回传）。
    pub pending_confirm: Option<ConfirmRequest>,
    /// 确认请求接收端。
    pub pending_confirm_rx: Option<Receiver<ConfirmRequest>>,
    /// Agent 回答回传（后台线程 → UI）：(task_id, role, text)。
    /// 多任务会话共用一个多生产者通道，UI 按 task_id 路由到对应任务。
    pub agent_answers: Option<Receiver<crate::agent_session::AnswerEvent>>,
    /// 共享发送端：每个任务 spawn 会话时 clone 一份，绝不新建通道覆盖 rx，
    /// 否则先启动任务的事件（含 confirm_request / done / error）会全部丢失。
    pub answers_tx: Sender<crate::agent_session::AnswerEvent>,
    /// 共享确认请求发送端（与 answers_tx 同理）。
    pub confirms_tx: Sender<ConfirmRequest>,
    /// 每任务的 CLI PTY 会话（key = task id）。
    ///
    /// 每个任务一个伪终端：PTY 里跑 `opencopilet agent`，键盘输入直写 PTY，
    /// 输出经最小 ANSI 解析成字符网格。切任务不杀进程；删任务 / 关窗时 kill。
    pub cli_sessions: std::collections::HashMap<u64, crate::pty_terminal::PtySession>,
    /// 常驻服务降级横幅：服务不可用时显示（含重试动作提示）。
    pub service_error: Option<String>,
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppState")
            .field("tasks", &self.tasks)
            .field("active_task", &self.active_task)
            .field("next_id", &self.next_id)
            .field("service_error", &self.service_error.is_some())
            .finish_non_exhaustive()
    }
}

impl AppState {
    /// 空状态（测试用）：不打开数据库。
    pub fn new() -> Self {
        // 全局一对多生产者通道：所有任务的会话线程共享发送端，UI 只持一个
        // 接收端，按 (task_id, ...) 路由。绝不按任务新建通道并覆盖 rx。
        let (answers_tx, answers_rx) = std::sync::mpsc::channel();
        let (confirms_tx, confirms_rx) = std::sync::mpsc::channel();
        Self {
            tasks: Vec::new(),
            active_task: None,
            next_id: 1,
            task_agents: Default::default(),
            cancel_flags: Default::default(),
            error_banner: Default::default(),
            pending_confirm: None,
            pending_confirm_rx: Some(confirms_rx),
            agent_answers: Some(answers_rx),
            answers_tx,
            confirms_tx,
            cli_sessions: Default::default(),
            service_error: None,
        }
    }

    /// 应用启动：经常驻服务恢复历史任务与消息。
    ///
    /// 服务不可用时降级为空态 + 横幅（service_error），不阻塞界面。
    pub fn open_with_history() -> Self {
        let mut state = Self::new();
        state.restore_history();
        state
    }

    /// 从常驻服务恢复任务与消息（服务不可用时记横幅并保持空态）。
    fn restore_history(&mut self) {
        let result = crate::agent_session::with_dispatch(|t| {
            let tasks = storage_client::task_list(t)?;
            let mut out = Vec::new();
            let mut failed: Vec<String> = Vec::new();
            for task in tasks {
                // 逐任务降级：单个任务消息读取失败只丢它自己的历史，
                // 不让整个任务列表归零（原先用 ? 会连坐清空所有任务）。
                match storage_client::task_messages(t, task.id) {
                    Ok(messages) => out.push((task, messages)),
                    Err(e) => {
                        failed.push(format!("任务 {}：{e:#}", task.id));
                        out.push((task, Vec::new()));
                    }
                }
            }
            if !failed.is_empty() {
                eprintln!("[harness] 部分任务历史读取失败：{}", failed.join("；"));
            }
            Ok(out)
        });
        match result {
            Ok(pairs) => {
                self.service_error = None;
                // 重建而非追加：retry_service 重连（如外部清空数据库后）必须
                // 与服务存储对齐，否则旧任务会残留在内存列表里。
                let mut restored = Vec::with_capacity(pairs.len());
                for (task, messages) in pairs {
                    let mut app_task = AppTask {
                        id: task.id,
                        title: task.title,
                        tabs: vec![AppTab::Agent, AppTab::Cli],
                        active_tab: AppTab::Agent,
                        messages: Vec::new(),
                        draft: String::new(),
                        cli_draft: String::new(),
                        attachments: Vec::new(),
                        model_name: task.model_name,
                        execution_mode: normalize_execution_mode(&task.execution_mode),
                        running: false,
                        queued: false,
                        running_since: None,
                        activity: Vec::new(),
                    };
                    for msg in &messages {
                        if let Some(msgs) = ChatMessage::from_task_message(msg) {
                            app_task.messages.extend(msgs);
                        }
                    }
                    restored.push(app_task);
                }
                if let Some(last) = restored.last().map(|t| t.id) {
                    self.active_task = Some(last);
                } else {
                    self.active_task = None;
                }
                self.next_id = restored.iter().map(|t| t.id).max().unwrap_or(0) + 1;
                self.tasks = restored;
                self.task_agents.clear();
                self.cancel_flags.clear();
                self.error_banner.clear();
                self.cli_sessions.clear();
            }
            Err(e) => {
                eprintln!("[harness] 常驻服务不可用：{e:#}");
                self.service_error = Some(format!("Agent 服务不可用：{e:#}"));
            }
        }
    }

    /// 重试连接常驻服务（横幅按钮）：成功则重新恢复任务列表。
    pub fn retry_service(&mut self) {
        self.restore_history();
    }

    /// 新建任务：内存建条目并经服务持久化（失败仅横幅提示，可继续用）。
    pub fn new_task(&mut self) {
        let title = format!("任务 {}", self.next_id);
        let created = crate::agent_session::with_dispatch(|t| {
            storage_client::task_create(t, &title, None)
        });
        match created {
            Ok(task) => {
                let id = task.id;
                let app_task = AppTask {
                    id,
                    title: task.title,
                    tabs: vec![AppTab::Agent, AppTab::Cli],
                    active_tab: AppTab::Agent,
                    messages: Vec::new(),
                    draft: String::new(),
                    cli_draft: String::new(),
                    attachments: Vec::new(),
                    model_name: task.model_name,
                    execution_mode: normalize_execution_mode(&task.execution_mode),
                    running: false,
                    queued: false,
                    running_since: None,
                    activity: Vec::new(),
                };
                self.tasks.push(app_task);
                self.active_task = Some(id);
                self.next_id = id + 1;
                self.service_error = None;
            }
            Err(e) => {
                // 服务不可用：保留内存态可用（id 继续本地递增），记横幅。
                eprintln!("[harness] 创建任务失败：{e:#}");
                self.service_error = Some(format!("Agent 服务不可用：{e:#}"));
                let id = self.next_id;
                self.next_id += 1;
                let app_task = AppTask {
                    id,
                    title: format!("任务 {id}"),
                    tabs: vec![AppTab::Agent, AppTab::Cli],
                    active_tab: AppTab::Agent,
                    messages: Vec::new(),
                    draft: String::new(),
                    cli_draft: String::new(),
                    attachments: Vec::new(),
                    model_name: None,
                    execution_mode: "auto".to_string(),
                    running: false,
                    queued: false,
                    running_since: None,
                    activity: Vec::new(),
                };
                self.tasks.push(app_task);
                self.active_task = Some(id);
            }
        }
    }

    /// 设置任务使用的模型（None = 回落配置第一个）；同步到服务存储。
    pub fn set_task_model(&mut self, id: u64, model_name: Option<String>) {
        if let Some(task) = self.tasks.iter_mut().find(|t| t.id == id) {
            task.model_name = model_name.clone();
        }
        let result = crate::agent_session::with_dispatch(|t| {
            storage_client::task_set_model(t, id, model_name.as_deref())
        });
        if let Err(e) = result {
            eprintln!("[harness] 保存任务模型失败：{e:#}");
        }
    }

    /// 设置任务执行模式（fast | auto | extreme）；同步到服务存储。
    ///
    /// 每任务持久，按消息透传；运行中切换仅对下一条消息生效，不重建会话。
    pub fn set_task_execution_mode(&mut self, id: u64, mode: &str) {
        let mode = normalize_execution_mode(mode);
        if let Some(task) = self.tasks.iter_mut().find(|t| t.id == id) {
            task.execution_mode = mode.clone();
        } else {
            return;
        }
        let result = crate::agent_session::with_dispatch(|t| {
            storage_client::task_set_mode(t, id, &mode)
        });
        if let Err(e) = result {
            eprintln!("[harness] 保存任务执行模式失败：{e:#}");
        }
    }

    /// 重命名任务标题（双击标题编辑后提交）；同步到服务存储。
    pub fn rename_task(&mut self, id: u64, title: String) {
        let title = title.trim().to_string();
        if title.is_empty() {
            return;
        }
        if let Some(task) = self.tasks.iter_mut().find(|t| t.id == id) {
            task.title = title.clone();
        }
        let result =
            crate::agent_session::with_dispatch(|t| storage_client::task_rename(t, id, &title));
        if let Err(e) = result {
            eprintln!("[harness] 保存任务标题失败：{e:#}");
        }
    }

    pub fn select_task(&mut self, id: u64) {
        self.active_task = Some(id);
    }

    /// 删除任务：内存状态、服务端存储与本地工作区目录一并移除。
    ///
    /// 删除的是当前任务时，选中切到相邻任务（无相邻则为空态）；
    /// 后台会话随 `task_agents` 条目 Drop 而结束；服务失败仅记日志。
    pub fn delete_task(&mut self, id: u64) {
        self.task_agents.remove(&id);
        if let Some(session) = self.cli_sessions.remove(&id) {
            session.kill();
        }
        self.error_banner.remove(&id);
        // 本地工作区目录（含 inbox 附件与 agent 产物）：先算路径再删任务，
        // 删完即使服务端失败也不再恢复。失败仅记日志，不阻塞任务删除。
        let workspace = self.workspace_root_for(id);
        if std::path::Path::new(&workspace).exists() {
            if let Err(e) = std::fs::remove_dir_all(&workspace) {
                eprintln!("[harness] 删除任务工作区 {workspace} 失败：{e:#}");
            }
        }
        if let Some(pos) = self.tasks.iter().position(|t| t.id == id) {
            self.tasks.remove(pos);
            // 删除的是当前选中：切到同位置的前一个（或新的第一个）。
            if self.active_task == Some(id) {
                self.active_task = self
                    .tasks
                    .get(pos.saturating_sub(1))
                    .or_else(|| self.tasks.first())
                    .map(|t| t.id);
            }
        }
        let result = crate::agent_session::with_dispatch(|t| {
            storage_client::task_delete(t, id)
        });
        if let Err(e) = result {
            eprintln!("[harness] 删除任务 {id} 失败：{e:#}");
        }
    }

    pub fn select_tab(&mut self, id: u64, tab: AppTab) {
        if let Some(t) = self.tasks.iter_mut().find(|t| t.id == id) {
            t.active_tab = tab;
        }
    }

    /// CLI 页签：取当前任务的 PTY 会话；没有则创建（启动交互式 shell）。
    ///
    /// PTY 进程在后台运行 `$SHELL -l`（缺省 `/bin/sh`）；键盘输入直接写入 PTY，
    /// 用户可在其中执行任意 shell 命令（含 `opencopilet agent` 等）。
    /// 默认工作目录与 GUI 可执行文件同目录。
    pub fn ensure_cli_session(&mut self, id: u64) -> bool {
        if self.cli_sessions.contains_key(&id) {
            return false;
        }
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
        let cwd = gui_bin_dir();
        let session = match crate::pty_terminal::PtySession::spawn(
            &shell,
            &["-l".to_string()],
            100,
            30,
            cwd.as_deref(),
        ) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[cli] 启动 PTY shell 会话失败：{e:#}");
                return false;
            }
        };
        self.cli_sessions.insert(id, session);
        true
    }

    /// 向当前任务的 PTY 写入键盘输入。
    pub fn write_cli_input(&mut self, data: &[u8]) {
        let Some(id) = self.active_task else { return };
        if let Some(session) = self.cli_sessions.get(&id) {
            session.write(data);
        }
    }

    /// 当前任务的 PTY 是否已退出。
    pub fn cli_exited(&self) -> bool {
        self.active_task
            .and_then(|id| self.cli_sessions.get(&id))
            .is_some_and(|s| s.exited())
    }

    /// 取当前任务终端第 `row` 行的可见文本（去尾部空格），供 Cmd/Ctrl+C 复制。
    pub fn cli_row_text(&self, row: usize) -> String {
        let Some(id) = self.active_task else { return String::new() };
        let Some(session) = self.cli_sessions.get(&id) else {
            return String::new();
        };
        let term = session.term.lock().unwrap();
        let Some(cells) = term.rows.get(row) else {
            return String::new();
        };
        let text: String = cells.iter().map(|c| c.ch).collect();
        text.trim_end().to_string()
    }

    /// 重启当前任务的 PTY（进程退出后按回车触发）。
    pub fn restart_cli_session(&mut self) {
        let Some(id) = self.active_task else { return };
        if let Some(old) = self.cli_sessions.remove(&id) {
            old.kill();
        }
        self.ensure_cli_session(id);
    }

    /// 清理全部 PTY（窗口关闭时调用）。
    #[allow(dead_code)]
    pub fn shutdown_cli_sessions(&mut self) {
        for (_, session) in self.cli_sessions.drain() {
            session.kill();
        }
    }
}

/// GUI 可执行文件所在目录（shell 终端的默认 cwd）。
///
/// 无法确定当前可执行路径时返回 None，让 PTY 沿用系统默认工作目录。
fn gui_bin_dir() -> Option<std::path::PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.to_path_buf()))
}

/// 解析 `opencopilet` 可执行文件路径。
///
/// 找法（按优先级）：
/// 1. 与 GUI 同目录的 `opencopilet`（cargo 把两个 bin 都放在 target/debug）；
/// 2. GUI 位于 `.../target/<profile>/deps` 或 `.../target/<profile>` 时，
///    探查 `target/<profile>/opencopilet`；
/// 3. PATH 上的 `opencopilet`（最后回落裸名，让 portable-pty 报错）。
///
/// CLI 页签改为纯 shell 后不再被生产路径调用，仅测试覆盖其定位逻辑，故保留。
#[allow(dead_code)]
fn cli_program_path() -> String {
    let is_exec = |p: &std::path::Path| p.is_file();

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidates = [
                dir.join("opencopilet"),
                dir.parent().map(|p| p.join("opencopilet")).unwrap_or_default(),
            ];
            for candidate in candidates {
                if is_exec(&candidate) {
                    return candidate.to_string_lossy().into_owned();
                }
            }
        }
    }
    "opencopilet".to_string()
}

impl AppState {

    /// Agent 页签发送：入队用户消息并转发给后台会话。
    ///
    /// 任务首次提问时启动会话线程；配置缺失时入 Info 消息提示。
    /// 用户消息的持久化由 Python 侧 checkpointer 在 chat 时落库（thread_id=task_id）。
    ///
    /// 发送一条草稿消息：写回任务消息流并投递给 Agent 会话。
    ///
    /// `pinned_skills`：斜杠命令解析出的点名 skill；空 Vec 表示普通消息。
    pub fn send_draft(&mut self, pinned_skills: Vec<String>) {
        let Some(id) = self.active_task else { return };
        // 附件随消息发送：正文 = 附件说明行 + 用户原文；发送后清空附件条。
        let (text, has_attachments) = {
            let Some(task) = self.tasks.iter_mut().find(|t| t.id == id) else { return };
            let text = task.draft.trim().to_string();
            if text.is_empty() && task.attachments.is_empty() {
                return;
            }
            let attachments = std::mem::take(&mut task.attachments);
            let text = compose_message_with_attachments(&text, &attachments);
            let has_attachments = !attachments.is_empty();
            task.draft.clear();
            task.messages.push(ChatMessage::User(text.clone()));
            (text, has_attachments)
        };
        let _ = has_attachments;

        // 新一轮开始：清掉上一轮的红色错误横幅。
        self.error_banner.remove(&id);
        // 会话不存在则启动；已存在但任务模型已切换则重建会话
        // （会话线程捕获 spawn 时的模型名，不重建会一直用旧模型）。
        let (current_model_name, execution_mode) = self
            .tasks
            .iter()
            .find(|t| t.id == id)
            .map(|t| (t.model_name.clone(), t.execution_mode.clone()))
            .unwrap_or((None, "auto".to_string()));
        let need_spawn = match self.task_agents.get(&id) {
            None => true,
            Some(agent) => agent.session.model_name() != current_model_name.as_deref(),
        };
        if need_spawn {
            // 模型切换时先丢弃旧会话线程，避免它继续持有旧模型。
            self.task_agents.remove(&id);
            // 克隆共享发送端：所有任务的会话线程写入同一个通道，UI 按
            // task_id 路由（不新建通道、不覆盖 agent_answers / pending_confirm_rx）。
            let answers_tx = self.answers_tx.clone();
            let confirms_tx = self.confirms_tx.clone();
            let model_name = current_model_name.clone();
            match crate::agent_session::AgentSession::spawn(
                answers_tx,
                confirms_tx,
                model_name.as_deref(),
                id,
            ) {
                Ok(session) => {
                    self.task_agents.insert(id, TaskAgent { session });
                    self.service_error = None;
                }
                Err(e) => {
                    let info = ChatMessage::Info(format!("会话启动失败：{e:#}"));
                    if let Some(task) = self.tasks.iter_mut().find(|t| t.id == id) {
                        task.messages.push(info);
                    }
                    self.service_error = Some(format!("{e:#}"));
                    return;
                }
            }
        }

        if let Some(agent) = self.task_agents.get(&id) {
            // 新一轮前重置本轮取消标志（同一任务上一次会话已结束）。
            let cancel = self
                .cancel_flags
                .entry(id)
                .or_insert_with(|| Arc::new(AtomicBool::new(false)));
            cancel.store(false, Ordering::Relaxed);
            if !agent
                .session
                .ask(text, pinned_skills, execution_mode, cancel.clone())
            {
                self.task_agents.remove(&id);
                let info = ChatMessage::Info("会话已断开".to_string());
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == id) {
                    task.messages.push(info);
                }
            } else if let Some(task) = self.tasks.iter_mut().find(|t| t.id == id) {
                // 已提交：进入运行态，活动日志开始记录本轮流水。
                task.running = true;
                task.running_since = Some(std::time::Instant::now());
                task.activity.clear();
            }
        }
    }

    /// 停止当前正在运行的 Agent 本轮（尽力中断）。
    ///
    /// 置取消标志后立即返回：按钮保持「停止」态，直到后台 run_turn 在事件
    /// 边界真正结束本轮、发回终止消息时才恢复为「发送」。
    pub fn stop_agent(&mut self, id: u64) {
        if let Some(cancel) = self.cancel_flags.get(&id) {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    /// 任务工作区根目录（与 agent_session::run_turn 的推导一致）。
    pub fn workspace_root_for(&self, task_id: u64) -> String {
        std::env::var("HOME")
            .map(|home| format!("{home}/OpenCopilet/workspace/task-{task_id}"))
            .unwrap_or_else(|_| {
                std::env::temp_dir()
                    .join(format!("task-{task_id}"))
                    .to_string_lossy()
                    .into_owned()
            })
    }

    /// 轮询 Agent 回答与确认请求（UI 每帧调用）。
    ///
    /// role："stream" = 正在生成的 assistant 消息（追加到最后一条同 role 消息，
    /// 无则新建）；"assistant" = 固化回答；"error" → Info；其余 → Info。
    pub fn poll_agent(&mut self) -> bool {
        let mut dirty = false;
        if let Some(rx) = &self.agent_answers {
            while let Ok((task_id, role, text)) = rx.try_recv() {
                // 按事件归属任务路由；任务可能已被删除，丢弃即可。
                let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) else {
                    continue;
                };
                if role == "error" {
                    // 错误横幅独立于消息流：直接展示在对话区顶部。
                    self.error_banner.insert(task_id, text.clone());
                }
                if role == "stream" {
                    // 流式 token：追加到最后一条 assistant 消息（无则新建）。
                    // 拿到名额后才会产生流式输出，顺带清除排队等待图标。
                    task.queued = false;
                    if matches!(task.messages.last(), Some(ChatMessage::Assistant(_))) {
                        if let Some(ChatMessage::Assistant(existing)) = task.messages.last_mut() {
                            existing.push_str(&text);
                        }
                    } else {
                        task.messages.push(ChatMessage::Assistant(text));
                    }
                    dirty = true;
                    continue;
                }
                if role == "queued" {
                    // 排队等并行名额：只置侧栏等待图标，不进聊天流与活动日志。
                    // 置 dirty 驱动重绘（图标出现）；清除侧发生在其它事件的
                    // dirty 路径上，无需单独通知。
                    if !task.queued {
                        task.queued = true;
                        dirty = true;
                    }
                    continue;
                }
                // 本轮拿到名额后的首个事件（开始执行/流式/终态）意味着不再排队。
                task.queued = false;
                if role == "file" {
                    // agent 生成文件：追加文件卡片（点选打开；不持久化）。
                    let path = std::path::PathBuf::from(&text);
                    task.messages.push(ChatMessage::FileCard(ChatFileCard {
                        name: path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| text.clone()),
                        path: text,
                    }));
                    dirty = true;
                    continue;
                }
                // 过程事件（info）同步进活动日志；assistant/error 终结本轮。
                if role == "info" {
                    let icon = if text.starts_with('⚙') {
                        "⚙"
                    } else if text.starts_with('✓') {
                        "✓"
                    } else if text.starts_with('✗') {
                        "✗"
                    } else if text.starts_with("清单") {
                        "☰"
                    } else if text.starts_with("↳") {
                        "↳"
                    } else {
                        "·"
                    };
                    task.push_activity(icon, text.clone());
                }
                let message = match role.as_str() {
                    "assistant" => {
                        // 实时固化回答同样带文件标记行（[文件: 路径]）：
                        // 剥离后只显示正文；卡片由紧随其后的 file 事件渲染。
                        let (body, _) = split_file_marks(&text);
                        if body.trim().is_empty() {
                            // 回答正文为空（只有标记）：不推送空消息。
                            if matches!(role.as_str(), "assistant" | "error") {
                                task.running = false;
                                task.running_since = None;
                                task.activity.clear();
                            }
                            continue;
                        }
                        ChatMessage::Assistant(body)
                    }
                    "error" => ChatMessage::Info(format!("错误：{text}")),
                    _ => ChatMessage::Info(text),
                };
                if matches!(role.as_str(), "assistant" | "error") {
                    if role == "assistant" {
                        // 固化前移除本轮流式半成品：从尾部回溯（可跳过 Info
                        // 过程行，不越过 User 边界），只删最近一条 Assistant。
                        // 只看最后一条会在「半成品 + Info 行」形态下漏删，
                        // 导致同一条回答显示两次。
                        if let Some(idx) = task.messages.iter().rposition(|m| {
                            matches!(m, ChatMessage::Assistant(_))
                        }) {
                            let only_info_after = task.messages[idx + 1..]
                                .iter()
                                .all(|m| matches!(m, ChatMessage::Info(_)));
                            if only_info_after {
                                task.messages.remove(idx);
                            }
                        }
                    }
                    // 运行态结束、活动流水清空。
                    task.running = false;
                    task.running_since = None;
                    task.activity.clear();
                }
                // 持久化由 Python 侧 checkpointer 承载；Info 只进内存。
                task.messages.push(message);
                dirty = true;
            }
        }
        if self.pending_confirm.is_none() {
            if let Some(rx) = &self.pending_confirm_rx {
                if let Ok(req) = rx.try_recv() {
                    self.pending_confirm = Some(req);
                    dirty = true;
                }
            }
        }
        dirty
    }

    /// 回应当前确认请求（allow = 允许执行；always = 本轮全部放行）。
    pub fn answer_confirm(&mut self, allow: bool) {
        self.reply_confirm(if allow {
            ConfirmReply::Allow
        } else {
            ConfirmReply::Deny
        });
    }

    /// 「本次操作始终允许」：放行本轮内所有后续确认。
    pub fn answer_confirm_always(&mut self) {
        self.reply_confirm(ConfirmReply::AllowAllThisTurn);
    }

    fn reply_confirm(&mut self, reply: ConfirmReply) {
        if let Some(req) = self.pending_confirm.take() {
            let _ = req.reply.send(reply);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// HOME 环境变量是进程级全局，改 HOME 的测试必须互斥执行。
    pub(crate) static HOME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// 测试准备：隔离 HOME + 禁用 Harness 服务（不起 Python 子进程）。
    /// 返回 HOME 临时目录供清理。
    fn isolate() -> std::path::PathBuf {
        let home = std::env::temp_dir().join(format!(
            "opencopilet-gui-test-home-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        unsafe { std::env::set_var("HOME", &home) };
        unsafe { std::env::set_var("OPENCOPILET_NO_HARNESS", "1") };
        home
    }

    #[test]
    fn new_task_assigns_ids_and_selects() {
        let _guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = isolate();
        let mut s = AppState::new();
        s.new_task();
        s.new_task();
        assert_eq!(s.tasks.len(), 2);
        assert_eq!(s.active_task, Some(2));
        assert_eq!(s.tasks[0].id, 1);
        assert_eq!(s.tasks[1].id, 2);
        // 服务禁用：内存态仍可用，横幅有降级提示。
        assert!(s.service_error.is_some());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn select_task_and_tab() {
        let _guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = isolate();
        let mut s = AppState::new();
        s.new_task();
        s.new_task();
        s.select_task(1);
        assert_eq!(s.active_task, Some(1));
        s.select_tab(1, AppTab::Cli);
        assert_eq!(s.tasks[0].active_tab, AppTab::Cli);
        // 页签跟随任务
        assert_eq!(s.tasks[1].active_tab, AppTab::Agent);
        let _ = std::fs::remove_dir_all(&home);
    }

    /// 回归：Agent 与 CLI 草稿按任务独立存储，切换活动任务不互相污染。
    #[test]
    fn drafts_are_per_task() {
        let _guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = isolate();
        let mut s = AppState::new();
        s.new_task();
        s.new_task();
        s.select_task(1);
        s.tasks[0].draft = "给任务 1 的话".into();
        s.tasks[0].cli_draft = "model list".into();
        s.select_task(2);
        // 切到任务 2 后，其草稿应为空，而不是带上任务 1 的文字。
        assert_eq!(s.tasks[1].draft, "");
        assert_eq!(s.tasks[1].cli_draft, "");
        // 切回任务 1，草稿仍在原任务上。
        s.select_task(1);
        assert_eq!(s.tasks[0].draft, "给任务 1 的话");
        assert_eq!(s.tasks[0].cli_draft, "model list");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn set_task_model_updates_selection() {
        let _guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = isolate();
        let mut s = AppState::new();
        s.new_task();
        assert_eq!(s.tasks[0].model_name, None);
        s.set_task_model(1, Some("m2".into()));
        assert_eq!(s.tasks[0].model_name.as_deref(), Some("m2"));
        // 回默认：None = 使用配置第一个模型。
        s.set_task_model(1, None);
        assert_eq!(s.tasks[0].model_name, None);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn set_task_execution_mode_updates_selection_and_normalizes() {
        assert_eq!(normalize_execution_mode("fast"), "fast");
        assert_eq!(normalize_execution_mode("extreme"), "extreme");
        assert_eq!(normalize_execution_mode("bogus"), "auto");
        assert_eq!(execution_mode_label("fast"), "⚡ 快速");
        assert_eq!(execution_mode_label("auto"), "🔄 自动");
        assert_eq!(execution_mode_label("extreme"), "🔬 极致");

        let _guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = isolate();
        let mut s = AppState::new();
        s.new_task();
        assert_eq!(s.tasks[0].execution_mode, "auto");
        s.set_task_execution_mode(1, "extreme");
        assert_eq!(s.tasks[0].execution_mode, "extreme");
        s.set_task_execution_mode(1, "invalid");
        assert_eq!(s.tasks[0].execution_mode, "auto");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn send_draft_pushes_user_message_and_clears() {
        let _guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = isolate();
        let mut s = AppState::new();
        s.new_task();
        s.tasks[0].draft = "你好".into();
        s.send_draft(Vec::new());
        assert_eq!(s.tasks[0].draft, "");
        assert!(matches!(s.tasks[0].messages[0], ChatMessage::User(ref t) if t == "你好"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn send_draft_ignores_blank() {
        let _guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = isolate();
        let mut s = AppState::new();
        s.new_task();
        s.tasks[0].draft = "   ".into();
        s.send_draft(Vec::new());
        assert!(s.tasks[0].messages.is_empty());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn cli_program_path_prefers_sibling_binary() {
        // cargo test 的 current_exe 在 target/debug/deps/，同目录不会有
        // opencopilet；应继续探查上一级 target/debug/opencopilet。
        let p = super::cli_program_path();
        assert!(!p.is_empty());
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let sibling = dir.join("opencopilet");
                let parent_sibling = dir
                    .parent()
                    .map(|d| d.join("opencopilet"))
                    .unwrap_or_default();
                if sibling.is_file() {
                    assert_eq!(p, sibling.to_string_lossy());
                } else if parent_sibling.is_file() {
                    assert_eq!(p, parent_sibling.to_string_lossy());
                } else {
                    assert_eq!(p, "opencopilet");
                }
            }
        }
    }

    #[test]
    fn cli_pty_session_exits_and_can_restart() {
        let _guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = isolate();

        let mut s = AppState::new();
        s.new_task();
        // ensure_cli_session 创建 PTY；spawn 失败时返回 false（无 opencopilet 可执行文件）。
        let created = s.ensure_cli_session(1);
        if created {
            // 等待会话建立后写入 Ctrl-D 退出 REPL（agent 子命令未配置模型会直接退出）。
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !s.cli_sessions.get(&1).is_some_and(|sess| sess.exited()) {
                if std::time::Instant::now() > deadline {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            if s.cli_sessions.get(&1).is_some_and(|sess| sess.exited()) {
                s.restart_cli_session();
                assert!(s.cli_sessions.contains_key(&1));
            }
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn poll_agent_dedupes_streaming_draft_with_info_in_between() {
        let _guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _home = isolate();
        let mut s = AppState::new();
        s.new_task();
        s.active_task = Some(1);

        let (tx, rx) = std::sync::mpsc::channel();
        // 复现真实序列：流式半成品 → Info 过程行（回答被塞进 plan_progress
        // 的历史形态）→ done 固化。半成品应被移除，只留固化的一条。
        tx.send((1, "stream".to_string(), "你好！我是助手".to_string())).unwrap();
        tx.send((1, "info".to_string(), "✓ 子任务 main 完成：你好！我是助手".to_string())).unwrap();
        tx.send((1, "assistant".to_string(), "你好！我是助手".to_string())).unwrap();
        s.agent_answers = Some(rx);
        s.poll_agent();
        s.poll_agent();
        s.poll_agent();

        let assistant_count = s.tasks[0]
            .messages
            .iter()
            .filter(|m| matches!(m, ChatMessage::Assistant(t) if t == "你好！我是助手"))
            .count();
        assert_eq!(assistant_count, 1, "回答只应显示一次：{:#?}", s.tasks[0].messages);
        // Info 行保留（过程记录），User 边界之前的内容不受影响。
        assert!(s.tasks[0].messages.iter().any(
            |m| matches!(m, ChatMessage::Info(t) if t.contains("子任务 main 完成"))
        ));
    }

    #[test]
    fn poll_agent_appends_answers_and_confirm() {
        let _guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _home = isolate();
        let mut s = AppState::new();
        s.new_task();
        s.active_task = Some(1);

        // 模拟后台会话回传（载荷 = (task_id, role, text)）
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send((1, "assistant".to_string(), "回答内容".to_string()))
            .unwrap();
        tx.send((1, "error".to_string(), "出错了".to_string())).unwrap();
        s.agent_answers = Some(rx);
        assert!(s.poll_agent());
        assert!(matches!(
            s.tasks[0].messages[0],
            ChatMessage::Assistant(ref t) if t == "回答内容"
        ));
        assert!(matches!(
            s.tasks[0].messages[1],
            ChatMessage::Info(ref t) if t.contains("出错了")
        ));
        // 错误横幅与消息独立维护，按任务存，下一轮发送时清除。
        assert_eq!(s.error_banner.get(&1).map(String::as_str), Some("出错了"));

        // 确认请求：先收到 pending，再回传结果
        let (ctx, crx) = std::sync::mpsc::channel();
        let (rtx, rrx) = std::sync::mpsc::channel();
        ctx.send(ConfirmRequest {
            summary: "工具 dangerous，参数 {}".into(),
            reply: rtx.clone(),
        })
        .unwrap();
        s.pending_confirm_rx = Some(crx);
        assert!(s.poll_agent());
        assert!(s.pending_confirm.is_some());
        s.answer_confirm(true);
        assert!(s.pending_confirm.is_none());
        assert_eq!(rrx.recv().unwrap(), ConfirmReply::Allow);

        // 「本次始终允许」：回传 AllowAllThisTurn
        ctx.send(ConfirmRequest {
            summary: "execute: rm x".into(),
            reply: rtx.clone(),
        })
        .unwrap();
        assert!(s.poll_agent());
        assert!(s.pending_confirm.is_some());
        s.answer_confirm_always();
        assert!(s.pending_confirm.is_none());
        assert_eq!(rrx.recv().unwrap(), ConfirmReply::AllowAllThisTurn);

        // 无消息时 poll 返回 false
        assert!(!s.poll_agent());
    }

    /// 模型切换重建会话后，新会话的错误事件必须能到达 UI——
    /// 旧实现只在 agent_answers 为 None 时才接管新通道，导致重建后
    /// 新线程的 error/回答全部丢进无人接收的通道。
    #[test]
    fn session_rebuild_replaces_answer_channel() {
        let _guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _home = isolate();
        let mut s = AppState::new();
        s.new_task();
        s.active_task = Some(1);

        // 第一次会话的旧通道（已建但不再被消费）
        let (old_tx, old_rx) = std::sync::mpsc::channel::<(u64, String, String)>();
        s.agent_answers = Some(old_rx);

        // 模拟 pick_replaced 后：调用方应无条件替换 agent_answers。
        // 直接验证 replace 语义：写入新通道后 poll 能读到 error。
        let (new_tx, new_rx) = std::sync::mpsc::channel::<(u64, String, String)>();
        s.agent_answers = Some(new_rx);
        new_tx
            .send((1, "error".to_string(), "模型不可用".to_string()))
            .unwrap();
        assert!(s.poll_agent(), "新通道错误事件应被消费");
        assert!(matches!(
            s.tasks[0].messages.last(),
            Some(ChatMessage::Info(t)) if t.contains("模型不可用")
        ));
        // 旧通道的发送端已无接收者，不会污染 UI
        assert!(old_tx.send((1, "error".into(), "旧".into())).is_err());
    }

    /// 两个并行任务共享同一 answers_tx：先启动任务的事件绝不能被后启动
    /// 任务的会话覆盖通道而丢失（此前每 spawn 新建 channel 并覆盖 rx，
    /// 导致先启动的任务一直停在「思考中」且确认弹窗永不出现）。
    #[test]
    fn parallel_tasks_share_answer_channel() {
        let _guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _home = isolate();
        let mut s = AppState::new();
        s.new_task(); // id=1
        s.new_task(); // id=2

        // 模拟两个任务各自的会话线程：clone 共享发送端，互不覆盖接收端。
        let tx1 = s.answers_tx.clone();
        let tx2 = s.answers_tx.clone();
        tx1.send((1, "info".into(), "任务1 开始".into())).unwrap();
        tx2.send((2, "info".into(), "任务2 开始".into())).unwrap();
        tx1.send((1, "assistant".into(), "任务1 完成".into())).unwrap();
        tx2.send((2, "assistant".into(), "任务2 完成".into())).unwrap();

        assert!(s.poll_agent());
        assert!(s.tasks[0]
            .messages
            .iter()
            .any(|m| matches!(m, ChatMessage::Assistant(t) if t.contains("任务1 完成"))));
        assert!(s.tasks[1]
            .messages
            .iter()
            .any(|m| matches!(m, ChatMessage::Assistant(t) if t.contains("任务2 完成"))));
        assert!(!s.tasks[0].running);
        assert!(!s.tasks[1].running);
    }

    /// 排队事件驱动侧栏等待图标：queued 置位且不进消息流；
    /// 本轮首个其它事件（开始执行/终态/错误）清除排队态。
    #[test]
    fn poll_agent_queued_flag_drives_sidebar_wait_icon() {
        let _guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _home = isolate();
        let mut s = AppState::new();
        s.new_task(); // id=1

        s.tasks[0].running = true;
        let tx = s.answers_tx.clone();

        // queued 事件：置位排队态，不产生任何聊天消息。
        tx.send((1, "queued".into(), String::new())).unwrap();
        assert!(s.poll_agent());
        assert!(s.tasks[0].queued, "queued 事件应置位排队态");
        assert!(s.tasks[0].messages.is_empty(), "排队事件不得进消息流");
        assert!(s.tasks[0].activity.is_empty(), "排队事件不得进活动日志");

        // 拿到名额后的首个事件（▶ 开始执行 info）：清除排队态。
        tx.send((1, "info".into(), "▶ 开始执行".into())).unwrap();
        assert!(s.poll_agent());
        assert!(!s.tasks[0].queued, "首个非 queued 事件应清除排队态");
        assert!(s.tasks[0].running);

        // 下一轮流式 token 同样先清除排队态（覆盖重复排队的后续轮次）。
        s.tasks[0].queued = true;
        tx.send((1, "stream".into(), "部分回答".into())).unwrap();
        assert!(s.poll_agent());
        assert!(!s.tasks[0].queued);

        // 终态事件也清除排队态（排队中取消 → assistant 终止消息）。
        s.tasks[0].queued = true;
        tx.send((1, "assistant".into(), "⏹ 已停止（排队中取消）".into()))
            .unwrap();
        assert!(s.poll_agent());
        assert!(!s.tasks[0].queued);
        assert!(!s.tasks[0].running);
    }

    #[test]
    fn history_restores_from_service_or_degrades() {
        let _guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // 隔离 HOME + 禁用服务：恢复应降级为空态 + 横幅。
        let home = isolate();

        let mut restored = AppState::new();
        restored.restore_history();
        assert!(restored.tasks.is_empty());
        assert!(restored.service_error.is_some(), "服务禁用应记录降级横幅");

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn delete_task_clears_memory_state() {
        let _guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // 不依赖服务存储（with_service 失败仅记日志），只验证内存行为。
        // isolate() 必不可少：delete_task 会走 with_service，不隔离会在
        // 真实 HOME 下拉起真实 Python 服务污染进程级静态与 sessions.db。
        let home = isolate();
        let mut s = AppState::new();
        s.tasks.push(AppTask {
            id: 1,
            title: "任务 1".into(),
            tabs: vec![AppTab::Agent, AppTab::Cli],
            active_tab: AppTab::Agent,
            messages: Vec::new(),
            draft: String::new(),
            cli_draft: String::new(),
            attachments: Vec::new(),
            model_name: None,
            execution_mode: "auto".into(),
            running: false,
            queued: false,
            running_since: None,
            activity: Vec::new(),
        });
        s.tasks.push(AppTask {
            id: 2,
            title: "任务 2".into(),
            tabs: vec![AppTab::Agent, AppTab::Cli],
            active_tab: AppTab::Agent,
            messages: vec![ChatMessage::User("要删的".into())],
            draft: String::new(),
            cli_draft: String::new(),
            attachments: Vec::new(),
            model_name: None,
            execution_mode: "auto".into(),
            running: false,
            queued: false,
            running_since: None,
            activity: Vec::new(),
        });
        s.tasks.push(AppTask {
            id: 3,
            title: "任务 3".into(),
            tabs: vec![AppTab::Agent, AppTab::Cli],
            active_tab: AppTab::Agent,
            messages: Vec::new(),
            draft: String::new(),
            cli_draft: String::new(),
            attachments: Vec::new(),
            model_name: None,
            execution_mode: "auto".into(),
            running: false,
            queued: false,
            running_since: None,
            activity: Vec::new(),
        });
        s.next_id = 4;
        s.active_task = Some(2);

        // 删除任务 2：active 切到前一个（任务 1）。
        s.delete_task(2);
        assert_eq!(s.tasks.iter().map(|t| t.id).collect::<Vec<_>>(), vec![1, 3]);
        assert_eq!(s.active_task, Some(1));
        assert!(!s.cli_sessions.contains_key(&2));

        // 删除的是第一个且非当前：active 不变。
        s.active_task = Some(3);
        s.delete_task(1);
        assert_eq!(s.active_task, Some(3));

        // 删到最后一个：空态。
        s.delete_task(3);
        assert_eq!(s.tasks.len(), 0);
        assert_eq!(s.active_task, None);
        let _ = std::fs::remove_dir_all(&home);
    }

    /// 删除带错误横幅的任务后，横幅必须一并清除；新建任务不继承旧横幅。
    #[test]
    fn delete_task_clears_error_banner() {
        let _guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = isolate();
        let mut s = AppState::new();
        s.new_task();
        s.new_task();
        // 模拟后台会话给任务 2 上报模型错误。
        let (tx, rx) = std::sync::mpsc::channel::<(u64, String, String)>();
        tx.send((2, "error".to_string(), "模型不可用".to_string())).unwrap();
        s.agent_answers = Some(rx);
        assert!(s.poll_agent());
        assert!(s.error_banner.contains_key(&2));

        // 删除任务 2：横幅消失；新建任务（id 可能复用）也看不到旧横幅。
        s.delete_task(2);
        assert!(!s.error_banner.contains_key(&2));
        s.new_task();
        let new_id = s.active_task.unwrap();
        assert!(!s.error_banner.contains_key(&new_id));

        // 已删除任务的迟到 error 事件也不应写回横幅。
        tx.send((2, "error".to_string(), "迟到错误".to_string())).unwrap();
        let _ = s.poll_agent();
        assert!(!s.error_banner.contains_key(&2));

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn copy_into_inbox_renames_on_conflict() {
        let tmp = std::env::temp_dir().join(format!("oc-inbox-test-{}", std::process::id()));
        let ws = tmp.join("ws");
        let src_dir = tmp.join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let src = src_dir.join("report.csv");
        std::fs::write(&src, b"a,b\n1,2\n").unwrap();

        let a1 = copy_into_inbox(ws.to_str().unwrap(), &src).unwrap();
        assert_eq!(a1.name, "report.csv");
        assert_eq!(a1.size, 8);
        assert!(std::path::Path::new(&a1.path).is_file());
        assert!(a1.path.contains("inbox"));

        let a2 = copy_into_inbox(ws.to_str().unwrap(), &src).unwrap();
        assert_eq!(a2.name, "report-2.csv");
        let a3 = copy_into_inbox(ws.to_str().unwrap(), &src).unwrap();
        assert_eq!(a3.name, "report-3.csv");
        // 无扩展名文件也走序号
        let src2 = src_dir.join("README");
        std::fs::write(&src2, b"hi").unwrap();
        let b1 = copy_into_inbox(ws.to_str().unwrap(), &src2).unwrap();
        assert_eq!(b1.name, "README");
        let b2 = copy_into_inbox(ws.to_str().unwrap(), &src2).unwrap();
        assert_eq!(b2.name, "README-2");
        // 源缺失报错
        assert!(copy_into_inbox(ws.to_str().unwrap(), &src_dir.join("missing.txt")).is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn compose_message_with_attachments_formats_guidance() {
        let att = Attachment {
            path: "/ws/inbox/data.csv".into(),
            name: "data.csv".into(),
            size: 2048,
        };
        let out = compose_message_with_attachments("总结这个文件", &[att]);
        assert!(out.contains("[附件]"));
        assert!(out.contains("- inbox/data.csv（2.0 KB）"));
        assert!(out.contains("read_file"));
        assert!(out.contains("总结这个文件"));
        // 无附件时正文原样
        assert_eq!(compose_message_with_attachments("纯文字", &[]), "纯文字");
        // 空文字但有附件也不丢
        let out2 = compose_message_with_attachments("", &[Attachment {
            path: "/ws/inbox/a.txt".into(),
            name: "a.txt".into(),
            size: 10,
        }]);
        assert!(out2.contains("inbox/a.txt"));
    }

    #[test]
    fn file_icon_matches_extension() {
        assert_eq!(file_icon_for("a.pdf"), "📕");
        assert_eq!(file_icon_for("b.CSV"), "📊");
        assert_eq!(file_icon_for("c.md"), "📝");
        assert_eq!(file_icon_for("d.py"), "📜");
        assert_eq!(file_icon_for("e.zip"), "🗜");
        assert_eq!(file_icon_for("noext"), "📄");
        assert_eq!(file_icon_for("x.unknownext"), "📄");
    }

    #[test]
    fn poll_agent_file_event_pushes_card() {
        let _guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = isolate();
        let mut s = AppState::new();
        s.new_task();
        s.active_task = Some(1);
        let (tx, rx) = std::sync::mpsc::channel::<(u64, String, String)>();
        tx.send((
            1,
            "file".to_string(),
            "/tmp/ws/inbox/result.csv".to_string(),
        ))
        .unwrap();
        s.agent_answers = Some(rx);
        assert!(s.poll_agent());
        assert!(matches!(
            s.tasks[0].messages.last(),
            Some(ChatMessage::FileCard(card)) if card.name == "result.csv"
        ));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn split_file_marks_extracts_and_strips() {
        let content = "任务完成。\n\n结果如下：\n[文件: /ws/report.csv]\n[文件: /ws/summary.pdf]";
        let (body, paths) = split_file_marks(content);
        assert_eq!(body, "任务完成。\n\n结果如下：");
        assert_eq!(paths, vec!["/ws/report.csv", "/ws/summary.pdf"]);
        // 无标记 → 原文与空列表
        let (body, paths) = split_file_marks("普通回答");
        assert_eq!(body, "普通回答");
        assert!(paths.is_empty());
        // 畸形标记（无 ] 或空路径）不解析，原样保留
        let (body, _) = split_file_marks("[文件: /a.txt\n普通 [文件: ] 行");
        assert!(body.contains("[文件: /a.txt"));
    }

    #[test]
    fn from_task_message_rebuilds_file_cards_after_restart() {
        // 模拟 checkpointer 持久化的 assistant 消息（含标记行）
        let msg = TaskMessage {
            role: "assistant".to_string(),
            content: "已生成报告。\n[文件: /ws/report.csv]".to_string(),
        };
        let rebuilt = ChatMessage::from_task_message(&msg).unwrap();
        assert_eq!(rebuilt.len(), 2);
        assert!(matches!(&rebuilt[0], ChatMessage::Assistant(t) if t == "已生成报告。"));
        assert!(matches!(
            &rebuilt[1],
            ChatMessage::FileCard(c) if c.name == "report.csv" && c.path == "/ws/report.csv"
        ));
        // 纯文本消息行为不变
        let plain = TaskMessage { role: "assistant".into(), content: "你好".into() };
        let rebuilt = ChatMessage::from_task_message(&plain).unwrap();
        assert_eq!(rebuilt.len(), 1);
        // user 消息不解析标记
        let user = TaskMessage { role: "user".into(), content: "[文件: /x.csv]".into() };
        assert!(matches!(
            ChatMessage::from_task_message(&user).unwrap()[0],
            ChatMessage::User(_)
        ));
    }
}

