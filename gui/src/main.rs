//! opencopilet GUI：基于 gpui 的桌面界面。
//!
//! 布局对齐 WorkBuddy 主界面：左侧「新建任务」+ 任务列表，中间页签
//! （Agent 对话 / CLI 终端）；设置走独立窗口。

mod agent_session;
mod app_state;
mod cli_tab;
mod settings_window;

use app_state::{ActivityEntry, AppTab, AppState, ChatMessage};
use gpui::{
    Animation, AnimationExt, App, Bounds, Context, Entity, SharedString, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, rgb, size,
};
use gpui_component::input::{Input, InputContent, InputEvent, InputState};
use gpui_component::{Theme, ThemeMode};
use gpui_platform::application;

fn main() {
    application().run(|cx: &mut App| {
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
                title: Some("opencopilet-harness".into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            ..Default::default()
        };
        cx.open_window(options, |window, cx| {
            cx.activate(true);
            // 打开历史数据库并恢复上次的任务与对话；失败降级为内存运行。
            let state = cx.new(|_| AppState::open_with_history());
            // 输入框状态（gpui-component）：macOS 打字走 IME 管线，
            // 自制 on_key_down 收不到字符，必须用带 input-handler 的组件。
            let agent_input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("输入自然语言，回车发送…")
            });
            let cli_input = cx.new(|cx| InputState::new(window, cx).placeholder("opencopilet>"));
            let view = cx.new(|cx| MainWindow::new(state, agent_input, cli_input, window, cx));
            // Root 提供弹层宿主与 Tab 焦点导航，组件库要求的窗口根。
            cx.new(|cx| gpui_component::Root::new(view, window, cx))
        })
        .detach();
    });
}

/// 渲染前轮询后台结果；有变化时请求重绘。
fn flush_edits(this: &mut MainWindow, cx: &mut Context<MainWindow>) {
    let dirty = this.state.update(cx, |s, _cx| s.poll_cli_results() || s.poll_agent());
    if dirty {
        cx.notify();
    }
}

/// 根组件：左栏 + 主区。
struct MainWindow {
    state: Entity<AppState>,
    /// Agent 对话输入框（gpui-component 状态，窗口生命周期内持久）。
    agent_input: Entity<InputState>,
    /// CLI 命令输入框。
    cli_input: Entity<InputState>,
    /// 当前展开行菜单的任务 id（None = 全部关闭）。
    task_menu_open: Option<u64>,
    /// 当前展开模型选择器的任务 id（None = 全部关闭）。
    model_menu_open: Option<u64>,
    /// Agent 消息流滚动句柄（新消息时滚到底）。
    agent_scroll: gpui::ScrollHandle,
    /// CLI 输出区滚动句柄（新输出时滚到底）。
    cli_scroll: gpui::ScrollHandle,
    /// 上次渲染的消息条数（增长时触发滚动）。
    agent_last_len: usize,
    /// 上次渲染的输出行数（增长时触发滚动）。
    cli_last_len: usize,
}

impl MainWindow {
    fn new(
        state: Entity<AppState>,
        agent_input: Entity<InputState>,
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
                InputEvent::Change => this.sync_cli_draft(cx),
                InputEvent::PressEnter { .. } => this.submit_cli(window, cx),
                _ => {}
            }
        })
        .detach();
        Self {
            state,
            agent_input,
            cli_input,
            task_menu_open: None,
            model_menu_open: None,
            agent_scroll: gpui::ScrollHandle::new(),
            cli_scroll: gpui::ScrollHandle::new(),
            agent_last_len: 0,
            cli_last_len: 0,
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

    /// 把 CLI 输入框当前值写回 cli_draft。
    fn sync_cli_draft(&mut self, cx: &mut Context<Self>) {
        let value = self.cli_input.read(cx).value().to_string();
        self.state.update(cx, |s, _cx| s.cli_draft = value);
    }

    /// 回车发送 Agent 消息，并同步输入框与草稿。
    fn submit_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_agent_draft(cx);
        let sent = self.state.update(cx, |s, _cx| {
            s.send_draft();
            true
        });
        let _ = sent;
        // send_draft 清空了草稿；输入框跟随清空（set_value 不触发 Change）。
        self.agent_input.update(cx, |input, cx| {
            input.set_value(InputContent::new(""), window, cx);
        });
        cx.notify();
    }

    /// 回车执行 CLI 命令，并同步输入框与草稿。
    fn submit_cli(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_cli_draft(cx);
        self.state.update(cx, |s, _cx| s.run_cli_draft());
        self.cli_input.update(cx, |input, cx| {
            input.set_value(InputContent::new(""), window, cx);
        });
        cx.notify();
    }
}

impl Render for MainWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = window;
        // 消费输入回调排队的编辑（设置页表单等）。
        flush_edits(self, cx);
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
                            .child("opencopilet_harness"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x666680))
                            .child("郭天池的Agent"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(rgb(0x55556a))
                            .text_right()
                            .child(match active_id {
                                Some(id) => {
                                    format!("任务 {id} — 对话或执行 CLI 命令")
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
                                                |this, _ev, _window, cx| {
                                                    this.state
                                                        .update(cx, |s, _cx| s.new_task());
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
            .on_click(cx.listener(move |this, _ev, _window, cx| {
                this.state
                    .update(cx, |s, _cx| s.select_task(id));
                if this.task_menu_open.is_some() {
                    this.task_menu_open = None;
                }
                cx.notify();
            }))
            .child(div().flex_1().child(t.title.clone()))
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
                                move |this, _ev, _window, cx| {
                                    this.state.update(cx, |s, _cx| {
                                        s.delete_task(id)
                                    });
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
                                                    |this, _ev, _window, cx| {
                                                        this.state
                                                            .update(cx, |s, _cx| s.retry_service());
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
                                        &self.agent_scroll,
                                        &mut self.agent_last_len,
                                        cx,
                                    )
                                }
                                AppTab::Cli => {
                                    cli_tab::cli_pane(
                                        self.state.clone(),
                                        &self.cli_input,
                                        &self.cli_scroll,
                                        &mut self.cli_last_len,
                                        cx,
                                    )
                                }                            }),
                    ),
            )
    }
}

