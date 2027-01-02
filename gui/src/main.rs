//! xharness GUI：基于 gpui 的桌面界面。
//!
//! 布局对齐 WorkBuddy 主界面：左侧「新建任务」+ 任务列表，中间页签
//! （Agent 对话 / CLI 终端）；设置走独立窗口。

mod agent_session;
mod app_state;
mod cli_tab;
mod pty_terminal;
mod settings_window;

use app_state::{
    ActivityEntry, AppTab, AppState, ChatMessage, EXECUTION_MODES, execution_mode_label,
};
use gpui::{
    Animation, AnimationExt, App, Bounds, Context, Entity, SharedString, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, rgb, size,
};
use gpui_component::input::{Input, InputContent, InputEvent, InputState, Textarea, TextareaState};

use gpui_component::{Theme, ThemeMode};
use gpui_platform::application;

/// 隐藏主窗口：调用 NSWindow `orderOut:` 让窗口从屏幕与最小化列表消失，
/// 进程继续运行，点 Dock/任务栏图标时由 `on_reopen` 重新显示。
/// 非 macOS 或取不到原生句柄时降级为 gpui 的 minimize_window。
fn hide_main_window(window: &Window) {
    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::NSView;
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};

        // gpui 的 AppKit 句柄指向 NSView，需经 [view window] 取到 NSWindow。
        if let Ok(handle) = <Window as HasWindowHandle>::window_handle(window) {
            if let RawWindowHandle::AppKit(appkit) = handle.as_raw() {
                let view = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
                if let Some(ns_window) = view.window() {
                    ns_window.orderOut(None);
                    return;
                }
            }
        }
    }
    window.minimize_window();
}

fn main() {
    // 旧版（opencopilet 命名）数据目录一次性迁移到新命名目录。
    xharness_common::config::migrate_legacy_data_dirs();
    // 注册 Lucide 图标资产源：Icon 按路径加载 icons/*.svg，不注册则画空白。
    // macOS 默认 QuitMode::Explicit：关闭最后一个窗口后进程仍存活，Dock 图标与运行点
    // 一直在。隐藏模式下关闭按钮被拦截（窗口从屏幕与最小化列表消失）；关闭模式下
    // 最后一个窗口关闭即退出应用。
    let app = application()
        .with_assets(gpui_kit_assets::Assets)
        .with_quit_mode(gpui::QuitMode::LastWindowClosed);
    // 隐藏窗口模式下点 Dock 图标：makeKeyAndOrderFront 重新显示并激活主窗口，
    // 避免「进程还在但点图标打不开窗口」。
    app.on_reopen(|cx| {
        cx.activate(true);
        for handle in cx.windows() {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
        }
    });
    app.run(|cx: &mut App| {
        // 组件库初始化：主题 / 输入引擎键位 / 弹层宿主。
        gpui_component::init(cx);
        Theme::change(ThemeMode::Dark, None, cx);

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1280.), px(820.)),
                cx,
            ))),
            // 原生标题栏：带窗口标题与 macOS 红绿灯（关闭/最小化/全屏）按钮。
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("xharness-harness".into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            ..Default::default()
        };
        cx.open_window(options, |window, cx| {
            cx.activate(true);
            // 拦截主窗口左上角关闭按钮：默认隐藏窗口（从屏幕消失、进程保留），
            // 配置 close_button_action = "close" 时才真正关闭；配合
            // QuitMode::LastWindowClosed，最后一个窗口关闭即退出应用。
            window.on_window_should_close(cx, |window, _cx| {
                let hides = xharness_common::config::load()
                    .map(|cfg| {
                        xharness_common::config::close_button_hides_window(
                            cfg.close_button_action.as_deref(),
                        )
                    })
                    .unwrap_or(true);
                if hides {
                    hide_main_window(window);
                    false
                } else {
                    true
                }
            });
            // 打开历史数据库并恢复上次的任务与对话；失败降级为内存运行。
            let state = cx.new(|_| AppState::open_with_history());
            // 输入框状态（gpui-component）：macOS 打字走 IME 管线，
            // 自制 on_key_down 收不到字符，必须用带 input-handler 的组件。
            let agent_input = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .submit_on_enter(true)
                    .placeholder("输入自然语言，Shift+回车换行，回车发送…")
            });
            let cli_input = cx.new(|cx| InputState::new(window, cx).placeholder("shell>"));
            let view = cx.new(|cx| MainWindow::new(state, agent_input, cli_input, window, cx));
            // Root 提供弹层宿主与 Tab 焦点导航，组件库要求的窗口根。
            cx.new(|cx| gpui_component::Root::new(view, window, cx))
        })
        .detach();
    });
}

/// 计算 CLI 捕获框内容 `prev -> value` 相对 PTY 的输入增量。
///
/// 公共前缀之后的差异：多出来的字符按字节追加；被删掉的字符每个补一个
/// DEL（0x7f）。这样回退/重输都是同一路径，不会重发整行或漏发。
fn pty_input_delta(prev: &str, value: &str) -> Vec<u8> {
    let common = prev
        .chars()
        .zip(value.chars())
        .take_while(|(a, b)| a == b)
        .count();
    let removed = prev.chars().count().saturating_sub(common);
    let added: String = value.chars().skip(common).collect();
    let mut bytes = vec![0x7f; removed];
    bytes.extend_from_slice(added.as_bytes());
    bytes
}

/// 轮询后台结果；有变化时请求重绘。
///
/// 由定时任务在「非渲染」路径调用：Render 内调用 `cx.notify()` 不会可靠地
/// 调度下一帧（gpui 把 notify 当 effect 处理并在 draw 结束时清空 effect 队列），
/// 一旦 running 变 false 动画帧源停止，消息已进 AppState 但界面仍停在旧帧。
fn flush_edits(this: &mut MainWindow, window: &mut Window, cx: &mut Context<MainWindow>) {
    let dirty = this.state.update(cx, |s, _cx| s.poll_agent());
    if dirty {
        window.refresh();
        cx.notify();
    }
}

/// 周期轮询后台结果（25ms）：消息/确认/活动日志到达即重绘。
///
/// 不依赖 gpui 的 `notify` 链路（实测 `cx.notify()` 后窗口可能不重绘：
/// 事件都进了 AppState 但界面仍停在旧帧）。轮询到新事件时直接
/// `window.refresh()` 强制窗口标脏并调度下一帧，保证界面必然刷新。
const POLL_INTERVAL_MS: u64 = 25;

fn spawn_agent_poller(_this: gpui::WeakEntity<MainWindow>, window: &Window, cx: &mut Context<MainWindow>) {
    cx.spawn_in(window, async move |weak, cx| {
        loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(POLL_INTERVAL_MS))
                .await;
            if weak
                .update_in(cx, |this, window, cx| flush_edits(this, window, cx))
                .is_err()
            {
                break; // 窗口已关闭
            }
        }
    })
    .detach();
}

/// 根组件：左栏 + 主区。
struct MainWindow {
    state: Entity<AppState>,
    /// Agent 对话输入框（gpui-component 多行状态，窗口生命周期内持久）。
    agent_input: Entity<TextareaState>,
    /// CLI 命令输入框。
    cli_input: Entity<InputState>,
    /// 当前展开行菜单的任务 id（None = 全部关闭）。
    task_menu_open: Option<u64>,
    /// 当前展开模型选择器的任务 id（None = 全部关闭）。
    model_menu_open: Option<u64>,
    /// 当前展开执行模式选择器的任务 id（None = 全部关闭）。
    mode_menu_open: Option<u64>,
    /// 当前展开「+ 添加文件」菜单的任务 id（None = 全部关闭）。
    add_file_menu_open: Option<u64>,
    /// 正在双击改名的任务 id（None = 无编辑态）。
    renaming_task: Option<u64>,
    /// 标题改名编辑框（进入编辑态时填入原标题，Enter 提交 / Esc 取消）。
    rename_input: Entity<InputState>,
    /// Agent 消息流滚动句柄（新消息时滚到底）。
    agent_scroll: gpui::ScrollHandle,
    /// CLI 输出区滚动句柄（新输出时滚到底）。
    cli_scroll: gpui::ScrollHandle,
    /// 上次渲染的消息条数（增长时触发滚动）。
    agent_last_len: usize,
    /// 上次渲染时最后一条消息的字符长度（流式追加时触发滚动）。
    agent_last_tail_len: usize,
    /// 上次渲染的输出行数（增长时触发滚动）。
    cli_last_len: usize,
    /// CLI 捕获框已同步到 PTY 的文本（用于计算增量：新增字节 / 退格 DEL）。
    cli_last_input: String,
    /// CLI 页签当前选中的终端行（点击选中，Cmd/Ctrl+C 复制该行；None = 未选中）。
    cli_selected_row: Option<usize>,
}

