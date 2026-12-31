//! CLI 页签：PTY 终端（每任务一个伪终端会话）。
//!
//! 布局：终端字符网格画布 + 底部隐藏的 IME 捕获输入框（键盘字符经它进入
//! PTY，macOS 的 IME 提交走 InputEvent::Change 而不是 on_key_down）。

use gpui::{div, prelude::*, px, rgb, Context, Entity, FontWeight, MouseButton, SharedString};
use gpui_component::input::{Input, InputState};

use crate::app_state::AppState;
use crate::pty_terminal::TermColor;
use crate::MainWindow;

/// 终端画布背景色。
const TERM_BG: u32 = 0x161620;
/// 终端默认前景色。
const TERM_FG: u32 = 0xd0d6e8;
/// 终端暗色前景（次要文本）。
const TERM_DIM: u32 = 0x8a93a8;
/// 终端光标色。
const TERM_CURSOR: u32 = 0x5c8dff;

/// 16 色终端调色板（暗色主题）。
const ANSI_COLORS: [u32; 16] = [
    0x1e1e2e, // black
    0xf38ba8, // red
    0xa6e3a1, // green
    0xf9e2af, // yellow
    0x89b4fa, // blue
    0xf5c2e7, // magenta
    0x94e2d5, // cyan
    0xcdd6f4, // white
    0x6c7086, // bright black
    0xf38ba8, // bright red
    0xa6e3a1, // bright green
    0xf9e2af, // bright yellow
    0x89b4fa, // bright blue
    0xf5c2e7, // bright magenta
    0x94e2d5, // bright cyan
    0xffffff, // bright white
];

/// 把终端颜色解析为 gpui 颜色。
fn resolve_color(c: TermColor, default: u32) -> u32 {
    match c {
        TermColor::Default => default,
        TermColor::Ansi(n) => ANSI_COLORS[(n as usize) % ANSI_COLORS.len()],
        TermColor::Rgb(r, g, b) => ((r as u32) << 16) | ((g as u32) << 8) | (b as u32),
    }
}

/// 计算一行要渲染的可见列数。
///
/// 取「最后一个非空格列 + 1」与「光标列（仅光标行）」的较大值：
/// 既保留用户输入的行尾空格（例如 `ls `），又不渲染网格右侧空白填充。
/// 光标列的字符由 `▍` 占位绘制，所以宽度只到光标列（不含 +1），
/// 否则会多出一个空格贴在光标前面。
fn visible_width(row: &[crate::pty_terminal::Cell], is_cursor_row: bool, cursor_col: usize) -> usize {
    let mut width = row
        .iter()
        .rposition(|c| c.ch != ' ')
        .map(|i| i + 1)
        .unwrap_or(0);
    if is_cursor_row {
        width = width.max(cursor_col);
    }
    width
}

/// 取当前任务的一份终端快照（行文本 + 样式），用于渲染。
///
/// 把每行按样式分段（相同 fg/bold 的连续字符合并成一个 span），减少元素数。
fn snapshot(
    state: &Entity<AppState>,
    cx: &mut Context<MainWindow>,
) -> Option<(Vec<Vec<(String, Option<u32>, bool)>>, usize, usize)> {
    let s = state.read(cx);
    let id = s.active_task?;
    let session = s.cli_sessions.get(&id)?;
    let term = session.term.lock().unwrap();
    let mut lines = Vec::with_capacity(term.rows.len());
    for (row_idx, row) in term.rows.iter().enumerate() {
        let width = visible_width(row, row_idx == term.cursor_row, term.cursor_col);
        let mut spans: Vec<(String, Option<u32>, bool)> = Vec::new();
        let mut cur = String::new();
        let mut cur_fg: Option<u32> = None;
        let mut cur_bold = false;
        for cell in row.iter().take(width) {
            let fg = match cell.style.fg {
                TermColor::Default => None,
                other => Some(resolve_color(other, TERM_FG)),
            };
            if fg != cur_fg || cell.style.bold != cur_bold {
                if !cur.is_empty() || !spans.is_empty() {
                    spans.push((std::mem::take(&mut cur), cur_fg, cur_bold));
                }
                cur_fg = fg;
                cur_bold = cell.style.bold;
            }
            cur.push(cell.ch);
        }
        spans.push((cur, cur_fg, cur_bold));
        lines.push(spans);
    }
    Some((lines, term.cursor_row, term.cursor_col))
}

