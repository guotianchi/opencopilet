//! 子进程宿主：spawn `uv run python -m opencopilet_harness`，收发事件行。
//!
//! CLI 每次请求一个子进程（接受冷启动）；GUI 常驻服务在 service.rs（期 3）。

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result};

use super::protocol::{parse_event_line, ChatRequest, HarnessEvent};

/// harness/ 目录的定位：优先环境变量，否则假定与 agent crate 同级（仓库根/harness）。
pub fn harness_dir() -> std::path::PathBuf {
    if let Ok(dir) = std::env::var("OPENCOPILET_HARNESS_DIR") {
        return std::path::PathBuf::from(dir);
    }
    // env!("CARGO_MANIFEST_DIR") = <repo>/agent；harness 与其同级。
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap_or(std::path::Path::new("."))
        .join("harness")
}

/// 自动引导：harness/.venv 缺失时跑 `uv sync --frozen`。
///
/// uv 不存在时返回带安装指引的错误。幂等：.venv 已存在则跳过。
pub fn ensure_venv(dir: &std::path::Path) -> Result<()> {
    if dir.join(".venv").exists() {
        return Ok(());
    }
    let has_uv = Command::new("uv")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok();
    if !has_uv {
        anyhow::bail!(
            "未检测到 uv（Python 依赖管理器）。请先安装：curl -LsSf https://astral.sh/uv/install.sh | sh，然后在 {} 目录执行 uv sync",
            dir.display()
        );
    }
    let status = Command::new("uv")
        .args(["sync", "--frozen"])
        .current_dir(dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("执行 uv sync 失败")?;
    if !status.success() {
        anyhow::bail!(
            "uv sync 失败（exit {status}）；请在 {} 目录手动执行 uv sync 查看详细错误",
            dir.display()
        );
    }
    Ok(())
}

/// 子进程宿主。
pub struct HarnessSubprocess {
    pub(crate) child: Child,
    pub(crate) stdin: std::process::ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
}

impl HarnessSubprocess {
    /// 启动 Python 子进程（cwd = harness/，环境经 uv run 解析）。
    pub fn spawn() -> Result<Self> {
        let dir = harness_dir();
        ensure_venv(&dir)?;
        let mut child = Command::new("uv")
            .args(["run", "python", "-m", "opencopilet_harness"])
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| {
                format!(
                    "启动 Python harness 失败（cwd={}）；请确认 uv 已安装且 harness 依赖已安装（cd harness && uv sync）",
                    dir.display()
                )
            })?;
        let stdin = child
            .stdin
            .take()
            .context("缺少子进程 stdin")?;
        let stdout = child
            .stdout
            .take()
            .context("缺少子进程 stdout")?;
        Ok(Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
        })
    }

    /// 发送一行请求。
    pub fn send(&mut self, req: &ChatRequest) -> Result<()> {
        let line = req.to_line()?;
        writeln!(self.stdin, "{line}").context("写入请求失败（子进程可能已退出）")?;
        self.stdin.flush().context("刷新 stdin 失败")?;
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

    /// 等待直到 done/error 事件（或 EOF/超时）。返回最终事件。
    pub fn wait_done(&mut self, req_id: &str, timeout: Duration) -> Result<HarnessEvent> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if std::time::Instant::now() > deadline {
                anyhow::bail!("执行超时（{:?}）", timeout);
            }
            match self.next_event()? {
                Some(ev) if ev.kind == "done" || ev.kind == "error" => {
                    if !req_id.is_empty() && ev.id != req_id {
                        continue; // 其它请求的事件（常驻模式下可能混流）
                    }
                    return Ok(ev);
                }
                Some(_) => continue, // 过程事件由调用方在事件循环里处理
                None => anyhow::bail!("Python 进程意外退出（未收到 done/error）"),
            }
        }
    }

    /// 发送确认回传（confirm.py 桥的 stdin 输入）。
    pub fn send_confirm_response(
        &mut self,
        req_id: &str,
        confirm_id: &str,
        allow: bool,
    ) -> Result<()> {
        let line = serde_json::json!({
            "type": "confirm_response",
            "id": req_id,
            "confirm_id": confirm_id,
            "allow": allow,
        });
        writeln!(self.stdin, "{line}").context("写入确认回传失败（子进程可能已退出）")?;
        self.stdin.flush().context("刷新 stdin 失败")?;
        Ok(())
    }

    /// 等待子进程退出。
    pub fn wait(&mut self) -> Result<()> {
        let status = self.child.wait().context("等待子进程退出失败")?;
        if status.success() {
            Ok(())
        } else {
            anyhow::bail!("Python 进程异常退出：{status}")
        }
    }
}

impl Drop for HarnessSubprocess {
    fn drop(&mut self) {
        // 先关 stdin 让读线程收尾，再杀进程防悬挂。
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