impl MainWindow {
    fn new(
        state: Entity<AppState>,
        agent_input: Entity<TextareaState>,
        cli_input: Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&state, |_, _, cx| cx.notify()).detach();
        // 输入框变化 → 写回 AppState 草稿；回车 → 发送/执行。
        cx.subscribe_in(&agent_input, window, |this, _, event: &InputEvent, window, cx| {
            match event {
                InputEvent::Change => this.sync_agent_draft(cx),
                InputEvent::PressEnter { .. } => this.submit_agent(window, cx),
                _ => {}
            }
        })
        .detach();
        cx.subscribe_in(&cli_input, window, |this, _, event: &InputEvent, window, cx| {
            match event {
                InputEvent::Change => this.sync_cli_draft(window, cx),
                InputEvent::PressEnter { .. } => this.submit_cli(window, cx),
                _ => {}
            }
        })
        .detach();
        // 标题改名框：回车提交改名并退出编辑态。
        let rename_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("输入新标题，回车确认")
        });
        cx.subscribe_in(
            &rename_input,
            window,
            |this, _, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.commit_rename(cx);
                }
            },
        )
        .detach();
        // 后台轮询：周期性消费 Agent/CLI 回传并触发重绘（非渲染路径）。
        let this = cx.weak_entity();
        spawn_agent_poller(this, window, cx);
        // 窗口刚打开时把历史对话滚到最底部：
        // 首帧中长消息的 Markdown 解析走后台任务，内容高度尚未到位，
        // 仅靠首帧一次 scroll_to_bottom 会停在半截；这里在解析通常完成的
        // 几个时间点补滚并请求重绘，确保打开即看到最新对话。
        let this = cx.weak_entity();
        window
            .spawn(cx, async move |cx| {
                for delay_ms in [80u64, 250, 700, 1500] {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(delay_ms))
                        .await;
                    if this
                        .update_in(cx, |this, _window, cx| {
                            this.agent_scroll.scroll_to_bottom();
                            cx.notify();
                        })
                        .is_err()
                    {
                        break; // 窗口已关闭
                    }
                }
            })
            .detach();
        Self {
            state,
            agent_input,
            cli_input,
            task_menu_open: None,
            model_menu_open: None,
            mode_menu_open: None,
            add_file_menu_open: None,
            renaming_task: None,
            rename_input,
            agent_scroll: gpui::ScrollHandle::new(),
            cli_scroll: gpui::ScrollHandle::new(),
            agent_last_len: 0,
            agent_last_tail_len: 0,
            cli_last_len: 0,
            cli_last_input: String::new(),
            cli_selected_row: None,
        }
    }

    /// 把 Agent 输入框当前值写回活动任务草稿。
    fn sync_agent_draft(&mut self, cx: &mut Context<Self>) {
        let value = self.agent_input.read(cx).value().to_string();
        self.state.update(cx, |s, _cx| {
            if let Some(task) = s
                .tasks
                .iter_mut()
                .find(|t| Some(t.id) == s.active_task)
            {
                task.draft = value;
            }
        });
    }

    /// CLI 输入框变化：把相对于已发送内容的增量写进当前任务的 PTY。
    ///
    /// 捕获框是窗口级单例的 IME/文本入口，内容不立即清空：新文本写入 PTY
    /// 后同时记下来；随后用户按退格时框内值缩短，这里比对差值补发 `0x7f`，
    /// 再同步记录。这样「输入—退格—重输」和直接键入走同一条增量路径，
    /// 不会重复发送或漏发。回车时先补发未同步的增量再发送 `\r`。
    fn sync_cli_draft(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let value = self.cli_input.read(cx).value().to_string();
        let prev = self.cli_last_input.clone();
        if value == prev {
            return;
        }
        let bytes = pty_input_delta(&prev, &value);
        if !bytes.is_empty() {
            self.state.update(cx, |s, _cx| s.write_cli_input(&bytes));
        }
        self.cli_last_input = value;
        cx.notify();
    }

    /// 切换活动任务：先把输入框当前值存回旧任务草稿，再切换并把新任务
    /// 草稿装回输入框。输入框实体是窗口级单例，不这样做会让上一个任务
    /// 的未发送文字出现在所有任务里（随后任何 Change 还会把它写进新任务）。
    fn switch_task(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let previous = self.state.read(cx).active_task;
        if previous == Some(id) {
            return;
        }
        self.sync_agent_draft(cx);
        self.state.update(cx, |s, _cx| s.select_task(id));
        self.load_active_drafts(window, cx);
        cx.notify();
    }

    /// 终端键盘按键转发：方向键 / Tab / Esc / Ctrl-C 等特殊键写 PTY 字节。
    ///
    /// `backspace` / `delete` 不在这里处理：交给输入框自身编辑（退格会改变
    /// 捕获框的 value，`sync_cli_draft` 比对差值后补发 DEL），避免同一删除
    /// 被发两遍（PTY 一次 + 输入框一次）导致文本错乱。
    fn handle_cli_key(&mut self, ev: &gpui::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        let ctrl = ev.keystroke.modifiers.control;
        // mac 上 Cmd、其他平台 Ctrl（Cmd/Ctrl+C 复制选中行）。
        // Ctrl+C 仍优先保留为 SIGINT 中断信号，不参与复制。
        let secondary = ev.keystroke.modifiers.secondary(cx);
        let bytes: Vec<u8> = match key {
            "escape" => b"\x1b".to_vec(),
            "tab" => b"\t".to_vec(),
            "up" => b"\x1b[A".to_vec(),
            "down" => b"\x1b[B".to_vec(),
            "right" => b"\x1b[C".to_vec(),
            "left" => b"\x1b[D".to_vec(),
            "home" => b"\x1b[H".to_vec(),
            "end" => b"\x1b[F".to_vec(),
            "pageup" => b"\x1b[5~".to_vec(),
            "pagedown" => b"\x1b[6~".to_vec(),
            "c" if ctrl => vec![0x03],
            "d" if ctrl => vec![0x04],
            "l" if ctrl => vec![0x0c],
            "c" if secondary => {
                self.copy_selected_cli_row(cx);
                return;
            }
            _ => {
                let _ = window;
                let _ = cx;
                return;
            }
        };
        self.state.update(cx, |s, _cx| s.write_cli_input(&bytes));
        cx.notify();
    }

    /// 把 CLI 页签当前选中的终端行写入系统剪贴板（Cmd/Ctrl+C）。
    fn copy_selected_cli_row(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.cli_selected_row else {
            return;
        };
        let text = self.state.read(cx).cli_row_text(row);
        if !text.is_empty() {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        }
    }

    /// 把活动任务的草稿装回两个输入框（切换/新建后调用）。
    fn load_active_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (agent_draft, cli_draft) = {
            let state = self.state.read(cx);
            let task = state
                .tasks
                .iter()
                .find(|t| Some(t.id) == state.active_task);
            (
                task.map(|t| t.draft.clone()).unwrap_or_default(),
                task.map(|t| t.cli_draft.clone()).unwrap_or_default(),
            )
        };
        self.agent_input.update(cx, |input, cx| {
            input.set_value(InputContent::new(agent_draft), window, cx);
        });
        let _ = cli_draft;
        self.cli_input.update(cx, |input, cx| {
            input.set_value(InputContent::new(""), window, cx);
        });
        // 捕获框清空后同步清零「已发送」记录：切换任务不应被当成删字符。
        self.cli_last_input.clear();
    }

    /// 进入标题编辑态：记录任务 id 并把原标题填入编辑框。
    fn start_rename(&mut self, id: u64, current: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.renaming_task = Some(id);
        self.rename_input.update(cx, |input, cx| {
            input.set_value(InputContent::new(current.to_string()), window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// 提交改名：写回 AppState（内存 + 服务端）并退出编辑态。
    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.renaming_task else { return };
        let title = self.rename_input.read(cx).value().to_string();
        self.state.update(cx, |s, _cx| s.rename_task(id, title));
        self.renaming_task = None;
        cx.notify();
    }

    /// 取消改名：丢弃编辑内容并退出编辑态。
    fn cancel_rename(&mut self, cx: &mut Context<Self>) {
        if self.renaming_task.take().is_some() {
            cx.notify();
        }
    }

    /// 回车发送 Agent 消息，并同步输入框与草稿。
    ///
    /// 支持斜杠命令：`/skill <指令>` 点名挂载指定 skill，剥离前缀后作为消息正文；
    /// 未命中 skill 时入 Info 提示且不发起 agent 调用。
    fn submit_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 先解析当前输入，决定正文与点名 skill。
        let raw = self.agent_input.read(cx).value().to_string();
        let known = crate::settings_window::scan_skills();
        let (body, pinned_skills) = match crate::settings_window::parse_slash_command(&raw, &known)
        {
            crate::settings_window::SlashCommand::Plain => (raw.clone(), Vec::new()),
            crate::settings_window::SlashCommand::Skill { body, skill } => {
                (body, vec![skill])
            }
            crate::settings_window::SlashCommand::NotFound { skill } => {
                // 未命中：提示且不发送（草稿保持原文，不清空）。
                let info = crate::app_state::ChatMessage::Info(format!("未找到 skill：{skill}"));
                self.state.update(cx, |s, _cx| {
                    if let Some(task) = s.tasks.iter_mut().find(|t| Some(t.id) == s.active_task) {
                        task.messages.push(info);
                    }
                });
                cx.notify();
                return;
            }
        };
        // 剥离后的正文写回草稿（命中 skill 时用户输入里已去掉 /skill 前缀）。
        if body != raw {
            self.state.update(cx, |s, _cx| {
                if let Some(task) = s.tasks.iter_mut().find(|t| Some(t.id) == s.active_task) {
                    task.draft = body.clone();
                }
            });
        }
        let sent = self.state.update(cx, |s, _cx| {
            s.send_draft(pinned_skills);
            true
        });
        let _ = sent;
        // send_draft 清空了草稿；输入框跟随清空（set_value 不触发 Change）。
        self.agent_input.update(cx, |input, cx| {
            input.set_value(InputContent::new(""), window, cx);
        });
        cx.notify();
    }

    /// 回车：向 PTY 发送 Enter；进程已退出时按回车重启会话。
    fn submit_cli(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let exited = self.state.read(cx).cli_exited();
        if exited {
            self.state.update(cx, |s, _cx| s.restart_cli_session());
            cx.notify();
            return;
        }
        self.sync_cli_draft(window, cx);
        self.state.update(cx, |s, _cx| s.write_cli_input(b"\r"));
        // 回车后清空捕获框与已发送记录：下一行从空白开始，避免与上一轮的
        // 文本前缀比较时误判为「删除一部分」。
        self.cli_input.update(cx, |input, cx| {
            input.set_value(InputContent::new(""), window, cx);
        });
        self.cli_last_input.clear();
        self.cli_input.update(cx, |input, cx| {
            input.set_value(InputContent::new(""), window, cx);
        });
        cx.notify();
    }
}

impl Render for MainWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = window;
        let state = self.state.read(cx);
        let active_id = state.active_task;
        let tasks = state.tasks.clone();
        let tabs = state
            .tasks
            .iter()
            .find(|t| Some(t.id) == active_id)
            .map(|t| t.tabs.clone())
            .unwrap_or_default();
        let active_tab = state
            .tasks
            .iter()
            .find(|t| Some(t.id) == active_id)
            .map(|t| t.active_tab)
            .unwrap_or(AppTab::Agent);
        // 右上角标题跟随活动任务名（新建/改名后同步），而非 id 拼的固定文案。
        let active_title = state
            .tasks
            .iter()
            .find(|t| Some(t.id) == active_id)
            .map(|t| t.title.clone());
        let service_error = state.service_error.clone();

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x1e1e28))
            .text_color(rgb(0xe0e0f0))
            .font_family("PingFang SC")
            // 应用标题栏：标识窗口用途
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .bg(rgb(0x14141d))
                    .border_b_1()
                    .border_color(rgb(0x2a2a3a))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(0x748ffc))
                            .font_family("Menlo")
                            .child("xharness_harness"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x666680))
                            .child("大模型 + MCP 工具助手"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(rgb(0x55556a))
                            .text_right()
                            .child(match active_title {
                                Some(title) => {
                                    format!("{title} — 对话或执行 CLI 命令")
                                }
                                None => "新建任务开始使用".to_string(),
                            }),
                    )
                    // 右上角设置按钮：打开独立设置窗口
                    .child(
                        div()
                            .id("open-settings")
                            .rounded_md()
                            .px_2()
                            .py_1()
                            .text_sm()
                            .text_color(rgb(0xa0a0b8))
                            .hover(|s| {
                                s.bg(rgb(0x24243a)).text_color(rgb(0xe0e0f0))
                            })
                            .child("⚙ 设置")
                            .on_click(cx.listener(
                                |_this, _ev, _window, cx| {
                                    // &mut Context<MainWindow> 可解引用为 &mut App。
                                    crate::settings_window::SettingsWindow::open(cx);
                                },
                            )),
                    ),
            )
            // 主体：左栏 + 主区
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    // 左侧栏
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .w(px(232.))
                            .h_full()
                            .bg(rgb(0x181822))
                            .border_r_1()
                            .border_color(rgb(0x2a2a3a))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .p_2()
                                    .gap_2()
                                    // 区域说明
                                    .child(
                                        div()
                                            .px_1()
                                            .text_xs()
                                            .text_color(rgb(0x55556a))
                                            .child("任务"),
                                    )
                                    // 新建任务按钮
                                    .child(
                                        div()
                                            .id("new-task")
                                            .rounded_md()
                                            .px_3()
                                            .py_2()
                                            .bg(rgb(0x3b5bdb))
                                            .hover(|s| s.bg(rgb(0x4c6ef5)))
                                            .text_sm()
                                            .text_color(rgb(0xffffff))
                                            .child("+ 新建任务")
                                            .on_click(cx.listener(
                                                |this, _ev, window, cx| {
                                                    // 先把当前输入存回旧任务，再新建（new_task 会切 active_task）。
                                                    this.sync_agent_draft(cx);
                                                    this.state
                                                        .update(cx, |s, _cx| s.new_task());
                                                    this.load_active_drafts(window, cx);
                                                    cx.notify();
                                                },
                                            )),
                                    ),
                            )
                            // 任务列表
                            .child(
                                div()
                                    .id("task-list")
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .px_2()
                                    .gap_1()
                                    .when(tasks.is_empty(), |list| {
                                        list.child(
                                            div()
                                                .px_1()
                                                .py_2()
                                                .text_xs()
                                                .text_color(rgb(0x55556a))
                                                .child("还没有任务，点上方按钮新建"),
                                        )
                                    })
                                    .children(tasks.iter().flat_map(|t| {
                                        let id = t.id;
        let selected = Some(t.id) == active_id;
        let menu_open = self.task_menu_open == Some(id);
        let renaming = self.renaming_task == Some(id);
        // 标题区：编辑态渲染输入框；普通态双击进入编辑、单击选中任务。
        // 两个分支都用 div 包一层，保证类型一致（gpui div 分支类型随内容变化）。
        let title_area = if renaming {
            div()
                .flex_1()
                .min_w_0()
                // Esc 取消编辑（拦截在容器层，输入框自身不处理 Esc）。
                .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, _window, cx| {
                    if ev.keystroke.key == "escape" {
                        this.cancel_rename(cx);
                    }
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&self.rename_input).text_sm()),
                )
        } else {
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .id(SharedString::from(format!("task-title-{id}")))
                        .child(t.title.clone())
                        .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, window, cx| {
                            // 双击进入改名编辑态；双击的第一次 up 也会冒泡到这里，
                            // click_count>=2 的两次事件都直接进编辑，不影响选中。
                            if ev.click_count() >= 2 {
                                let title = this
                                    .state
                                    .read(cx)
                                    .tasks
                                    .iter()
                                    .find(|t| t.id == id)
                                    .map(|t| t.title.clone())
                                    .unwrap_or_default();
                                this.start_rename(id, &title, window, cx);
                            }
                        })),
                )
        };
        // 任务行：标题 + 右侧 ⋯ 按钮
        let row = div()
            .id(SharedString::from(format!("task-{id}")))
            .flex()
            .items_center()
            .gap_1()
            .px_3()
            .py_2()
            .text_sm()
            .rounded_md()
            .when(selected, |s| {
                s.bg(rgb(0x2c2c44)).text_color(rgb(0xffffff))
            })
            .when(!selected, |s| {
                s.hover(|h| {
                    h.bg(rgb(0x24243a)).text_color(rgb(0xe0e0f0))
                })
            })
            // 点其他行时顺带关闭已开的菜单
            .on_click(cx.listener(move |this, ev, window, cx| {
                // 双击改名时不要把双击当成「选中并关菜单」以外的噪音：
                // 选中无害，保持原逻辑；仅编辑态下的点击跳过（避免误关编辑）。
                if this.renaming_task == Some(id) {
                    return;
                }
                this.switch_task(id, window, cx);
                if this.task_menu_open.is_some() {
                    this.task_menu_open = None;
                }
                if this.mode_menu_open.is_some() {
                    this.mode_menu_open = None;
                }
                let _ = ev;
                cx.notify();
            }))
            .child(title_area)
            // 排队等待并行名额：标题右侧旋转图标；任务真正启动（首个
            // 非 queued 事件）后 queued 清除，图标随之消失。
            .when(t.queued, |row| {
                row.child(
                    div()
                        .id(SharedString::from(format!("task-queued-{id}")))
                        .flex_shrink_0()
                        .px_1()
                        .text_xs()
                        .text_color(rgb(0x7aa2f7))
                        .with_animation(
                            SharedString::from(format!("task-queued-anim-{id}")),
                            Animation::new(std::time::Duration::from_millis(1000)).repeat(),
                            |el, progress| {
                                let idx = (progress * SPINNER_FRAMES.len() as f32) as usize
                                    % SPINNER_FRAMES.len();
                                el.child(SPINNER_FRAMES[idx])
                            },
                        ),
                )
            })
            .child(
                div()
                    .id(SharedString::from(format!("task-menu-{id}")))
                    .occlude()
                    .px_1()
                    .rounded_sm()
                    .text_color(rgb(0x8888a0))
                    .hover(|h| {
                        h.bg(rgb(0x3a3a55)).text_color(rgb(0xffffff))
                    })
                    .child("⋯")
                    .on_click(cx.listener(
                        move |this, _ev, _window, cx| {
                            // 遮挡式 hitbox 已阻断行点击；此处切换菜单开关。
                            this.model_menu_open = None;
                            this.mode_menu_open = None;
                            this.task_menu_open = if menu_open {
                                None
                            } else {
                                Some(id)
                            };
                            cx.notify();
                        },
                    )),
            );
        let mut items = vec![row.into_any_element()];
        if menu_open {
            // 内联下拉菜单：删除本条数据。
            items.push(
                div()
                    .id(SharedString::from(format!("task-menu-items-{id}")))
                    .ml_4()
                    .mr_2()
                    .rounded_md()
                    .bg(rgb(0x24243a))
                    .border_1()
                    .border_color(rgb(0x3a3a55))
                    .overflow_hidden()
                    .child(
                        div()
                            .id(SharedString::from(format!("task-delete-{id}")))
                            .px_3()
                            .py_2()
                            .text_sm()
                            .text_color(rgb(0xff6b6b))
                            .hover(|h| {
                                h.bg(rgb(0x3a2430))
                                    .text_color(rgb(0xff8787))
                            })
                            .child("🗑 删除")
                            .on_click(cx.listener(
                                move |this, _ev, window, cx| {
                                    // 删除的可能不是当前任务；若是，delete_task 会切到
                                    // 相邻任务，输入框需跟随装回新活动任务的草稿。
                                    let was_active = this.state.read(cx).active_task == Some(id);
                                    if was_active {
                                        // 被删任务的草稿随任务一起丢弃，不存回。
                                        this.state.update(cx, |s, _cx| s.delete_task(id));
                                        this.load_active_drafts(window, cx);
                                    } else {
                                        this.state.update(cx, |s, _cx| s.delete_task(id));
                                    }
                                    this.task_menu_open = None;
                                    cx.notify();
                                },
                            )),
                    )
                    .into_any_element(),
            );
        }
        items
                                    })),
                            )
                            // 底部提示
                            .child(
                                div()
                                    .px_3()
                                    .py_2()
                                    .border_t_1()
                                    .border_color(rgb(0x2a2a3a))
                                    .text_xs()
                                    .text_color(rgb(0x55556a))
                                    .child("每个任务是独立的 Agent 会话"),
                            ),
                    )
                    // 主区
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .h_full()
                            // 服务降级横幅（服务不可用时显示 + 重试按钮）
                            .when_some(service_error.clone(), |pane, msg| {
                                pane.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .px_3()
                                        .py_2()
                                        .bg(rgb(0x4d1a1a))
                                        .border_b_1()
                                        .border_color(rgb(0x8a2020))
                                        .child(
                                            div()
                                                .flex_1()
                                                .text_sm()
                                                .text_color(rgb(0xff8787))
                                                .child(format!("⚠ {msg}")),
                                        )
                                        .child(
                                            div()
                                                .id("retry-service")
                                                .rounded_md()
                                                .px_3()
                                                .py_1()
                                                .bg(rgb(0x3b5bdb))
                                                .text_sm()
                                                .text_color(rgb(0xffffff))
                                                .child("重试")
                                                .on_click(cx.listener(
                                                    |this, _ev, window, cx| {
                                                        this.sync_agent_draft(cx);
                                                        this.state
                                                            .update(cx, |s, _cx| s.retry_service());
                                                        this.load_active_drafts(window, cx);
                                                        cx.notify();
                                                    },
                                                )),
                                        ),
                                )
                            })
                            // 页签栏
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .px_2()
                                    .py_1()
                                    .bg(rgb(0x181822))
                                    .border_b_1()
                                    .border_color(rgb(0x2a2a3a))
                                    .children(tabs.iter().map(|tab| {
                                        let id = active_id;
                                        let tab = *tab;
                                        let selected = tab == active_tab;
                                        let label = match tab {
                                            AppTab::Agent => "💬 Agent 对话",
                                            AppTab::Cli => "⌨️ CLI 命令",
                                        };
                                        div()
                                            .id(SharedString::from(format!(
                                                "tab-{tab:?}"
                                            )))
                                            .px_3()
                                            .py_1()
                                            .text_sm()
                                            .rounded_md()
                                            .when(selected, |s| {
                                                s.bg(rgb(0x2c2c44))
                                                    .text_color(rgb(0xffffff))
                                            })
                                            .when(!selected, |s| {
                                                s.hover(|h| {
                                                    h.bg(rgb(0x24243a))
                                                })
                                            })
                                            .child(label)
                                            .on_click(cx.listener(
                                                move |this, _ev, _window, cx| {
                                                    let Some(task_id) = id
                                                    else {
                                                        return;
                                                    };
                                                    this.state.update(cx, |s, _cx| {
                                                        s.select_tab(task_id, tab)
                                                    });
                                                    cx.notify();
                                                },
                                            ))
                                    })),
                            )
                            // 页签内容
                            .child(match active_tab {
                                AppTab::Agent => {
                                    agent_pane(
                                        self.state.clone(),
                                        &self.agent_input,
                                        self.model_menu_open,
                                        self.mode_menu_open,
                                        self.add_file_menu_open,
                                        &self.agent_scroll,
                                        &mut self.agent_last_len,
                                        &mut self.agent_last_tail_len,
                                        cx,
                                    )
                                }
                                AppTab::Cli => {
                                    // 进入 CLI 页签时把焦点交给隐藏的 IME 捕获框，
                                    // 键盘直接进终端。
                                    self.cli_input.update(cx, |input, cx| {
                                        input.focus(window, cx);
                                    });
                                    div()
                                        .id("cli-root")
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .min_h_0()
                                        .h_full()
                                        .on_key_down(cx.listener(
                                            |this, ev: &gpui::KeyDownEvent, window, cx| {
                                                this.handle_cli_key(ev, window, cx);
                                            },
                                        ))
                                        .on_click(cx.listener(
                                            |this, _ev, window, cx| {
                                                this.cli_input.update(cx, |input, cx| {
                                                    input.focus(window, cx);
                                                });
                                                cx.notify();
                                            },
                                        ))
                                        .child(cli_tab::cli_pane(
                                            self.state.clone(),
                                            &self.cli_input,
                                            &self.cli_scroll,
                                            &mut self.cli_last_len,
                                            self.cli_selected_row,
                                            cx,
                                        ))
                                        .into_any_element()
                                }
                            }),
                    ),
            )
    }
}

