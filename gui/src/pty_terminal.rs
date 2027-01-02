//! 每任务的 PTY 会话：伪终端子进程 + 最小 ANSI 终端模拟。
//!
//! 每个任务一个 `PtySession`：PTY 里跑 `xharness agent`（REPL），
//! 键盘输入直接写 PTY，PTY 输出经 [`Terminal`] 解析成字符网格渲染。
//! 进程退出后保留最后的网格并标记 `exited`，调用方显示重启提示。

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use portable_pty::{CommandBuilder, NativePtySystem, PtySize, PtySystem};

/// 单色：默认 / 16 色 / 真彩。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermColor {
    Default,
    Ansi(u8),
    Rgb(u8, u8, u8),
}

/// 单元格样式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellStyle {
    pub fg: TermColor,
    pub bg: TermColor,
    pub bold: bool,
}

impl Default for CellStyle {
    fn default() -> Self {
        Self {
            fg: TermColor::Default,
            bg: TermColor::Default,
            bold: false,
        }
    }
}

/// 一个终端单元格。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub style: CellStyle,
}

impl Cell {
    fn blank() -> Self {
        Self {
            ch: ' ',
            style: CellStyle::default(),
        }
    }
}

/// 行数上限：超出时丢弃最旧的顶行。
const MAX_ROWS: usize = 4000;

/// 解析器状态：正常文本 / ESC 序列 / CSI / OSC 字符串。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Normal,
    Esc,
    Csi,
    Osc,
}

/// 最小 ANSI 终端。
pub struct Terminal {
    pub rows: Vec<Vec<Cell>>,
    pub cols: usize,
    pub cursor_row: usize,
    pub cursor_col: usize,
    /// 当前光标样式（SGR 累积）。
    style: CellStyle,
    /// 滚动区域（含端点的行号）。
    scroll_top: usize,
    scroll_bottom: usize,
    state: State,
    csi_buf: String,
}

