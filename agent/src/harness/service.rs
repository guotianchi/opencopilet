//! 常驻 Harness 服务管理器（GUI 用）：拉起 `--serve` 子进程、ping 健康检查、
//! 崩溃重启（带退避）、退出清理。
//!
//! 与 [`HarnessSubprocess`]（CLI 每请求子进程）的区别：服务长期存活，
//! chat 与 task.* 管理动作共用同一 stdio 通道，按请求 id 关联回传。

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::Receiver;
use std::time::Duration;

use anyhow::{Context, Result};

use super::protocol::{parse_event_line, ChatRequest, HarnessEvent};
use super::subprocess::{ensure_venv, find_uv, harness_dir};

/// 单次事件读取的结果（带超时的轮询）。
#[derive(Debug)]
pub enum EventPoll {
    /// 超时窗口内收到结果：`Ok(Some(ev))` 事件 / `Ok(None)` 服务退出（EOF）/ `Err` IO 或解析错误。
    Event(Result<Option<HarnessEvent>>),
    /// 超时窗口内无事件（调用方可回头检查取消标志等）。
    Timeout,
}

/// 事件通道负载（读线程 → 调用方）。
type EventItem = Result<Option<HarnessEvent>>;

/// 常驻服务。
pub struct HarnessService {
    child: Child,
    stdin: std::process::ChildStdin,
    /// 事件接收端（后台读线程逐行解析 stdout 后投递；Drop 时读线程随之退出）。
    event_rx: Receiver<EventItem>,
    /// 连续重启退避状态（期 3 简化：由调用方决定重启，本结构只负责单实例）。
    pub restart_backoff: Duration,
}