/// 文件卡片：agent 生成文件的展示与打开（图标按扩展名，点击系统默认程序）。
fn render_file_card(
    card: &crate::app_state::ChatFileCard,
    id: SharedString,
    state: Entity<AppState>,
) -> gpui::AnyElement {
    let icon = crate::app_state::file_icon_for(&card.name);
    let path = card.path.clone();
    let card_path = card.path.clone();
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_2()
        .rounded_lg()
        .px_3()
        .py_2()
        .bg(rgb(0x22303f))
        .border_1()
        .border_color(rgb(0x33607a))
        .text_sm()
        .text_color(rgb(0xd0e7ff))
        .cursor_pointer()
        .hover(|h| h.bg(rgb(0x2a4054)))
        .child(div().text_lg().child(icon))
        .child(div().flex_col().child(div().child(card.name.clone())).child(
            div()
                .text_xs()
                .text_color(rgb(0x7fa8c9))
                .child("点击打开文件"),
        ))
        .on_click(move |ev, window, cx| {
            let p = std::path::PathBuf::from(&path);
            if p.exists() {
                cx.open_with_system(&p);
            } else {
                // 文件可能被外部移动/删除：提示而不崩溃。
                let exists = p.exists();
                if !exists {
                    state.update(cx, |s, _cx| {
                        if let Some(task) = s.tasks.iter_mut().find(|t| {
                            Some(t.id) == s.active_task
                        }) {
                            task.messages.push(crate::app_state::ChatMessage::Info(format!(
                                "无法打开：文件不存在 {}",
                                card_path
                            )));
                        }
                    });
                }
            }
            let _ = ev;
            let _ = window;
        })
        .into_any_element()
}