impl Terminal {
    /// 新建终端（默认 80x24 字符网格）。
    pub fn new(cols: usize, rows: usize) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        Self {
            rows: vec![vec![Cell::blank(); cols]; rows],
            cols,
            cursor_row: 0,
            cursor_col: 0,
            style: CellStyle::default(),
            scroll_top: 0,
            scroll_bottom: rows - 1,
            state: State::Normal,
            csi_buf: String::new(),
        }
    }

    /// 调整终端尺寸（保持已有内容，超出截断）。
    pub fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.max(1);
        let rows = rows.max(1);
        for row in &mut self.rows {
            row.resize(cols, Cell::blank());
        }
        self.rows.resize(rows, vec![Cell::blank(); cols]);
        self.cols = cols;
        self.cursor_col = self.cursor_col.min(cols - 1);
        self.cursor_row = self.cursor_row.min(rows - 1);
        self.scroll_top = 0;
        self.scroll_bottom = rows - 1;
    }

    /// 送入一段文本（调用方保证是 UTF-8 边界切好的连续文本块）。
    pub fn feed(&mut self, data: &str) {
        for ch in data.chars() {
            self.feed_char(ch);
        }
    }

    fn feed_char(&mut self, ch: char) {
        match self.state {
            State::Normal => match ch {
                '\x1b' => self.state = State::Esc,
                '\r' => self.cursor_col = 0,
                '\n' => self.line_feed(),
                '\x08' => self.cursor_col = self.cursor_col.saturating_sub(1),
                '\t' => {
                    let next = (self.cursor_col / 8 + 1) * 8;
                    self.cursor_col = next.min(self.cols - 1);
                }
                c if !c.is_control() => self.put_char(c),
                _ => {}
            },
            State::Esc => match ch {
                '[' => {
                    self.csi_buf.clear();
                    self.state = State::Csi;
                }
                ']' => self.state = State::Osc,
                _ => self.state = State::Normal,
            },
            State::Csi => {
                if ch.is_ascii_digit() || ch == ';' || ch == '?' || ch == ':' {
                    self.csi_buf.push(ch);
                } else {
                    self.apply_csi(ch);
                    self.state = State::Normal;
                }
            }
            State::Osc => {
                if ch == '\x07' || ch == '\x1b' {
                    self.state = State::Normal;
                }
            }
        }
    }

    fn put_char(&mut self, ch: char) {
        if self.cursor_col >= self.cols {
            self.cursor_col = 0;
            self.line_feed();
        }
        self.rows[self.cursor_row][self.cursor_col] = Cell {
            ch,
            style: self.style,
        };
        self.cursor_col += 1;
    }

    /// 换行：到达滚动区底行时整区上卷。
    fn line_feed(&mut self) {
        if self.cursor_row == self.scroll_bottom {
            self.scroll_up(1);
            return;
        }
        if self.cursor_row + 1 < self.rows.len() {
            self.cursor_row += 1;
        } else {
            self.push_new_row();
        }
    }

    /// 滚动区整体上移一行，底行补空行。
    fn scroll_up(&mut self, n: usize) {
        let top = self.scroll_top.min(self.rows.len().saturating_sub(1));
        let bottom = self.scroll_bottom.min(self.rows.len().saturating_sub(1));
        for _ in 0..n {
            if top <= bottom {
                self.rows.remove(top);
                self.rows.insert(bottom, vec![Cell::blank(); self.cols]);
            }
        }
    }

    /// 底部再追加一行（并淘汰最旧顶行）。
    fn push_new_row(&mut self) {
        self.rows.push(vec![Cell::blank(); self.cols]);
        if self.rows.len() > MAX_ROWS {
            self.rows.remove(0);
            self.cursor_row = self.cursor_row.saturating_sub(1);
        }
        self.cursor_row = self.rows.len() - 1;
    }

    /// 处理 CSI 序列的终止字符。
    fn apply_csi(&mut self, final_ch: char) {
        // 私有模式 CSI（`\x1b[?2004h` 等）：参数以 `?` 开头，整条忽略。
        // 不在这里拦住的话，`?` 会被当成终止符，后面的 `2004h` 漏成普通文本。
        if self.csi_buf.starts_with('?') {
            self.csi_buf.clear();
            return;
        }
        let params: Vec<usize> = if self.csi_buf.is_empty() {
            Vec::new()
        } else {
            self.csi_buf
                .split(';')
                .map(|p| p.parse::<usize>().unwrap_or(0))
                .collect()
        };
        let p = |idx: usize| params.get(idx).copied().unwrap_or(0);
        match final_ch {
            'H' | 'f' => {
                let row = p(0).max(1).min(self.rows.len()) - 1;
                let col = p(1).max(1).min(self.cols) - 1;
                self.cursor_row = row;
                self.cursor_col = col;
            }
            'A' => {
                let n = p(0).max(1);
                self.cursor_row = self.cursor_row.saturating_sub(n);
            }
            'B' => {
                let n = p(0).max(1);
                self.cursor_row = (self.cursor_row + n).min(self.rows.len() - 1);
            }
            'C' => {
                let n = p(0).max(1);
                self.cursor_col = (self.cursor_col + n).min(self.cols - 1);
            }
            'D' => {
                let n = p(0).max(1);
                self.cursor_col = self.cursor_col.saturating_sub(n);
            }
            'J' => {
                let mode = params.first().copied().unwrap_or(0);
                if mode == 2 || mode == 3 {
                    for row in &mut self.rows {
                        for cell in row.iter_mut() {
                            *cell = Cell::blank();
                        }
                    }
                    self.cursor_row = 0;
                    self.cursor_col = 0;
                } else if mode == 0 {
                    self.clear_line_from_cursor();
                    for r in (self.cursor_row + 1)..self.rows.len() {
                        self.rows[r] = vec![Cell::blank(); self.cols];
                    }
                }
            }
            'K' => {
                let mode = params.first().copied().unwrap_or(0);
                match mode {
                    0 => self.clear_line_from_cursor(),
                    1 => {
                        let end = self.cursor_col.min(self.cols - 1);
                        for c in 0..=end {
                            self.rows[self.cursor_row][c] = Cell::blank();
                        }
                    }
                    2 => {
                        self.rows[self.cursor_row] = vec![Cell::blank(); self.cols];
                    }
                    _ => {}
                }
            }
            'r' => {
                let top = p(0).max(1);
                let bottom = if params.len() >= 2 && params[1] > 0 {
                    params[1]
                } else {
                    self.rows.len()
                };
                if top <= bottom && top <= self.rows.len() {
                    self.scroll_top = top - 1;
                    self.scroll_bottom = (bottom - 1).min(self.rows.len() - 1);
                }
            }
            'm' => self.apply_sgr(&params),
            'L' => {
                let n = p(0).max(1);
                for _ in 0..n {
                    if self.cursor_row < self.rows.len() {
                        self.rows.insert(self.cursor_row, vec![Cell::blank(); self.cols]);
                        if self.rows.len() > MAX_ROWS {
                            self.rows.remove(0);
                            self.cursor_row = self.cursor_row.saturating_sub(1);
                        }
                    }
                }
            }
            's' | 'u' => {}
            _ => {}
        }
    }

    fn clear_line_from_cursor(&mut self) {
        let cols = self.cols;
        let row = self.cursor_row;
        if row < self.rows.len() {
            for c in self.cursor_col.min(cols)..cols {
                self.rows[row][c] = Cell::blank();
            }
        }
    }

    /// SGR（选择图形再现）颜色与加粗。
    fn apply_sgr(&mut self, params: &[usize]) {
        if params.is_empty() {
            self.style = CellStyle::default();
            return;
        }
        let mut i = 0;
        while i < params.len() {
            let code = params[i];
            match code {
                0 => self.style = CellStyle::default(),
                1 => self.style.bold = true,
                22 => self.style.bold = false,
                30..=37 => self.style.fg = TermColor::Ansi((code - 30) as u8),
                39 => self.style.fg = TermColor::Default,
                40..=47 => self.style.bg = TermColor::Ansi((code - 40) as u8),
                49 => self.style.bg = TermColor::Default,
                90..=97 => self.style.fg = TermColor::Ansi((code - 90 + 8) as u8),
                100..=107 => self.style.bg = TermColor::Ansi((code - 100 + 8) as u8),
                38 | 48 => {
                    let is_fg = code == 38;
                    if i + 1 < params.len() {
                        match params[i + 1] {
                            2 => {
                                if i + 4 < params.len() {
                                    // 截断到 u8：真彩分量超出 255 时按 255 处理。
                                    let r = params[i + 2].min(255) as u8;
                                    let g = params[i + 3].min(255) as u8;
                                    let b = params[i + 4].min(255) as u8;
                                    let color = TermColor::Rgb(r, g, b);
                                    if is_fg {
                                        self.style.fg = color;
                                    } else {
                                        self.style.bg = color;
                                    }
                                    i += 4;
                                }
                            }
                            5 => {
                                if i + 2 < params.len() {
                                    let n = params[i + 2].min(255) as u8;
                                    let color = TermColor::Ansi(n);
                                    if is_fg {
                                        self.style.fg = color;
                                    } else {
                                        self.style.bg = color;
                                    }
                                    i += 2;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    /// 可见文本（按行拼接，去掉尾部空白行），供测试断言。
    #[allow(dead_code)]
    pub fn visible_text(&self) -> String {
        let mut lines: Vec<String> = self
            .rows
            .iter()
            .map(|row| {
                let s: String = row.iter().map(|c| c.ch).collect();
                s.trim_end().to_string()
            })
            .collect();
        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        lines.join("\n")
    }
}

/// 为 PTY 子进程补 TERM：GUI 进程由 LaunchServices 启动时通常没有 TERM，
/// 返回 `Some("xterm-256color")`；已有有效 TERM 时返回 None（沿用父进程）。
fn pty_term_override(existing: Option<&str>) -> Option<&'static str> {
    match existing {
        Some(t) if !t.is_empty() && t != "dumb" => None,
        _ => Some("xterm-256color"),
    }
}

/// 每任务的 PTY 会话：子进程 + 共享终端网格。
pub struct PtySession {
    /// 共享终端网格（PTY 读线程写入，UI 渲染读取）。
    pub term: Arc<Mutex<Terminal>>,
    /// 子进程是否已退出（读循环结束置位）。
    pub exited: Arc<AtomicBool>,
    /// 写端（键盘输入）。
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    /// 主端句柄（resize 用）。
    #[allow(dead_code)]
    master: Arc<Mutex<Box<dyn portable_pty::MasterPty + Send>>>,
    /// 子进程句柄（kill 用）。
    child: Arc<Mutex<Box<dyn portable_pty::Child + Send + Sync>>>,
    /// 终端尺寸（字符网格）。
    #[allow(dead_code)]
    cols: usize,
    rows: usize,
}

impl PtySession {
    /// 启动 PTY 会话：在 PTY 里运行 `program args...`。
    pub fn spawn(
        program: &str,
        args: &[String],
        cols: usize,
        rows: usize,
        cwd: Option<&std::path::Path>,
    ) -> anyhow::Result<Self> {
        let pty_system = NativePtySystem::default();
        let pair = pty_system
            .openpty(PtySize {
                rows: rows as u16,
                cols: cols as u16,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| anyhow::anyhow!("openpty 失败：{e}"))?;

        let mut cmd = CommandBuilder::new(program);
        for a in args {
            cmd.arg(a);
        }
        // LaunchServices 双击 .app（pkg 安装版）启动的 GUI 没有 TERM 环境变量；
        // PTY 里的 zsh 行编辑器（ZLE）缺 TERM 时无法识别 0x7f 退格，会把它
        // 当成普通键回显为空格（cargo run 从终端启动时继承了 TERM 所以正常）。
        // 给子进程补一个终端类型，使 ZLE 正常绑定 backward-delete-char。
        let term = std::env::var("TERM").unwrap_or_default();
        if let Some(value) = pty_term_override(Some(&term)) {
            cmd.env("TERM", value);
        }
        if let Some(dir) = cwd {
            cmd.cwd(dir);
        }

        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| anyhow::anyhow!("启动 PTY 子进程失败：{e}"))?;

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| anyhow::anyhow!("获取 PTY 读端失败：{e}"))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| anyhow::anyhow!("获取 PTY 写端失败：{e}"))?;

        let term = Arc::new(Mutex::new(Terminal::new(cols, rows)));
        let exited = Arc::new(AtomicBool::new(false));

        let term_for_reader = Arc::clone(&term);
        let exited_for_reader = Arc::clone(&exited);
        std::thread::spawn(move || {
            let mut bytes: Vec<u8> = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        bytes.extend_from_slice(&buf[..n]);
                        // 按 UTF-8 边界切分：保留不完整尾字节，下个 chunk 再拼。
                        let complete = match std::str::from_utf8(&bytes) {
                            Ok(text) => {
                                term_for_reader.lock().unwrap().feed(text);
                                true
                            }
                            Err(e) => {
                                let valid = e.valid_up_to();
                                if valid > 0 {
                                    let text =
                                        String::from_utf8_lossy(&bytes[..valid]).to_string();
                                    term_for_reader.lock().unwrap().feed(&text);
                                }
                                e.error_len().is_none() && valid == bytes.len()
                            }
                        };
                        if complete {
                            bytes.clear();
                        } else {
                            let valid = std::str::from_utf8(&bytes)
                                .map(|_| bytes.len())
                                .unwrap_or_else(|e| e.valid_up_to());
                            bytes.drain(..valid);
                            if bytes.len() > 8 {
                                let text = String::from_utf8_lossy(&bytes).to_string();
                                term_for_reader.lock().unwrap().feed(&text);
                                bytes.clear();
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            exited_for_reader.store(true, Ordering::SeqCst);
        });

        Ok(Self {
            term,
            exited,
            writer: Arc::new(Mutex::new(writer)),
            master: Arc::new(Mutex::new(pair.master)),
            child: Arc::new(Mutex::new(child)),
            cols,
            rows,
        })
    }

    /// 向 PTY 写键盘输入（字节，支持控制字符与 UTF-8）。
    pub fn write(&self, data: &[u8]) {
        if let Ok(mut w) = self.writer.lock() {
            let _ = w.write_all(data);
            let _ = w.flush();
        }
    }

    /// 子进程是否已退出。
    pub fn exited(&self) -> bool {
        self.exited.load(Ordering::SeqCst)
    }

    /// 通知 PTY 窗口尺寸变化。
    #[allow(dead_code)]
    pub fn resize(&self, cols: usize, rows: usize) {
        let cols = cols.max(1);
        let rows = rows.max(1);
        if let Ok(master) = self.master.lock() {
            let _ = master.resize(PtySize {
                rows: rows as u16,
                cols: cols as u16,
                pixel_width: 0,
                pixel_height: 0,
            });
        }
        if let Ok(mut term) = self.term.lock() {
            term.resize(cols, rows);
        }
    }

    /// 终端尺寸。
    #[allow(dead_code)]
    pub fn size(&self) -> (usize, usize) {
        (self.cols, self.rows)
    }

    /// 终止子进程（删任务 / 关闭窗口时调用）。
    pub fn kill(&self) {
        let mut child = self.child.lock().unwrap();
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        // 兜底清理：会话被移除（删任务 / 关窗）时终止子进程树。
        if !self.exited() {
            let mut child = self.child.lock().unwrap();
            let _ = child.kill();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pty_term_override_fills_missing_or_dumb_term() {
        assert_eq!(pty_term_override(None), Some("xterm-256color"));
        assert_eq!(pty_term_override(Some("")), Some("xterm-256color"));
        assert_eq!(pty_term_override(Some("dumb")), Some("xterm-256color"));
        assert_eq!(pty_term_override(Some("xterm-256color")), None);
    }

    #[test]
    fn plain_text_and_newlines() {
        let mut t = Terminal::new(10, 4);
        t.feed("hello\r\nworld");
        assert_eq!(t.visible_text(), "hello\nworld");
    }

    #[test]
    fn sgr_colors_bold_and_reset() {
        let mut t = Terminal::new(20, 2);
        t.feed("\x1b[1;31mred\x1b[0m plain");
        assert!(t.rows[0][0].style.bold);
        assert_eq!(t.rows[0][0].style.fg, TermColor::Ansi(1));
        assert_eq!(t.rows[0][0].ch, 'r');
        let plain = t.rows[0].iter().find(|c| c.ch == 'p').unwrap();
        assert_eq!(plain.style, CellStyle::default());
    }

    #[test]
    fn truecolor_sgr() {
        let mut t = Terminal::new(10, 2);
        t.feed("\x1b[38;2;10;20;30mX");
        assert_eq!(t.rows[0][0].style.fg, TermColor::Rgb(10, 20, 30));
    }

    #[test]
    fn clear_line_and_clear_screen() {
        let mut t = Terminal::new(10, 3);
        t.feed("abcdefghij");
        t.feed("\r\x1b[K");
        assert_eq!(t.rows[0][0].ch, ' ');
        t.feed("\x1b[2J");
        assert_eq!(t.cursor_row, 0);
        assert_eq!(t.cursor_col, 0);
        assert_eq!(t.visible_text(), "");
    }

    #[test]
    fn cursor_position_and_overwrite() {
        let mut t = Terminal::new(10, 3);
        t.feed("\x1b[2;3HXY");
        assert_eq!(t.cursor_row, 1);
        assert_eq!(t.rows[1][2].ch, 'X');
        assert_eq!(t.rows[1][3].ch, 'Y');
    }

    #[test]
    fn scroll_region_scrolls_only_region() {
        let mut t = Terminal::new(5, 4);
        t.feed("top");
        t.feed("\r\n");
        t.feed("\x1b[2;3r");
        t.feed("\x1b[3;1H");
        t.feed("\r\nnew");
        assert_eq!(t.rows[0][0].ch, 't');
        assert_eq!(t.visible_text(), "top\n\nnew".to_string());
    }

    #[test]
    fn private_mode_sequences_are_swallowed() {
        // zsh / bash 的 bracketed paste 开关：`\x1b[?2004h` / `\x1b[?2004l`
        // 必须整条被解析器吃掉，不能把 `2004h` 漏成普通文本。
        let mut t = Terminal::new(20, 2);
        t.feed("\x1b[?2004h");
        t.feed("ls");
        t.feed("\x1b[?2004l");
        assert_eq!(t.visible_text(), "ls");
    }

    #[test]
    fn backspace_and_tab() {
        let mut t = Terminal::new(20, 2);
        t.feed("ab\x08c");
        assert_eq!(t.visible_text(), "ac");
        t.feed("\r\n\tx");
        assert_eq!(t.rows[1][8].ch, 'x');
    }

    #[test]
    fn resize_keeps_content() {
        let mut t = Terminal::new(10, 3);
        t.feed("hello");
        t.resize(20, 5);
        assert_eq!(t.cols, 20);
        assert_eq!(t.rows.len(), 5);
        assert_eq!(t.visible_text(), "hello");
    }

    #[test]
    fn space_is_stored_in_grid() {
        let mut t = Terminal::new(10, 2);
        t.feed("ls ");
        // 行尾空格必须保留在第 2 列（渲染层按列裁剪，不能 trim 掉）。
        assert_eq!(t.rows[0][0].ch, 'l');
        assert_eq!(t.rows[0][1].ch, 's');
        assert_eq!(t.rows[0][2].ch, ' ');
    }

    /// PTY 测试用：HOME 是进程级全局，app_state 测试会把它改到临时目录
    /// （portable-pty spawn 时用 HOME 作 cwd，目录失效就报 ENOENT）。
    /// 这里统一锁住并指回真实用户目录。
    fn pty_test_guard() -> (std::sync::MutexGuard<'static, ()>, String) {
        let guard = crate::app_state::tests::HOME_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let real_home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
        let stable = std::path::PathBuf::from(&real_home);
        if !stable.is_dir() {
            unsafe { std::env::set_var("HOME", "/tmp") };
        }
        (guard, real_home)
    }

    #[test]
    fn pty_roundtrip_echo_process() {
        let (_guard, _home) = pty_test_guard();
        let session = PtySession::spawn("/bin/cat", &[], 80, 24, None).expect("启动 cat PTY");
        session.write(b"hello\r\n");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let text = session.term.lock().unwrap().visible_text();
            if text.contains("hello") {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "PTY 回显超时，当前屏幕：{:?}",
                text
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        // 退出进程：写入 Ctrl-D 让 cat 结束。
        session.write(&[0x04]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !session.exited() {
            assert!(std::time::Instant::now() < deadline, "cat 未退出");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(session.exited());
    }

    #[test]
    fn pty_exit_is_detected() {
        let (_guard, _home) = pty_test_guard();
        let session = PtySession::spawn("/bin/echo", &["done".to_string()], 40, 10, None)
            .expect("启动 echo PTY");
        // 先等输出落盘再等退出：并发测试压满机器时读线程可能先置 exited
        // 标志而后被调度，直接断言可见文本会偶发失败。
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if session.exited() && session.term.lock().unwrap().visible_text().contains("done") {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "echo 未输出 done 或未退出");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(session.exited());
        assert!(session.term.lock().unwrap().visible_text().contains("done"));
    }
}
