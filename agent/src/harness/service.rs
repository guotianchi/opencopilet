//! 常驻 Harness 服务管理器（GUI 用）：拉起 `--serve` 子进程、ping 健康检查、
//! 崩溃重启（带退避）、退出清理。
//!
//! 与 [`HarnessSubprocess`]（CLI 每请求子进程）的区别：服务长期存活，
//! chat 与 task.* 管理动作共用同一 stdio 通道，按请求 id 关联回传。

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result};

use super::protocol::{parse_event_line, ChatRequest, HarnessEvent};
use super::subprocess::{ensure_venv, harness_dir};

/// 常驻服务。
pub struct HarnessService {
    child: Child,
    stdin: std::process::ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
    /// 连续重启退避状态（期 3 简化：由调用方决定重启，本结构只负责单实例）。
    pub restart_backoff: Duration,
}

impl HarnessService {
    /// 启动常驻服务（cwd = harness/，`uv run python -m opencopilet_harness --serve`）。
    pub fn start() -> Result<Self> {
        let dir = harness_dir();
        ensure_venv(&dir)?;
        let mut child = Command::new("uv")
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
        Ok(Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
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

    /// 读取下一个事件行；EOF 返回 None。
    pub fn next_event(&mut self) -> Result<Option<HarnessEvent>> {
        let mut line = String::new();
        let n = self.stdout.read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        Ok(Some(parse_event_line(line.trim())?))
    }

    /// 发送管理动作并等待对应 result 事件（跳过过程事件与其它请求的事件）。
    pub fn manage(&mut self, req: ChatRequest, timeout: Duration) -> Result<HarnessEvent> {
        self.send(&req)?;
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if std::time::Instant::now() > deadline {
                anyhow::bail!("管理动作超时（{timeout:?}）");
            }
            match self.next_event()? {
                Some(ev) if ev.kind == "result" || ev.kind == "error" => {
                    if ev.id == req.id {
                        return Ok(ev);
                    }
                    continue; // 其它请求的事件
                }
                Some(_) => continue,
                None => anyhow::bail!("Harness 服务意外退出"),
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

    /// 等待子进程退出（返回是否正常退出）。
    pub fn wait(&mut self) -> bool {
        matches!(self.child.wait(), Ok(status) if status.success())
    }
}

impl Drop for HarnessService {
    fn drop(&mut self) {
        // 关 stdin 让读循环 EOF 退出；再杀进程兜底。
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