/// Agent 对话页签：消息流 + 确认条 + 输入框。
fn agent_pane(
    state: Entity<AppState>,
    agent_input_handle: &Entity<TextareaState>,
    model_menu_open: Option<u64>,
    mode_menu_open: Option<u64>,
    add_file_menu_open: Option<u64>,
    scroll: &gpui::ScrollHandle,
    last_len: &mut usize,
    last_tail_len: &mut usize,
    cx: &mut Context<MainWindow>,
) -> gpui::AnyElement {
    let s = state.read(cx);
    let Some(task) = s.tasks.iter().find(|t| Some(t.id) == s.active_task) else {
        return div()
            .flex_1()
            .flex_col()
            .justify_center()
            .items_center()
            .gap_2()
            .text_color(rgb(0x666680))
            .child(
                div()
                    .text_lg()
                    .text_color(rgb(0xa0a0b8))
                    .child("还没有任务"),
            )
            .child(div().text_sm().child("点击左侧「+ 新建任务」开始一个新会话"))
            .into_any_element();
    };
    // task.id 是 Copy 值：供停止按钮 listener 捕获，避免借用 task/cx。
    let task_id = task.id;
    let task_running = task.running;
    let model_name = task.model_name.clone();
    let execution_mode = task.execution_mode.clone();
    let messages: Vec<ChatMessage> = task.messages.clone();
    let confirm_summary = s.pending_confirm.as_ref().map(|c| c.summary.clone());
    let error_banner = s.error_banner.get(&task_id).cloned();

    // 斜杠命令补全候选：输入以 / 开头时，列出前缀匹配的 skill（名 + 描述）。
    let input_val = agent_input_handle.read(cx).value().to_string();
    let skill_choices: Vec<(String, String)> = if input_val.trim_start().starts_with('/') {
        let raw = input_val.trim_start();
        let cand: &str = raw
            .get(1..)
            .map(|r| r.split_whitespace().next().unwrap_or(""))
            .unwrap_or("");
        crate::settings_window::scan_skills()
            .into_iter()
            .filter(|sk| cand.is_empty() || sk.name.starts_with(cand))
            .map(|sk| {
                (
                    sk.name.clone(),
                    sk.description.unwrap_or_default(),
                )
            })
            .collect()
    } else {
        Vec::new()
    };
    let palette = skill_palette(&skill_choices, agent_input_handle);

    // 消息条数增长（新回答/新提示）或最后一条内容变长（流式 token 追加）
    // 时，把消息流滚到最底部。流式输出不增加条数，只看最后一条长度。
    let tail_len = messages
        .last()
        .map(|m| match m {
            ChatMessage::User(t) | ChatMessage::Assistant(t) | ChatMessage::Info(t) => {
                t.chars().count()
            }
            ChatMessage::FileCard(_) => 1,
        })
        .unwrap_or(0);
    if messages.len() > *last_len || tail_len > *last_tail_len {
        scroll.scroll_to_bottom();
    }
    *last_len = messages.len();
    *last_tail_len = tail_len;

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .h_full()
        // 确认条（有待确认操作时出现）
        .when_some(confirm_summary, |pane, summary| {
            pane.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .bg(rgb(0x4d3a00))
                    .border_b_1()
                    .border_color(rgb(0x8a6d00))
                    .child(
                        div()
                            .w_full()
                            .whitespace_normal()
                            .text_sm()
                            .text_color(rgb(0xffd43b))
                            .child(format!("⚠️ {summary}")),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                div()
                                    .id("confirm-allow")
                                    .flex_shrink_0()
                                    .rounded_md()
                                    .px_3()
                                    .py_1()
                                    .bg(rgb(0x2f9e44))
                                    .text_sm()
                                    .text_color(rgb(0xffffff))
                                    .child("允许")
                                    .on_click(cx.listener(|this, _ev, _window, cx| {
                                        this.state.update(cx, |s, _cx| s.answer_confirm(true));
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("confirm-allow-turn")
                                    .flex_shrink_0()
                                    .rounded_md()
                                    .px_3()
                                    .py_1()
                                    .bg(rgb(0x1971c2))
                                    .text_sm()
                                    .text_color(rgb(0xffffff))
                                    .child("本次始终允许")
                                    .on_click(cx.listener(|this, _ev, _window, cx| {
                                        this.state.update(cx, |s, _cx| s.answer_confirm_always());
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("confirm-deny")
                                    .flex_shrink_0()
                                    .rounded_md()
                                    .px_3()
                                    .py_1()
                                    .bg(rgb(0xc92a2a))
                                    .text_sm()
                                    .text_color(rgb(0xffffff))
                                    .child("拒绝")
                                    .on_click(cx.listener(|this, _ev, _window, cx| {
                                        this.state.update(cx, |s, _cx| s.answer_confirm(false));
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
        })
        // 模型错误横幅：独立于消息流，直接展示在对话区顶部，
        // 不经过 Markdown 异步解析，也不受长对话滚动位置影响。
        .when_some(error_banner, |pane, err| {
            pane.child(
                div()
                    .id("agent-error-banner")
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .gap_1()
                    .px_3()
                    .py_2()
                    .bg(rgb(0x4a1120))
                    .border_b_1()
                    .border_color(rgb(0xc92a2a))
                    .children(err.lines().map(|line| {
                        div()
                            .text_xs()
                            .text_color(rgb(0xffc9d3))
                            .child(line.to_string())
                    })),
            )
        })
        // 消息流
        .child(
            div()
                .id("agent-messages")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .p_4()
                .gap_3()
                .when(messages.is_empty(), |flow| {
                    flow.child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_1()
                            .pt_8()
                            .text_color(rgb(0x55556a))
                            .child(
                                div().text_sm().child("向 Agent 提问，它可调用 MCP 工具"),
                            )
                            .child(
                                div().text_xs().child("例如：列出 GitHub 上我的仓库 / 帮我总结这个工具能做什么"),
                            ),
                    )
                })
                .children(messages.iter().enumerate().map(|(idx, m)| {
                    // TextView 按 element id 缓存解析状态：id 必须随内容而非
                    // 列表下标走。此前用 msg-{role}-{idx}，done 固化删除流式
                    // 半成品会让其后所有消息下标前移，旧消息 id 不变内容大变，
                    // 触发 >4KB 后台重解析空窗（历史"消失"直到重启）。
                    // 用内容指纹作 id：内容不变 id 不变，删除只影响被删那条。
                    let idx = idx; // 保留枚举：同内容重复消息指纹相同，拼 idx 防撞 id。
                    let fingerprint = |role: &str, text: &str| -> SharedString {
                        use std::collections::hash_map::DefaultHasher;
                        use std::hash::{Hash, Hasher};
                        let mut h = DefaultHasher::new();
                        role.hash(&mut h);
                        text.hash(&mut h);
                        let hash = h.finish();
                        SharedString::from(format!("msg-{role}-{hash:016x}-{idx}"))
                    };
                    match m {
                    ChatMessage::User(text) => div()
                        .flex()
                        .justify_end()
                        .child(
                            div()
                                .rounded_lg()
                                .px_3()
                                .py_2()
                                .bg(rgb(0x3b5bdb))
                                .text_sm()
                                .overflow_hidden()
                                // TextView 支持选择复制；id 须稳定唯一。
                                .child(
                                    gpui_component::text::TextView::markdown(
                                        fingerprint("u", text),
                                        text.clone(),
                                    )
                                    .selectable(true),
                                ),
                        )
                        .into_any_element(),
                    ChatMessage::Assistant(text) => div()
                        .rounded_lg()
                        .px_3()
                        .py_2()
                        .bg(rgb(0x2c2c44))
                        .text_sm()
                        .text_color(rgb(0xe0e0f0))
                        // 回复区占满消息流行宽（顶到窗口最右），
                        // 长段落仅在窗口边缘换行，不在中途限宽。
                        .child(
                            gpui_component::text::TextView::markdown(
                                fingerprint("a", text),
                                text.clone(),
                            )
                            .selectable(true),
                        )
                        .into_any_element(),
                    ChatMessage::Info(text) => div()
                        .text_xs()
                        .text_color(if text.starts_with("错误：") {
                            rgb(0xff878f)
                        } else {
                            rgb(0x8888a0)
                        })
                        .overflow_hidden()
                        .child(
                            gpui_component::text::TextView::markdown(
                                fingerprint("i", text),
                                text.clone(),
                            )
                            .selectable(true),
                        )
                        .into_any_element(),
                    ChatMessage::FileCard(card) => {
                        render_file_card(card, fingerprint("f", &card.path), state.clone())
                    }
                    }
                })),
        )
        // 实时活动日志（Agent 运行中显示，类似编码助手的操作日志面板）
        .when(task.running, |this| {
            this.child(activity_panel(&task.activity, task.running_since))
        })
        // 斜杠命令补全候选（输入以 / 开头时显示匹配的 skill）
        .child(palette)
        // 附件条：待发送的粘贴附件（图标 + 文件名 + 大小 + × 移除）
        .children((!task.attachments.is_empty()).then(|| {
            attachment_bar(task_id, &task.attachments, state.clone())
        }))
        // 输入行（flex-shrink-0：窗口缩到多小输入区都不被遮盖）
        .child(
            div()
                .flex()
                .flex_shrink_0()
                .items_end()
                .p_3()
                .gap_2()
                .border_t_1()
                .border_color(rgb(0x2a2a3a))
                .child(agent_input(
                    agent_input_handle,
                    &execution_mode,
                    task_id,
                    mode_menu_open,
                    add_file_menu_open,
                    state.clone(),
                    cx,
                ))
                .child(model_picker(
                    model_name,
                    task_id,
                    model_menu_open,
                    cx,
                ))
                // 发送/停止一体按钮：空闲为「发送 ⏎」；运行中变为红色
                //「■ 停止」，点击终止本轮后按钮恢复「发送 ⏎」。
                .child(send_toggle_button(task_id, task_running, cx)),
        )
        .into_any_element()
}

/// 附件条：粘贴后待发送的文件（点击 × 移除；随消息发送后自动清空）。
fn attachment_bar(
    task_id: u64,
    attachments: &[app_state::Attachment],
    state: Entity<AppState>,
) -> gpui::AnyElement {
    div()
        .flex()
        .flex_wrap()
        .flex_shrink_0()
        .gap_1()
        .px_3()
        .pt_2()
        .children(attachments.iter().enumerate().map(|(idx, att)| {
            let state = state.clone();
            let icon = app_state::file_icon_for(&att.name);
            div()
                .id(SharedString::from(format!("att-{task_id}-{idx}")))
                .flex()
                .items_center()
                .gap_1()
                .rounded_md()
                .px_2()
                .py_1()
                .bg(rgb(0x22303f))
                .border_1()
                .border_color(rgb(0x33607a))
                .text_xs()
                .text_color(rgb(0xd0e7ff))
                .child(format!("{icon} {}", att.name))
                .child(
                    div().text_color(rgb(0x7fa8c9)).child(att.size_label()),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("att-rm-{task_id}-{idx}")))
                        .px_1()
                        .rounded_sm()
                        .text_color(rgb(0x8888a0))
                        .hover(|h| h.bg(rgb(0x4a1120)).text_color(rgb(0xff878f)))
                        .child("×")
                        .on_click({
                            let state = state.clone();
                            move |_ev, window, cx| {
                                state.update(cx, |s, _cx| {
                                    if let Some(task) =
                                        s.tasks.iter_mut().find(|t| t.id == task_id)
                                    {
                                        if idx < task.attachments.len() {
                                            task.attachments.remove(idx);
                                        }
                                    }
                                });
                                window.refresh();
                            }
                        }),
                )
        }))
        .into_any_element()
}

/// 模型选择器：输入框右下角按钮 + 内联菜单，列出配置的全部模型。
fn model_picker(
    current_model: Option<String>,
    task_id: u64,
    menu_open: Option<u64>,
    cx: &mut Context<MainWindow>,
) -> gpui::AnyElement {
    let current = current_model.clone().unwrap_or_else(|| "默认".to_string());
    let menu_open = menu_open == Some(task_id);
    // 每次渲染读取磁盘配置，拿可选模型名（成本低：几百字节 TOML）。
    let model_names: Vec<String> = xharness_common::config::load()
        .map(|cfg| cfg.models.iter().map(|m| m.name.clone()).collect())
        .unwrap_or_default();

    let mut picker = div()
        .flex()
        .flex_col()
        .justify_end()
        .occlude()
        .child(
            div()
                .id(SharedString::from(format!("model-picker-button-{task_id}")))
                .rounded_md()
                .px_2()
                .py_2()
                .text_sm()
                .whitespace_nowrap()
                .text_color(rgb(0xa0a0b8))
                .hover(|s| s.bg(rgb(0x24243a)).text_color(rgb(0xe0e0f0)))
                .child(format!("🤖 {current} ▾"))
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    this.task_menu_open = None;
                    this.mode_menu_open = None;
                    this.model_menu_open = if menu_open { None } else { Some(task_id) };
                    cx.notify();
                })),
        );
    if menu_open {
        let items = div()
            .id(SharedString::from(format!("model-picker-items-{task_id}")))
            .absolute()
            .bottom(px(-4.))
            .right_0()
            .min_w(px(180.))
            .rounded_md()
            .bg(rgb(0x24243a))
            .border_1()
            .border_color(rgb(0x3a3a55))
            .overflow_hidden()
            .shadow_lg()
            .children(model_names.iter().map(|name| {
                let name = name.clone();
                let selected = Some(name.as_str()) == current_model.as_deref();
                div()
                    .id(SharedString::from(format!(
                        "model-item-{name}-{task_id}"
                    )))
                    .px_3()
                    .py_2()
                    .text_sm()
                    .whitespace_nowrap()
                    .when(selected, |s| s.text_color(rgb(0x748ffc)))
                    .when(!selected, |s| {
                        s.text_color(rgb(0xe0e0f0))
                            .hover(|h| h.bg(rgb(0x3a3a55)))
                    })
                    .child(if selected {
                        format!("✓ {name}")
                    } else {
                        name.clone()
                    })
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.state.update(cx, |s, _cx| {
                            s.set_task_model(task_id, Some(name.clone()))
                        });
                        this.model_menu_open = None;
                        cx.notify();
                    }))
            }))
            .child(
                div()
                    .id(SharedString::from(format!("model-item-none-{task_id}")))
                    .px_3()
                    .py_2()
                    .text_sm()
                    .whitespace_nowrap()
                    .text_color(rgb(0x8888a0))
                    .hover(|h| h.bg(rgb(0x3a3a55)))
                    .child("默认（配置第一个）")
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.state
                            .update(cx, |s, _cx| s.set_task_model(task_id, None));
                        this.model_menu_open = None;
                        cx.notify();
                    })),
            );
        picker = picker.child(
            div()
                .relative()
                .child(items),
        );
    }
    picker.into_any_element()
}