impl HarnessService {
    /// 启动常驻服务（cwd = harness/，`uv run python -m opencopilet_harness --serve`）。
    pub fn start() -> Result<Self> {
        let dir = harness_dir();
        ensure_venv(&dir)?;
        // GUI 从 Finder 双击启动时 PATH 常缺 /usr/local/bin，须用 find_uv() 定位
        // 到 postinstall 安装的 uv（PATH 或 /usr/local/bin/uv、/usr/local/uv）。
        let uv = find_uv().with_context(|| "未检测到 uv")?;
        let mut child = Command::new(&uv)
            .args(["run", "python", "-m", "opencopilet_harness", "--serve"])
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| {
                format!(
                    "启动 Harness 常驻服务失败（cwd={}）；请确认 uv 已安装且 harness 依赖已安装（cd harness && uv sync）",
                    dir.display()
                )
            })?;
        let stdin = child.stdin.take().context("缺少服务 stdin")?;
        let stdout = child.stdout.take().context("缺少服务 stdout")?;
        // stdout 专用读线程：read_line 阻塞在独立线程，调用方经带超时的
        // channel 轮询事件，等待期间可以回头检查取消标志（停止按钮）。
        let (event_tx, event_rx) = std::sync::mpsc::channel::<EventItem>();
        std::thread::Builder::new()
            .name("harness-event-reader".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) => break, // EOF：服务退出
                        Ok(_) => {
                            let item = parse_event_line(line.trim()).map(Some);
                            if event_tx.send(item).is_err() {
                                break; // 接收端已丢弃
                            }
                        }
                        Err(e) => {
                            let _ = event_tx.send(Err(anyhow::Error::new(e).context("读取服务输出失败")));
                            break;
                        }
                    }
                }
            })
            .context("启动事件读线程失败")?;
        Ok(Self {
            child,
            stdin,
            event_rx,
            restart_backoff: Duration::from_secs(1),
        })
    }

    /// 发送一行请求（chat 或管理动作）。
    pub fn send(&mut self, req: &ChatRequest) -> Result<()> {
        let line = req.to_line()?;
        writeln!(self.stdin, "{line}").context("写入请求失败（服务可能已退出）")?;
        self.stdin.flush().context("刷新服务 stdin 失败")?;
        Ok(())
    }

    /// 读取下一个事件行；EOF 返回 None（阻塞语义，兼容既有调用方）。
    pub fn next_event(&mut self) -> Result<Option<HarnessEvent>> {
        self.event_rx
            .recv()
            .unwrap_or_else(|_| Ok(None)) // 所有发送端已退出 = 服务 EOF
    }

    /// 取走事件接收端（多路复用改造：分发线程接管事件流后，调用方不再
    /// 经由本结构的 poll_event 收事件；此方法只可调用一次）。
    pub fn take_event_rx(&mut self) -> Receiver<EventItem> {
        std::mem::replace(
            &mut self.event_rx,
            std::sync::mpsc::channel().1, // 占位接收端：后续 poll 永远超时
        )
    }

    /// 带超时读取一个事件：`Event(..)` 收到结果，`Timeout` 窗口内无事件。
    ///
    /// GUI 会话线程用它实现「等待事件 + 周期性检查取消标志」。
    pub fn poll_event(&mut self, timeout: Duration) -> EventPoll {
        match self.event_rx.recv_timeout(timeout) {
            Ok(item) => EventPoll::Event(item),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => EventPoll::Timeout,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => EventPoll::Event(Ok(None)),
        }
    }

    /// 发送管理动作并等待对应 result 事件（跳过过程事件与其它请求的事件）。
    pub fn manage(&mut self, req: ChatRequest, timeout: Duration) -> Result<HarnessEvent> {
        self.send(&req)?;
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                anyhow::bail!("管理动作超时（{timeout:?}）");
            }
            match self.poll_event(remaining) {
                EventPoll::Event(item) => match item? {
                    Some(ev) if ev.kind == "result" || ev.kind == "error" => {
                        if ev.id == req.id {
                            return Ok(ev);
                        }
                        continue; // 其它请求的事件
                    }
                    Some(_) => continue,
                    None => anyhow::bail!("Harness 服务意外退出"),
                },
                // 窗口内无事件：循环顶部按 deadline 重新计算剩余时间。
                EventPoll::Timeout => {}
            }
        }
    }

    /// ping 健康检查；服务存活且响应时返回 true。
    pub fn ping(&mut self) -> bool {
        let req = ChatRequest::manage(
            format!("ping-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()),
            "ping",
            None,
        );
        self.manage(req, Duration::from_secs(5)).is_ok()
    }

    /// 发送确认回传（confirm_response 行）。
    pub fn send_confirm_response(&mut self, req_id: &str, confirm_id: &str, allow: bool) -> Result<()> {
        let line = serde_json::json!({
            "type": "confirm_response",
            "id": req_id,
            "confirm_id": confirm_id,
            "allow": allow,
        });
        writeln!(self.stdin, "{line}").context("写入确认回传失败（服务可能已退出）")?;
        self.stdin.flush().context("刷新服务 stdin 失败")?;
        Ok(())
    }

    /// 发送取消指令（cancel 行）：请求 Python 侧中止指定请求的执行流。
    ///
    /// Python 侧在事件循环边界协作式响应：置取消标志，执行线程在下一个
    /// stream chunk 边界抛出中止异常，静默退出（不发 done/error）。
    pub fn send_cancel(&mut self, req_id: &str) -> Result<()> {
        let line = serde_json::json!({
            "type": "cancel",
            "id": req_id,
        });
        writeln!(self.stdin, "{line}").context("写入取消指令失败（服务可能已退出）")?;
        self.stdin.flush().context("刷新服务 stdin 失败")?;
        Ok(())
    }

    /// 等待子进程退出（返回是否正常退出）。
    pub fn wait(&mut self) -> bool {
        matches!(self.child.wait(), Ok(status) if status.success())
    }

    /// 子进程是否仍在运行（非阻塞；已退出时顺带回收 zombie）。
    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for HarnessService {
    fn drop(&mut self) {
        // 关 stdin 让读循环 EOF 退出；再杀进程兜底。
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