/// Agent 对话页签：消息流 + 确认条 + 输入框。
fn agent_pane(
    state: Entity<AppState>,
    agent_input_handle: &Entity<InputState>,
    model_menu_open: Option<u64>,
    scroll: &gpui::ScrollHandle,
    last_len: &mut usize,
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
    let messages: Vec<ChatMessage> = task.messages.clone();
    let confirm_summary = s.pending_confirm.as_ref().map(|c| c.summary.clone());

    // 消息增长（新回答/新提示）时把消息流滚到最底部。
    if messages.len() > *last_len {
        scroll.scroll_to_bottom();
    }
    *last_len = messages.len();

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
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .bg(rgb(0x4d3a00))
                    .border_b_1()
                    .border_color(rgb(0x8a6d00))
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .text_color(rgb(0xffd43b))
                            .child(format!("⚠️ {summary}")),
                    )
                    .child(
                        div()
                            .id("confirm-allow")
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
                            .id("confirm-deny")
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
                .children(messages.iter().map(|m| match m {
                    ChatMessage::User(text) => div()
                        .flex()
                        .justify_end()
                        .child(
                            div()
                                .max_w(px(560.))
                                .rounded_lg()
                                .px_3()
                                .py_2()
                                .bg(rgb(0x3b5bdb))
                                .text_sm()
                                .child(text.clone()),
                        ),
                    ChatMessage::Assistant(text) => div()
                        .max_w(px(560.))
                        .rounded_lg()
                        .px_3()
                        .py_2()
                        .bg(rgb(0x2c2c44))
                        .text_sm()
                        .child(text.clone()),
                    ChatMessage::Info(text) => div()
                        .text_xs()
                        .text_color(rgb(0x8888a0))
                        .child(text.clone()),
                })),
        )
        // 实时活动日志（Agent 运行中显示，类似编码助手的操作日志面板）
        .when(task.running, |this| {
            this.child(activity_panel(&task.activity, task.running_since))
        })
        // 输入行（flex-shrink-0：窗口缩到多小输入区都不被遮盖）
        .child(
            div()
                .flex()
                .flex_shrink_0()
                .p_3()
                .gap_2()
                .border_t_1()
                .border_color(rgb(0x2a2a3a))
                .child(agent_input(agent_input_handle))
                .child(model_picker(
                    task.model_name.clone(),
                    task.id,
                    model_menu_open,
                    cx,
                ))
                .child(
                    div()
                        .id("send")
                        .rounded_md()
                        .px_4()
                        .py_2()
                        .bg(rgb(0x3b5bdb))
                        .hover(|s| s.bg(rgb(0x4c6ef5)))
                        .text_sm()
                        .text_color(rgb(0xffffff))
                        .child("发送 ⏎")
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            this.state.update(cx, |s, _cx| s.send_draft());
                            cx.notify();
                        })),
                ),
        )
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
    let model_names: Vec<String> = mcpilot_common::config::load()
        .map(|cfg| cfg.models.iter().map(|m| m.name.clone()).collect())
        .unwrap_or_default();

    let mut picker = div()
        .flex()
        .flex_col()
        .justify_end()
        .occlude()
        .child(
            div()
                .id("model-picker-button")
                .rounded_md()
                .px_2()
                .py_2()
                .text_sm()
                .whitespace_nowrap()
                .text_color(rgb(0xa0a0b8))
                .hover(|s| s.bg(rgb(0x24243a)).text_color(rgb(0xe0e0f0)))
                .child(format!("🤖 {current} ▾"))
                .on_click(cx.listener(move |this, _ev, _window, cx| {
                    this.model_menu_open = if menu_open { None } else { Some(task_id) };
                    cx.notify();
                })),
        );
    if menu_open {
        let items = div()
            .id("model-picker-items")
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
                    .id(SharedString::from(format!("model-item-{name}")))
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
                    .id("model-item-none")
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

/// Agent 输入框：gpui-component Input，Change 写回草稿，回车触发发送。
fn agent_input(input: &Entity<InputState>) -> gpui::AnyElement {
    div()
        .flex_1()
        .min_w_0()
        .child(Input::new(input))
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
        .flex()
        .flex_col()
        // 当前步骤行：转圈 + 文本 + 计时
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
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
                        .text_xs()
                        .text_color(rgb(0x666680))
                        .child(format!("{elapsed}s")),
                ),
        )
        // 历史流水（最多展示最近 6 条，太长淡出即可）
        .when(!history.is_empty(), |flow| {
            flow.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .mt_1()
                    .max_h(px(120.))
                    .id("activity-history")
                    .overflow_y_scroll()
                    .children(history.iter().rev().take(6).map(|e| {
                        div()
                            .flex()
                            .gap_2()
                            .text_xs()
                            .font_family("Menlo")
                            .text_color(rgb(0x8888a0))
                            .child(div().w(px(16.)).flex_shrink_0().child(e.icon.clone()))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .child(e.text.clone()),
                            )
                    })),
            )
        })
        .into_any_element()
}