/// 「+ 添加文件」选择器：叠在输入框左下角最左侧（执行模式胶囊左边）。
///
/// 点击 + 弹出向上菜单，选「添加本地文件」后弹系统文件选择框
/// （prompt_for_paths），选中的文件走与粘贴相同的 inbox 复制链路。
fn add_file_picker(
    task_id: u64,
    menu_open: Option<u64>,
    state: Entity<AppState>,
    cx: &mut Context<MainWindow>,
) -> Vec<gpui::AnyElement> {
    let menu_open = menu_open == Some(task_id);
    let mut elements = vec![div()
        .id(SharedString::from(format!("add-file-button-{task_id}")))
        .absolute()
        .bottom(px(8.))
        .left(px(8.))
        .occlude()
        .rounded_md()
        .px_2()
        .py_1()
        .bg(rgb(0x2a2a44))
        .border_1()
        .border_color(rgb(0x3d3d60))
        .text_xs()
        .text_color(rgb(0xc8c8e8))
        .hover(|h| h.bg(rgb(0x36365a)).text_color(rgb(0xffffff)))
        .child("+")
        .on_click(cx.listener(move |this, _ev, _window, cx| {
            this.task_menu_open = None;
            this.model_menu_open = None;
            this.mode_menu_open = None;
            this.add_file_menu_open = if menu_open { None } else { Some(task_id) };
            cx.notify();
        }))
        .into_any_element()];

    if menu_open {
        elements.push(
            div()
                .id(SharedString::from(format!("add-file-items-{task_id}")))
                .absolute()
                .bottom(px(40.))
                .left(px(8.))
                .occlude()
                .min_w(px(180.))
                .rounded_md()
                .bg(rgb(0x24243a))
                .border_1()
                .border_color(rgb(0x3a3a55))
                .overflow_hidden()
                .shadow_lg()
                .child(
                    div()
                        .id(SharedString::from(format!("add-file-item-local-{task_id}")))
                        .px_3()
                        .py_2()
                        .text_sm()
                        .whitespace_nowrap()
                        .text_color(rgb(0xe0e0f0))
                        .hover(|h| h.bg(rgb(0x3a3a55)))
                        .child("添加本地文件")
                        .on_click(cx.listener(
                            move |this, _ev, window, cx| {
                                this.add_file_menu_open = None;
                                cx.notify();
                                prompt_add_local_file(task_id, state.clone(), window, cx);
                            },
                        )),
                )
                .into_any_element(),
        );
    }
    elements
}

