//! CLI 页签：伪终端（命令 → 文本输出）。

use gpui::{div, prelude::*, rgb, Context, Entity};
use gpui_component::input::{Input, InputState};

use crate::app_state::AppState;
use crate::MainWindow;

/// CLI 页签：输出区 + 输入行。
///
/// `cli_input` 为 MainWindow 持有的输入框状态实体。
pub fn cli_pane(
    state: Entity<AppState>,
    cli_input_handle: &Entity<InputState>,
    scroll: &gpui::ScrollHandle,
    last_len: &mut usize,
    cx: &mut Context<MainWindow>,
) -> gpui::AnyElement {
    let s = state.read(cx);
    let active = s.active_task;
    let outputs = active
        .and_then(|id| s.cli_outputs.get(&id))
        .cloned()
        .unwrap_or_default();

    // 输出行增长（命令回显/后台结果回传）时滚到最底部。
    if outputs.len() > *last_len {
        scroll.scroll_to_bottom();
    }
    *last_len = outputs.len();

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .h_full()
        // 输出区
        .child(
            div()
                .id("cli-output")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .p_3()
                .font_family("Menlo")
                .text_xs()
                .text_color(rgb(0xb0b8d0))
                .gap_1()
                .when(outputs.is_empty(), |o| {
                    o.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .text_color(rgb(0x55556a))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(0x8888a0))
                                    .child("在下方输入 opencopilet 命令，回车或点「执行」"),
                            )
                            .child(div().text_xs().child("例如：config show · config set model gpt-4o-mini · tool list github")),
                    )
                })
                .children(outputs.iter().map(|line| div().child(line.clone()))),
        )
        // 输入行（flex-shrink-0：窗口缩到多小输入区都不被遮盖）
        .child(
            div()
                .flex()
                .flex_shrink_0()
                .p_3()
                .gap_2()
                .border_t_1()
                .border_color(rgb(0x2a2a3a))
                .child(cli_input(cli_input_handle))
                .child(
                    div()
                        .id("cli-run")
                        .rounded_md()
                        .px_4()
                        .py_2()
                        .bg(rgb(0x2f9e44))
                        .text_sm()
                        .text_color(rgb(0xffffff))
                        .hover(|s| s.bg(rgb(0x37b24d)))
                        .child("执行 ⏎")
                        .on_click(cx.listener(|this, _ev, _window, cx| {
                            this.state.update(cx, |s, _cx| s.run_cli_draft());
                            cx.notify();
                        })),
                ),
        )
        .into_any_element()
}

/// CLI 输入框：gpui-component Input，Change 写回草稿，回车触发执行。
fn cli_input(input_handle: &Entity<InputState>) -> gpui::AnyElement {
    div()
        .flex_1()
        .min_w_0()
        .text_xs()
        .font_family("Menlo")
        .child(Input::new(input_handle))
        .into_any_element()
}