/// CLI 页签：PTY 终端画布 + 底部 IME 捕获输入框。
pub fn cli_pane(
    state: Entity<AppState>,
    cli_input_handle: &Entity<InputState>,
    scroll: &gpui::ScrollHandle,
    last_len: &mut usize,
    selected_row: Option<usize>,
    cx: &mut Context<MainWindow>,
) -> gpui::AnyElement {
    // 首次进入 CLI 页签：确保当前任务已有 PTY 会话（延迟到渲染时创建）。
    {
        let id = state.read(cx).active_task;
        if let Some(id) = id {
            let has = state.read(cx).cli_sessions.contains_key(&id);
            if !has {
                state.update(cx, |s, _cx| {
                    s.ensure_cli_session(id);
                });
            }
        }
    }

    let snap = snapshot(&state, cx);
    let exited = state.read(cx).cli_exited();

    let (lines, cursor_row, cursor_col) = match snap {
        Some(v) => v,
        None => (Vec::new(), 0, 0),
    };

    // 终端行数增长（新输出导致换行/滚屏追加行）时，自动滚动到底部，
    // 与 agent_pane 的消息流跟随保持一致；不增长（原地改写/光标移动）不打扰。
    if lines.len() > *last_len {
        scroll.scroll_to_bottom();
    }
    *last_len = lines.len();

    let mut body = div()
        .id("cli-terminal")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .h_full()
        .bg(rgb(TERM_BG))
        .font_family("Menlo")
        .text_xs()
        .line_height(px(18.0))
        .text_color(rgb(TERM_FG))
        .overflow_y_scroll()
        .track_scroll(scroll)
        .px_3()
        .py_2();

    for (row_idx, spans) in lines.iter().enumerate() {
        let row_ix = row_idx;
        let mut row_el = div()
            .id(SharedString::from(format!("cli-row-{row_ix}")))
            .flex()
            .flex_row()
            .min_h_0()
            .h(px(18.0))
            // 点击选中该行，供 Cmd/Ctrl+C 复制（D2：不做框选拖选、无画布高亮）。
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _ev, _window, cx| {
                    this.cli_selected_row = Some(row_ix);
                    cx.notify();
                }),
            );
        for (text, fg, bold) in spans {
            if text.is_empty() {
                continue;
            }
            let color = fg.unwrap_or(TERM_FG);
            row_el = row_el.child(
                div()
                    .whitespace_nowrap()
                    .when(*bold, |d| d.font_weight(FontWeight::BOLD))
                    .text_color(rgb(color))
                    .child(SharedString::from(text.to_string())),
            );
        }
        if row_idx == cursor_row {
            row_el = row_el.child(div().text_color(rgb(TERM_CURSOR)).child("▍"));
            let _ = cursor_col;
        }
        body = body.child(row_el);
    }

    // 根容器：可滚动终端区（body）+ 固定底部区（重启提示 + 捕获条）。
    div()
        .id("cli-pane")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .h_full()
        .child(body)
        .when(exited, |root| {
            root.child(
                div()
                    .mt_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(rgb(0x2a2a3a))
                    .text_color(rgb(TERM_DIM))
                    .child("进程已退出，按回车重启"),
            )
        })
        .child(
            // 底部捕获条：IME 输入框（隐藏）+ 状态提示。
            div()
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap_2()
                .mt_1()
                .pt_2()
                .border_t_1()
                .border_color(rgb(0x2a2a3a))
                .child(
                    div()
                        .w(px(0.0))
                        .h(px(0.0))
                        .overflow_hidden()
                        .child(Input::new(cli_input_handle)),
                )
                .child(
                    div()
                        .text_color(rgb(TERM_DIM))
                        .text_xs()
                        .child(SharedString::from(if exited {
                            "回车重启 shell".to_string()
                        } else if let Some(r) = selected_row {
                            format!("已选中第 {} 行，Cmd/Ctrl+C 复制", r + 1)
                        } else {
                            "终端输入：直接键入，Enter 发送，Ctrl-C 中断；点击某行再 Cmd/Ctrl+C 复制".to_string()
                        })),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::visible_width;
    use crate::pty_terminal::{Cell, CellStyle};

    fn row(chars: &str) -> Vec<Cell> {
        chars
            .chars()
            .map(|ch| Cell {
                ch,
                style: CellStyle::default(),
            })
            .collect()
    }

    #[test]
    fn visible_width_keeps_trailing_space_before_cursor() {
        let r = row("ls ");
        // 光标在第 3 列（已输入 ls 空格之后），行尾空格（列 2）算进宽度，
        // 光标列 3 由 ▍ 占位，不再多算一列空白。
        assert_eq!(visible_width(&r, true, 3), 3);
    }

    #[test]
    fn visible_width_does_not_render_grid_padding() {
        let r = row("ls                                                                ");
        assert_eq!(visible_width(&r, false, 0), 2);
    }
}