/// 弹系统文件选择框；选中后复制进工作区 inbox 并加入附件条（与粘贴同链路）。
fn prompt_add_local_file(
    task_id: u64,
    state: Entity<AppState>,
    window: &mut Window,
    cx: &mut Context<MainWindow>,
) {
    let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
        files: true,
        directories: false,
        multiple: true,
        prompt: None,
    });
    cx.spawn_in(window, async move |weak, cx| {
        let picked = match rx.await {
            Ok(Ok(Some(paths))) => paths,
            _ => return, // 取消或选择框出错
        };
        let _ = weak.update_in(cx, |_this, window, cx| {
            let mut copied = Vec::new();
            let mut errors = Vec::new();
            for p in picked {
                // 立即复制进 inbox：源文件之后可能被移动/删除（与粘贴一致）。
                let ws = state.read(cx).workspace_root_for(task_id);
                match app_state::copy_into_inbox(&ws, &p) {
                    Ok(att) => copied.push(att),
                    Err(e) => errors.push(format!("{}：{e:#}", p.display())),
                }
            }
            state.update(cx, |s, _cx| {
                if let Some(task) = s.tasks.iter_mut().find(|t| t.id == task_id) {
                    task.attachments.extend(copied);
                    if !errors.is_empty() {
                        task.messages.push(app_state::ChatMessage::Info(format!(
                            "附件添加失败：{}",
                            errors.join("；")
                        )));
                    }
                }
            });
            window.refresh();
        });
    })
    .detach();
}

/// 执行模式选择器：叠在输入框左下角，菜单向上弹出。
///
/// 胶囊与菜单均为 absolute 定位、挂在输入框容器的 relative 上下文内，
/// 因此不会挤压输入框宽度；Textarea 预留底部内边距避免文字压到胶囊。
fn mode_picker(
    current_mode: &str,
    task_id: u64,
    menu_open: Option<u64>,
    cx: &mut Context<MainWindow>,
) -> Vec<gpui::AnyElement> {
    let menu_open = menu_open == Some(task_id);
    let label = execution_mode_label(current_mode);
    let mut elements = vec![div()
        .id(SharedString::from(format!("mode-picker-button-{task_id}")))
        .absolute()
        .bottom(px(8.))
        .left(px(36.))
        .occlude()
        .rounded_md()
        .px_2()
        .py_1()
        .bg(rgb(0x2a2a44))
        .border_1()
        .border_color(rgb(0x3d3d60))
        .text_xs()
        .whitespace_nowrap()
        .text_color(rgb(0xc8c8e8))
        .hover(|h| h.bg(rgb(0x36365a)).text_color(rgb(0xffffff)))
        .child(format!("{label} ▾"))
        .on_click(cx.listener(move |this, _ev, _window, cx| {
            this.task_menu_open = None;
            this.model_menu_open = None;
            this.mode_menu_open = if menu_open { None } else { Some(task_id) };
            cx.notify();
        }))
        .into_any_element()];

    if menu_open {
        elements.push(
            div()
                .id(SharedString::from(format!("mode-picker-items-{task_id}")))
                .absolute()
                .bottom(px(40.))
                .left(px(36.))
                .occlude()
                .min_w(px(220.))
                .rounded_md()
                .bg(rgb(0x24243a))
                .border_1()
                .border_color(rgb(0x3a3a55))
                .overflow_hidden()
                .shadow_lg()
                .children(EXECUTION_MODES.iter().map(|(mode, label, desc)| {
                    let mode = *mode;
                    let label = *label;
                    let desc = *desc;
                    let selected = mode == current_mode;
                    div()
                        .id(SharedString::from(format!(
                            "mode-item-{mode}-{task_id}"
                        )))
                        .px_3()
                        .py_2()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .when(selected, |s| s.bg(rgb(0x2f2f52)))
                        .hover(|h| h.bg(rgb(0x3a3a55)))
                        .child(
                            div()
                                .text_sm()
                                .whitespace_nowrap()
                                .text_color(if selected {
                                    rgb(0x748ffc)
                                } else {
                                    rgb(0xe0e0f0)
                                })
                                .child(if selected {
                                    format!("✓ {label}")
                                } else {
                                    label.to_string()
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(0x8888a0))
                                .child(desc),
                        )
                        .on_click(cx.listener(move |this, _ev, _window, cx| {
                            this.state.update(cx, |s, _cx| {
                                s.set_task_execution_mode(task_id, mode)
                            });
                            this.mode_menu_open = None;
                            cx.notify();
                        }))
                }))
                .into_any_element(),
        );
    }
    elements
}

/// Agent 输入框：gpui-component Textarea，Change 写回草稿，回车触发发送。
/// 左下角叠加 + 添加文件按钮（含弹出菜单）与执行模式胶囊，底部预留内边距
/// 避免文字压到它们。
fn agent_input(
    input: &Entity<TextareaState>,
    current_mode: &str,
    task_id: u64,
    mode_menu_open: Option<u64>,
    add_file_menu_open: Option<u64>,
    state: Entity<AppState>,
    cx: &mut Context<MainWindow>,
) -> gpui::AnyElement {
    div()
        .relative()
        .flex_1()
        .min_w_0()
        // 5 倍输入框高度：多行编辑区，Enter 发送、Shift+Enter 换行。
        // pb 预留胶囊高度，避免多行输入时文字压到左下角模式选择胶囊。
        // on_paste：粘贴 Finder 复制的文件（ExternalPaths）时拦截默认文本
        // 插入，复制文件进工作区 inbox/ 并加入附件条；文本粘贴行为不变。
        .child(
            Textarea::new(input).h(px(133.)).pb(px(32.)).on_paste({
                let state = state.clone();
                move |item, window, cx| {
                    let paths: Vec<std::path::PathBuf> = item
                        .entries()
                        .iter()
                        .filter_map(|e| match e {
                            gpui::ClipboardEntry::ExternalPaths(paths) => {
                                Some(paths.0.clone())
                            }
                            _ => None,
                        })
                        .flatten()
                        .collect();
                    if paths.is_empty() {
                        return false; // 文本/图片粘贴走默认插入
                    }
                    let mut copied = Vec::new();
                    let mut errors = Vec::new();
                    for p in paths {
                        // 粘贴时立即复制：源文件可能在粘贴后被移动/删除。
                        let ws = state.read(cx).workspace_root_for(task_id);
                        match app_state::copy_into_inbox(&ws, &p) {
                            Ok(att) => copied.push(att),
                            Err(e) => errors.push(format!("{}：{e:#}", p.display())),
                        }
                    }
                    state.update(cx, |s, _cx| {
                        if let Some(task) = s.tasks.iter_mut().find(|t| t.id == task_id) {
                            task.attachments.extend(copied);
                            if !errors.is_empty() {
                                task.messages.push(app_state::ChatMessage::Info(format!(
                                    "附件添加失败：{}",
                                    errors.join("；")
                                )));
                            }
                        }
                    });
                    window.refresh();
                    true // 已接管：输入框不插入任何文本
                }
            })
        )
        .children(add_file_picker(task_id, add_file_menu_open, state, cx))
        .children(mode_picker(current_mode, task_id, mode_menu_open, cx))
        .into_any_element()
}

/// 发送/停止一体按钮：空闲为「发送 ⏎」（发送输入框草稿）；任务运行中
/// 变为红色「■ 停止」（中断本轮）；停止后随 running 状态恢复「发送 ⏎」。
fn send_toggle_button(
    task_id: u64,
    running: bool,
    cx: &mut Context<MainWindow>,
) -> gpui::AnyElement {
    let (label, bg, hover, id) = if running {
        ("■ 停止", rgb(0xc92a2a), rgb(0xe8590c), "send-stop")
    } else {
        ("发送 ⏎", rgb(0x3b5bdb), rgb(0x4c6ef5), "send")
    };
    div()
        .id(id)
        .rounded_md()
        .px_4()
        .py_2()
        .bg(bg)
        .hover(|s| s.bg(hover))
        .text_sm()
        .text_color(rgb(0xffffff))
        .child(label)
        .on_click(cx.listener(move |this, _ev, window, cx| {
            if running {
                this.state.update(cx, |s, _cx| s.stop_agent(task_id));
            } else {
                this.submit_agent(window, cx);
            }
            cx.notify();
        }))
        .into_any_element()
}

/// 斜杠命令补全候选：显示匹配的 skill，点击把 `/skill ` 填入输入框。
///
/// `choices` 为空时返回空元素（无视觉影响）。
fn skill_palette(
    choices: &[(String, String)],
    agent_input_handle: &Entity<TextareaState>,
) -> gpui::AnyElement {
    if choices.is_empty() {
        return div().into_any_element();
    }
    let handle = agent_input_handle.clone();
    div()
        .flex()
        .flex_col()
        .gap_0p5()
        .mx_3()
        .mb_1()
        .p_1()
        .rounded_md()
        .bg(rgb(0x24243a))
        .border_1()
        .border_color(rgb(0x3a3a55))
        .shadow_lg()
        .children(choices.iter().map(move |(name, desc)| {
            let name = name.clone();
            let desc = desc.clone();
            let handle = handle.clone();
            div()
                .id(SharedString::from(format!("skill-{name}")))
                .px_2()
                .py_1()
                .rounded_sm()
                .text_sm()
                .text_color(rgb(0xe0e0f0))
                .hover(|h| h.bg(rgb(0x3a3a55)))
                .child(format!("/{name} {desc}"))
                .on_click(move |_ev, window, cx| {
                    let handle = handle.clone();
                    handle.update(cx, |input, cx| {
                        input.set_value(
                            InputContent::new(format!("/{name} ")),
                            window,
                            cx,
                        );
                    });
                })
        }))
        .into_any_element()
}

/// 转圈字符帧序列（等宽字体下旋转指示符）。
const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// 实时活动日志面板：当前步骤行（转圈 + 已持续秒数）+ 操作流水。
///
/// 仅在任务运行中渲染；样式为深底等宽小字，类似编码助手的实时操作日志。
fn activity_panel(activity: &[ActivityEntry], running_since: Option<std::time::Instant>) -> gpui::AnyElement {
    let elapsed = running_since
        .map(|t| t.elapsed().as_secs())
        .unwrap_or_default();
    // 流水最后一行是「当前步骤」；之前的进历史区。
    let (history, current) = match activity.split_last() {
        Some((last, prev)) => (prev, Some(last)),
        _ => (&[] as &[ActivityEntry], None),
    };
    div()
        .flex_shrink_0()
        .mx_3()
        .mb_2()
        .rounded_md()
        .bg(rgb(0x191926))
        .border_1()
        .border_color(rgb(0x2a2a3a))
        .p_2()
        .px_3()
        .gap_1()
        // 高度封顶 + 内部滚动：长工具结果/日志只在本面板内滚动，
        // 绝不撑开遮挡下方消息流与输入框（max_h 200px ≈ 8~10 行）。
        .max_h(px(200.))
        .id("activity-scroll")
        .overflow_y_scroll()
        .flex()
        .flex_col()
        // 当前步骤行：转圈 + 文本 + 计时（长文本自然换行，完整保留）
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_shrink_0()
                        .text_sm()
                        .text_color(rgb(0x7aa2f7))
                        // 重复动画驱动转圈字符轮换（1s 一圈）
                        .id("spinner")
                        .with_animation(
                            "spinner-anim",
                            Animation::new(std::time::Duration::from_millis(1000)).repeat(),
                            |el, progress| {
                                let idx =
                                    (progress * SPINNER_FRAMES.len() as f32) as usize
                                        % SPINNER_FRAMES.len();
                                el.child(SPINNER_FRAMES[idx])
                            },
                        ),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .text_sm()
                        .text_color(rgb(0xc0c8e0))
                        .child(
                            current
                                .map(|e| format!("{} {}", e.icon, e.text))
                                .unwrap_or_else(|| "思考中…".to_string()),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(rgb(0x666680))
                        .child(format!("{elapsed}s")),
                ),
        )
        // 历史流水：与当前步骤行共用外层滚动容器，不再嵌套滚动或截断，
        // 全部保留（AppState 已限制最多 50 条），可滚动查看完整内容。
        .when(!history.is_empty(), |flow| {
            flow.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .mt_1()
                    .children(history.iter().rev().map(|e| {
                        div()
                            .flex()
                            .gap_2()
                            .text_xs()
                            .font_family("Menlo")
                            .text_color(rgb(0x8888a0))
                            .child(div().w(px(16.)).flex_shrink_0().child(e.icon.clone()))
                            .child(div().min_w_0().flex_1().child(e.text.clone()))
                    })),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::pty_input_delta;

    #[test]
    fn pty_input_delta_appends_typed_text() {
        assert_eq!(pty_input_delta("", "ab"), b"ab");
        assert_eq!(pty_input_delta("ab", "abc"), b"c");
    }

    #[test]
    fn pty_input_delta_backspace_sends_del() {
        // 输入了 abc 后删掉 c，再补一个 x：期望 DEL + 'x'
        assert_eq!(pty_input_delta("abc", "ab"), vec![0x7f]);
        assert_eq!(pty_input_delta("ab", "abc"), b"c");
    }

    #[test]
    fn pty_input_delta_space_is_sent() {
        // 空格必须作为字节发出（之前不显示就是被吞了）
        assert_eq!(pty_input_delta("ab", "ab "), b" ");
    }

    #[test]
    fn pty_input_delta_replace_middle() {
        // 从 'abc' 改成 'axc'：删 2（bc）再加 xc
        assert_eq!(pty_input_delta("abc", "axc"), {
            let mut v = vec![0x7f, 0x7f];
            v.extend_from_slice(b"xc");
            v
        });
    }
}
