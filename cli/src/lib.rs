//! OpenCopilet：配置大模型、连接 MCP 服务、通过 CLI 或 agent 操作工具。
//!
//! `run()` 是库入口，GUI 复用同一套 clap 命令处理；二进制只是薄封装。

use anyhow::{Context, ensure};
use clap::{Parser, Subcommand};

/// 库对外的结果别名。
pub type Result = anyhow::Result<()>;
use opencopilet_common::config::{self, McpServerConfig, ModelConfig};
use opencopilet_mcp::manager::McpManager;
use std::io::{self, Write};
use std::time::Duration;

#[derive(Debug, Parser)]
#[command(name = "opencopilet", version, about = "OpenCopilet-Harness")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

/// 库入口：解析参数并执行对应子命令，供二进制与 GUI 复用。
///
/// 输出写入进程 stdout/stderr；需要捕获输出时用 [`run_with_output`]。
pub async fn run<I, T>(args: I) -> Result
where
    I: IntoIterator<Item = T>,
    T: Into<String> + Clone,
{
    run_with_output(args, &mut io::stdout(), &mut io::stderr()).await
}

/// 库入口（可捕获输出）：stdout/stderr 分别写入给定 writer。
///
/// GUI 的 CLI 页签在后台线程调用此入口并把文本回显到界面。
pub async fn run_with_output<I, T, O, E>(args: I, out: &mut O, err: &mut E) -> Result
where
    I: IntoIterator<Item = T>,
    T: Into<String> + Clone,
    O: Write,
    E: Write,
{
    let mut argv: Vec<String> = vec!["opencopilet".to_string()];
    argv.extend(args.into_iter().map(Into::into));
    // 用 try_parse_from：parse_from 在解析失败/--help 时会 exit 整个进程，
    // GUI 调用路径上会表现为整个窗口闪退。
    let cli = match Cli::try_parse_from(argv) {
        Ok(cli) => cli,
        Err(e) => {
            let text = e.render().to_string();
            if matches!(
                e.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) {
                writeln!(out, "{text}")?;
                return Ok(());
            }
            write!(err, "{text}")?;
            anyhow::bail!("命令解析失败（用法见上方提示）");
        }
    };
    dispatch(cli, out, err).await
}

async fn dispatch(cli: Cli, out: &mut dyn Write, err: &mut dyn Write) -> Result {
    match cli.command {
        Command::Model { action } => handle_model(action, out),
        Command::Mcp { action } => handle_mcp(action, out),
        Command::Tool { action } => handle_tool(ToolArgs { action }, out).await,
        Command::Agent { prompt, model, mode } => {
            handle_agent(
                AgentArgs {
                    prompt,
                    model,
                    mode,
                },
                out,
                err,
            )
            .await
        }
        Command::Shell => handle_shell(out, err),
        Command::Mode { value } => handle_mode(value, out),
        Command::Uninstall => handle_uninstall(out),
    }
}

/// 卸载 OpenCopilet：以 sudo 删除 .pkg 安装的 GUI/CLI/harness/uv 及 pkg 收据。
///
/// 保留用户数据 `~/.config/opencopilet`。若用户非 root，会提示输入管理员密码。
/// 关键：sudo 需要终端 TTY 才能弹出密码提示，因此这里用继承 stdio 的子进程
/// （而非 .output() 捕获管道），否则 sudo 因无 TTY 静默失败，卸载会"假成功"。
fn handle_uninstall(out: &mut dyn Write) -> Result {
    let targets = [
        "/Applications/OpenCopilet.app",
        "/usr/local/bin/opencopilet",
        "/usr/local/bin/uv",
        "/usr/local/bin/uvx",
        "/usr/local/uv",
        "/usr/local/uvx",
        "/usr/local/env",
        "/usr/local/env.fish",
        "/usr/local/share/opencopilet",
    ];
    // 非 root 时通过 sudo 提权（会提示输入管理员密码）。
    // 用绝对路径 /usr/bin/id：osascript `with administrator privileges` 的受限环境 PATH
    // 常不含 id；若用裸 `id`，.output() 会失败 → is_root 误判 false → 走 sudo，而 sudo
    // 在无 TTY 的 osascript 环境会卡住等密码，卸载永远不完成。用绝对路径确保正确识别 root。
    let is_root = std::process::Command::new("/usr/bin/id")
        .arg("-u")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim() == "0")
        .unwrap_or(false);
    writeln!(out, "卸载 OpenCopilet（删除安装文件与 pkg 收据，保留 ~/.config/opencopilet）")?;
    let _ = out.flush();
    let mut failed = 0;
    // 执行 `sudo <bin> <args...>`（非 root）或 `<bin> <args...>`（root）。
    // 继承 stdio：sudo 才能拿到终端 TTY 弹密码提示；用绝对路径 /bin/rm、/usr/sbin/pkgutil
    // 绕开环境里可能的 safe-delete 等 rm 包装。失败记录不中断，避免"假成功"。
    for path in targets {
        let st = if is_root {
            std::process::Command::new("/bin/rm").args(["-rf", path]).status()
        } else {
            std::process::Command::new("sudo").arg("/bin/rm").args(["-rf", path]).status()
        };
        match st {
            Ok(status) if status.success() => {}
            Ok(status) => {
                writeln!(out, "  删除失败 {path}（rm exit {status}）")?;
                failed += 1;
            }
            Err(e) => {
                writeln!(out, "  无法执行 rm 删除 {path}：{e}")?;
                failed += 1;
            }
        }
    }
    // 移除 pkg 收据（若通过 .pkg 安装过）；用绝对路径绕开环境里可能的 safe-delete 包装。
    let forget = if is_root {
        std::process::Command::new("/usr/sbin/pkgutil").arg("--forget").arg("com.tianruan.opencopilet").status()
    } else {
        std::process::Command::new("sudo").arg("/usr/sbin/pkgutil").arg("--forget").arg("com.tianruan.opencopilet").status()
    };
    match forget {
        Ok(status) if status.success() => {
            writeln!(out, "已移除 pkg 收据 com.tianruan.opencopilet")?;
        }
        Ok(status) => {
            writeln!(out, "  移除收据失败（pkgutil exit {status}）")?;
            failed += 1;
        }
        Err(e) => {
            writeln!(out, "  无法执行 pkgutil：{e}")?;
            failed += 1;
        }
    }
    if failed == 0 {
        writeln!(out, "完成：OpenCopilet 已卸载。")?;
        writeln!(out, "保留的用户数据：~/.config/opencopilet（如需一并删除：rm -rf ~/.config/opencopilet）")?;
    } else {
        writeln!(out, "卸载未完成：{failed} 项删除失败，请检查上述输出后重试。")?;
    }
    Ok(())
}

/// 执行模式名称的合法值（CLI 侧）。
const MODE_IDS: [&str; 3] = ["fast", "auto", "extreme"];

/// 设置默认执行模式（写入 config.toml 的 `execution_mode`）。
///
/// - 无参数：显示当前默认模式（未设置则视为 auto）。
/// - 带参数：校验合法值（fast/auto/extreme），写入并保存；非法值报错且不写盘。
fn handle_mode(value: Option<String>, out: &mut dyn Write) -> Result {
    let path = config::config_path().context("读取配置路径失败")?;
    handle_mode_at(&path, value, out)
}

/// `handle_mode` 的核心（可传入配置路径，便于测试）。
fn handle_mode_at(path: &std::path::Path, value: Option<String>, out: &mut dyn Write) -> Result {
    let mut cfg = config::load_from(path).context("加载配置失败")?;
    match value {
        None => {
            let cur = normalize_mode(cfg.execution_mode.as_deref().unwrap_or("auto"));
            writeln!(out, "当前默认执行模式：{}（{}）", cur, mode_label(&cur))?;
            writeln!(out, "用法：opencopilet mode <fast|auto|extreme>（极速 / 自动 / 极致）")?;
            Ok(())
        }
        Some(requested) => {
            let trimmed = requested.trim().to_ascii_lowercase();
            if !MODE_IDS.contains(&trimmed.as_str()) {
                anyhow::bail!(
                    "未知执行模式 '{requested}'，可用：fast（极速）/ auto（自动）/ extreme（极致）"
                );
            }
            cfg.execution_mode = Some(trimmed.clone());
            config::save_to(path, &cfg).context("保存配置失败")?;
            writeln!(
                out,
                "已设置默认执行模式：{}（{}）（agent 未传 --mode 时生效）",
                trimmed,
                mode_label(&trimmed)
            )?;
            Ok(())
        }
    }
}

/// 执行模式（CLI 侧显示名与语义）。
///
/// 语义复用 harness 现有 `execution_mode`：`fast` 跳过路由直入 react_direct，
/// `auto` 由 router 判定，`extreme` 跳过路由直入 planner。
const EXECUTION_MODES: [(&str, &str); 3] = [
    ("fast", "极速"),
    ("auto", "自动"),
    ("extreme", "极致"),
];

/// 归一化执行模式：非法值回落 `auto`。
fn normalize_mode(mode: &str) -> String {
    let trimmed = mode.trim().to_ascii_lowercase();
    if EXECUTION_MODES.iter().any(|(id, _)| *id == trimmed) {
        trimmed
    } else {
        "auto".to_string()
    }
}

/// 执行模式显示名（未知值视为 auto）。
fn mode_label(mode: &str) -> &'static str {
    EXECUTION_MODES
        .iter()
        .find(|(id, _)| *id == mode)
        .map(|(_, label)| *label)
        .unwrap_or("自动")
}

/// 解析 `:model` 命令的请求模型名：命中配置返回 Some(新 ModelSpec)，未命中 None。
///
/// 纯函数（不打印），供 REPL 分支与单测复用。
fn resolve_model_switch(
    cfg: &config::Config,
    requested: &str,
) -> Option<opencopilet_agent::harness::ModelSpec> {
    cfg.model_by_name(requested.trim()).map(|m| {
        opencopilet_agent::harness::ModelSpec {
            name: m.name.clone(),
            base_url: m.base_url.clone(),
            api_key: m.api_key.clone(),
        }
    })
}

#[derive(Debug, Subcommand)]
enum Command {
    /// 模型管理：增加 / 删除 / 设默认 / 列表
    Model {
        #[command(subcommand)]
        action: ModelAction,
    },
    /// MCP 服务管理：新增 / 编辑配置文件 / 删除 / 列表
    Mcp {
        #[command(subcommand)]
        action: McpAction,
    },
    /// 查看或调用工具
    Tool {
        #[command(subcommand)]
        action: ToolAction,
    },
    /// 自然语言对话（单次提问或 REPL）
    Agent {
        /// 单次提问；省略则进入 REPL
        prompt: Option<String>,
        /// 使用的模型名（缺省取默认模型）
        #[arg(long)]
        model: Option<String>,
        /// 执行模式：fast（极速）/ auto（自动）/ extreme（极致）；缺省 auto
        #[arg(long)]
        mode: Option<String>,
    },
    /// 进入交互 shell（缺省 $SHELL -l）
    Shell,
    /// 查看或设置默认 Agent 执行模式（极速 / 自动 / 极致）
    Mode {
        /// fast（极速）/ auto（自动）/ extreme（极致）；省略则显示当前默认
        value: Option<String>,
    },
    /// 卸载 OpenCopilet：删除安装文件与 pkg 收据（保留用户数据）
    Uninstall,
}

/// 模型管理：add / remove / use / list。
#[derive(Debug, Subcommand)]
enum ModelAction {
    /// 新增一个模型（同名已存在则报错）
    Add {
        /// 模型名（如 gpt-4o-mini）
        name: String,
        /// API 根地址
        #[arg(long)]
        base_url: String,
        /// API 密钥
        #[arg(long)]
        api_key: String,
    },
    /// 按名删除模型
    Remove {
        name: String,
    },
    /// 修改默认模型（agent 省略 --model 时使用）
    Use {
        name: String,
    },
    /// 查看模型列表（* 标记默认）
    List,
}

/// MCP 服务管理：add / edit / remove / list。
#[derive(Debug, Subcommand)]
enum McpAction {
    /// 新增一个 MCP 服务（已存在则报错，改用 edit）
    Add {
        /// 服务名（如 github）
        name: String,
        /// MCP 服务 URL
        #[arg(long)]
        url: String,
        /// Bearer token（PAT），可空
        #[arg(long, default_value = "")]
        token: String,
    },
    /// 在系统编辑器中打开 mcp.json 直接编辑全部服务
    Edit,
    /// 按名删除 MCP 服务
    Remove {
        name: String,
    },
    /// 列出全部 MCP 服务
    List,
}

#[derive(Debug, clap::Args)]
struct ToolArgs {
    #[command(subcommand)]
    action: ToolAction,
}

#[derive(Debug, Subcommand)]
enum ToolAction {
    /// 查看当前可用的全部工具（所有已配置 MCP 服务 + 本地工具）
    List {
        /// 可选：只看某个 MCP 服务的工具
        server: Option<String>,
    },
    /// 调用工具
    Call {
        /// MCP 服务名
        server: String,
        /// 工具名
        name: String,
        /// JSON 参数
        #[arg(long, default_value = "{}")]
        input: String,
    },
}

#[derive(Debug, clap::Args)]
struct AgentArgs {
    /// 单次提问；省略则进入 REPL
    prompt: Option<String>,
    /// 使用的模型名（缺省取默认模型）
    #[arg(long)]
    model: Option<String>,
    /// 执行模式：fast（极速）/ auto（自动）/ extreme（极致）；缺省 auto
    mode: Option<String>,
}

/// agent：经 Python Deep Agents Harness 执行（单次或 REPL）。
async fn handle_agent(args: AgentArgs, out: &mut dyn Write, err: &mut dyn Write) -> Result {
    let cfg = config::load().context("加载配置失败")?;
    let mcp_file = config::load_mcp_servers().context("加载 MCP 配置失败")?;
    // 按名选模型；未指定或未命中时回落第一个。
    let model = match args.model.as_deref() {
        Some(name) => {
            let found = cfg
                .model_by_name(name)
                .cloned()
                .with_context(|| {
                    let available: Vec<&str> =
                        cfg.models.iter().map(|m| m.name.as_str()).collect();
                    format!(
                        "未找到模型 '{name}'，可用模型：{}",
                        if available.is_empty() {
                            "（尚未配置任何模型）".to_string()
                        } else {
                            available.join(", ")
                        }
                    )
                })?;
            writeln!(err, "使用模型 '{name}'")?;
            found
        }
        None => cfg.active_model().cloned()
            .context("尚未配置大模型，请先运行 opencopilet model add 添加模型")?,
    };
    ensure!(
        !model.name.trim().is_empty(),
        "尚未配置 model，请先运行 opencopilet model add <name> --base-url <url> --api-key <key>"
    );

    let mut model_spec = opencopilet_agent::harness::ModelSpec {
        name: model.name,
        base_url: model.base_url,
        api_key: model.api_key,
    };
    let mcp_specs: Vec<opencopilet_agent::harness::McpServerSpec> = mcp_file
        .mcp_servers
        .iter()
        .map(|(name, entry)| opencopilet_agent::harness::McpServerSpec {
            name: name.clone(),
            url: entry.url.clone(),
            headers: entry.headers.clone(),
        })
        .collect();
    let dangerous = vec![
        "write_file".to_string(),
        "shell".to_string(),
        "browser_click".to_string(),
        "browser_type".to_string(),
    ];
    let workspace_root = std::env::current_dir().context("读取当前目录失败")?;

    let mut sub = opencopilet_agent::harness::HarnessSubprocess::spawn()?;
    let mut history: Vec<opencopilet_agent::harness::ChatMessage> = Vec::new();
    let mut mode = normalize_mode(
        args.mode
            .as_deref()
            .or(cfg.execution_mode.as_deref())
            .unwrap_or("auto"),
    );

    match args.prompt {
        Some(prompt) => {
            history.push(opencopilet_agent::harness::ChatMessage {
                role: "user".into(),
                content: prompt,
            });
            harness_chat(
                &mut sub,
                &model_spec,
                &history,
                &workspace_root.to_string_lossy(),
                &mcp_specs,
                &dangerous,
                &mode,
                out,
                err,
            )?;
        }
        // REPL：历史在 Rust 侧内存维护，每轮全量回放。
        None => {
            writeln!(
                out,
                "进入交互模式（执行模式：{} {}；模型：{}），输入 :mode <fast|auto|extreme> 切换模式，:model <name> 切换模型，:shell 进入 shell，:quit / :exit / :q 退出，Ctrl-D 结束。",
                mode,
                mode_label(&mode),
                model_spec.name
            )?;
            let _ = out.flush();
            loop {
                print!("> ");
                let _ = io::stdout().flush();
                let mut line = String::new();
                match io::stdin().read_line(&mut line) {
                    Ok(0) => {
                        println!();
                        break;
                    }
                    Ok(_) => {}
                    Err(e) => return Err(e).context("读取 REPL 输入失败"),
                }
                let input = line.trim();
                if input.is_empty() {
                    continue;
                }
                if matches!(input, ":quit" | ":exit" | ":q") {
                    break;
                }
                if input == ":mode" {
                    writeln!(
                        out,
                        "当前执行模式：{}（{}）。用法：:mode <fast|auto|extreme>",
                        mode,
                        mode_label(&mode)
                    )?;
                    continue;
                }
                if let Some(rest) = input.strip_prefix(":mode ") {
                    let requested = rest.trim();
                    let normalized = normalize_mode(requested);
                    if !EXECUTION_MODES.iter().any(|(id, _)| *id == requested.to_ascii_lowercase()) {
                        writeln!(
                            out,
                            "未知执行模式 '{}'，已回落 auto。可用：fast / auto / extreme",
                            requested
                        )?;
                    }
                    mode = normalized;
                    writeln!(out, "已切换执行模式：{}（{}）", mode, mode_label(&mode))?;
                    continue;
                }
                if input == ":shell" {
                    handle_shell(out, err)?;
                    continue;
                }
                if input == ":model" {
                    let available: Vec<&str> =
                        cfg.models.iter().map(|m| m.name.as_str()).collect();
                    writeln!(
                        out,
                        "当前模型：{}。用法：:model <name>。可用：{}",
                        model_spec.name,
                        if available.is_empty() {
                            "（尚未配置任何模型）".to_string()
                        } else {
                            available.join(", ")
                        }
                    )?;
                    continue;
                }
                if let Some(rest) = input.strip_prefix(":model ") {
                    let requested = rest.trim();
                    match resolve_model_switch(&cfg, requested) {
                        Some(new_spec) => {
                            model_spec = new_spec;
                            writeln!(out, "已切换模型：{}", model_spec.name)?;
                        }
                        None => {
                            let available: Vec<&str> =
                                cfg.models.iter().map(|m| m.name.as_str()).collect();
                            writeln!(
                                out,
                                "未找到模型 '{}'，当前仍为 {}。可用：{}",
                                requested,
                                model_spec.name,
                                if available.is_empty() {
                                    "（尚未配置任何模型）".to_string()
                                } else {
                                    available.join(", ")
                                }
                            )?;
                        }
                    }
                    continue;
                }

                history.push(opencopilet_agent::harness::ChatMessage {
                    role: "user".into(),
                    content: input.to_string(),
                });
                let answer = harness_chat(
                    &mut sub,
                    &model_spec,
                    &history,
                    &workspace_root.to_string_lossy(),
                    &mcp_specs,
                    &dangerous,
                    &mode,
                    out,
                    err,
                );
                match answer {
                    Ok(text) => {
                        history.push(opencopilet_agent::harness::ChatMessage {
                            role: "assistant".into(),
                            content: text,
                        });
                    }
                    Err(e) => eprintln!("本轮处理失败：{e:#}"),
                }
            }
        }
    }
    Ok(())
}

/// 进入交互 shell：启动 `$SHELL -l`（缺省 `/bin/sh`），继承终端 IO。
fn handle_shell(out: &mut dyn Write, _err: &mut dyn Write) -> Result {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
    writeln!(out, "进入 shell（{}），输入 exit 返回。", shell)?;
    let _ = out.flush();
    let status = std::process::Command::new(&shell)
        .arg("-l")
        .status()
        .with_context(|| format!("启动 shell 失败：{shell}"))?;
    if !status.success() {
        writeln!(out, "shell 退出码：{:?}", status.code())?;
    }
    Ok(())
}
///
/// token 逐段写 `out`；todos/工具/子 agent 打灰色过程行到 `err`；
/// confirm_request 终端 y/N 回传；error 事件转 Err。
fn harness_chat(
    sub: &mut opencopilet_agent::harness::HarnessSubprocess,
    model: &opencopilet_agent::harness::ModelSpec,
    history: &[opencopilet_agent::harness::ChatMessage],
    workspace_root: &str,
    mcp_servers: &[opencopilet_agent::harness::McpServerSpec],
    dangerous: &[String],
    execution_mode: &str,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> anyhow::Result<String> {
    let req = opencopilet_agent::harness::ChatRequest::chat(
        format!("req-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()),
        model.clone(),
        history.to_vec(),
        workspace_root,
        mcp_servers.to_vec(),
        dangerous.to_vec(),
        Default::default(),
        None,
        Vec::new(),
    )
    .with_execution_mode(execution_mode);
    sub.send(&req)?;
    let timeout = Duration::from_secs(req.stop.timeout_sec);
    let deadline = std::time::Instant::now() + timeout;
    #[allow(unused_assignments)] // done 分支必赋值；编译器静态分析误报
    let mut got_answer: Option<String> = None;

    loop {
        if std::time::Instant::now() > deadline {
            anyhow::bail!("执行超时（{timeout:?}）");
        }
        let ev = sub
            .next_event()?
            .ok_or_else(|| anyhow::anyhow!("Python 进程意外退出（未收到 done/error）"))?;
        if !req.id.is_empty() && ev.id != req.id {
            continue; // 其它请求的事件（常驻模式下可能混流）
        }
        match ev.kind.as_str() {
            "token" => {
                let text = ev.text.unwrap_or_default();
                write!(out, "{text}")?;
                out.flush().ok();
            }
            "tool_call" => {
                let name = ev.name.clone().unwrap_or_default();
                let args = ev
                    .args
                    .as_ref()
                    .map(|a| a.to_string())
                    .unwrap_or_default();
                writeln!(err, "  ⚙ {name}({args})")?;
            }
            "tool_result" => {
                let name = ev.name.clone().unwrap_or_default();
                // Python 侧 tool_result 的成功位字段名是 "ok"（非 tool_ok）。
                let ok = ev.tool_ok.or(ev.ok).unwrap_or(true);
                let mark = if ok { "✓" } else { "✗" };
                let result = ev.result.clone().unwrap_or_default();
                writeln!(err, "  {mark} {name}：{result}")?;
            }
            "todos_update" => {
                if let Some(todos) = ev.todos {
                    let lines: Vec<String> = todos
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|t| {
                                    let content = t.get("content")?.as_str()?;
                                    let status = t.get("status").and_then(|s| s.as_str()).unwrap_or("pending");
                                    let mark = match status {
                                        "completed" => "[x]",
                                        "in_progress" => "[~]",
                                        _ => "[ ]",
                                    };
                                    Some(format!("    {mark} {content}"))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    writeln!(err, "  ☑ 清单更新：")?;
                    for line in lines {
                        writeln!(err, "{line}")?;
                    }
                }
            }
            "subagent_start" => {
                let task = ev.summary.clone().or(ev.answer.clone()).unwrap_or_default();
                writeln!(err, "  ↳ 子任务开始：{task}")?;
            }
            "subagent_done" => {
                let summary = ev.summary.clone().or(ev.answer.clone()).unwrap_or_default();
                writeln!(err, "  ↳ 子任务完成：{summary}")?;
            }
            "confirm_request" => {
                let confirm_id = ev.confirm_id.clone().unwrap_or_default();
                let summary = ev.summary.clone().unwrap_or_default();
                let allow = confirm_prompt(&summary, out)?;
                sub.send_confirm_response(&req.id, &confirm_id, allow)?;
            }
            "done" => {
                got_answer = Some(ev.answer.unwrap_or_default());
                break;
            }
            "error" => anyhow::bail!(ev.message.unwrap_or_else(|| "未知错误".into())),
            // 未知类型：忽略（协议向后兼容）
            _ => {}
        }
    }

    let answer = got_answer.unwrap_or_default();
    writeln!(out)?; // token 流没有结尾换行
    Ok(answer)
}

/// 终端确认：读 y/N；EOF 或解析失败视为拒绝。
fn confirm_prompt(summary: &str, out: &mut dyn Write) -> anyhow::Result<bool> {
    write!(out, "⚠️  即将执行：{summary}\n确认执行？[y/N] ")?;
    out.flush().ok();
    let mut line = String::new();
    if io::stdin().read_line(&mut line).is_err() {
        return Ok(false);
    }
    Ok(matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

/// tool list / tool call：list 不带参数时汇总所有已配置服务 + 本地工具。
async fn handle_tool(args: ToolArgs, out: &mut dyn Write) -> Result {
    let mcp_file = config::load_mcp_servers().context("加载 MCP 配置失败")?;
    let mut manager = McpManager::new();
    match args.action {
        ToolAction::List { server } => match server {
            // 指定服务：只列该服务的工具。
            Some(server) => {
                let server_cfg = get_server(&mcp_file, &server)?;
                manager.connect(&server, &server_cfg).await?;
                let tools = manager.list_tools(&server).await?;
                for tool in tools {
                    writeln!(out, "{}\n  {}\n  参数 schema: {}", tool.name,
                        tool.description.unwrap_or_default(),
                        serde_json::to_string(&tool.input_schema).unwrap_or_default())?;
                }
                Ok(())
            }
            // 不带参数：连接全部服务，列出 MCP 工具 + 本地工具。
            None => {
                for (name, entry) in &mcp_file.mcp_servers {
                    match manager.connect(name, &entry.to_server_config()).await {
                        Ok(()) => writeln!(out, "[{name}]")?,
                        Err(e) => {
                            writeln!(out, "[{name}]（连接失败：{e:#}）")?;
                            continue;
                        }
                    }
                    for tool in manager.list_tools(name).await? {
                        writeln!(out, "  {}  {}", tool.name,
                            tool.description.unwrap_or_default())?;
                    }
                }
                let local = opencopilet_agent::local_tools::default_local_tools();
                if !local.is_empty() {
                    writeln!(out, "[本地工具]")?;
                    for tool in &local {
                        writeln!(out, "  {}  {}", tool.name(), tool.description())?;
                    }
                }
                if mcp_file.mcp_servers.is_empty() && local.is_empty() {
                    writeln!(out, "当前没有任何可用工具")?;
                }
                Ok(())
            }
        }
        ToolAction::Call { server, name, input } => {
            let server_cfg = get_server(&mcp_file, &server)?;
            manager.connect(&server, &server_cfg).await?;
            let result = manager.call_tool(&server, &name, &input).await?;
            writeln!(out, "{}", serde_json::to_string_pretty(&result)?)?;
            Ok(())
        }
    }
}

/// 从 mcp.json 归一化后的表里取服务配置。
fn get_server<'a>(
    mcp_file: &'a config::McpServersFile,
    name: &str,
) -> anyhow::Result<McpServerConfig> {
    mcp_file
        .mcp_servers
        .get(name)
        .map(|entry| entry.to_server_config())
        .with_context(|| format!("未配置 MCP 服务 '{name}'，请先运行 opencopilet mcp add {name}"))
}

/// config model add/remove/use/list：多模型列表管理。
fn handle_model(action: ModelAction, out: &mut dyn Write) -> Result {
    match action {
        ModelAction::Add {
            name,
            base_url,
            api_key,
        } => {
            let mut cfg = config::load().context("加载配置失败")?;
            if cfg.models.iter().any(|m| m.name == name) {
                anyhow::bail!("模型 '{name}' 已存在；如需修改请先 remove 再 add");
            }
            cfg.models.push(ModelConfig {
                name: name.clone(),
                base_url,
                api_key,
            });
            config::save(&cfg)?;
            writeln!(out, "已添加模型 '{name}'（共 {} 个）", cfg.models.len())?;
        }
        ModelAction::Remove { name } => {
            let mut cfg = config::load().context("加载配置失败")?;
            let before = cfg.models.len();
            cfg.models.retain(|m| m.name != name);
            if cfg.models.len() == before {
                anyhow::bail!(
                    "未找到模型 '{name}'，可用：{}",
                    cfg.models
                        .iter()
                        .map(|m| m.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            config::save(&cfg)?;
            writeln!(out, "已删除模型 '{name}'")?;
        }
        ModelAction::Use { name } => {
            let mut cfg = config::load().context("加载配置失败")?;
            let Some(pos) = cfg.models.iter().position(|m| m.name == name) else {
                anyhow::bail!(
                    "未找到模型 '{name}'，可用：{}",
                    cfg.models
                        .iter()
                        .map(|m| m.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            };
            // 置顶即默认：active_model 取列表第一个。
            let model = cfg.models.remove(pos);
            cfg.models.insert(0, model);
            config::save(&cfg)?;
            writeln!(out, "默认模型已切换为 '{name}'")?;
        }
        ModelAction::List => {
            let cfg = config::load().context("加载配置失败")?;
            if cfg.models.is_empty() {
                writeln!(out, "尚未配置大模型；用 opencopilet model add <name> --base-url <url> --api-key <key> 添加")?;
                return Ok(());
            }
            for (index, m) in cfg.models.iter().enumerate() {
                let mark = if index == 0 { "*" } else { " " };
                writeln!(out, "{mark} {}", m.name)?;
            }
            writeln!(out, "（* 为默认模型；agent --model <name> 可临时指定）")?;
        }
    }
    Ok(())
}

/// config mcp add/edit/remove/list：MCP 服务管理（存 mcp.json）。
fn handle_mcp(action: McpAction, out: &mut dyn Write) -> Result {
    match action {
        McpAction::Add {
            name,
            url,
            token,
        } => {
            let mut mcp_file = config::load_mcp_servers().context("加载 MCP 配置失败")?;
            if mcp_file.mcp_servers.contains_key(&name) {
                anyhow::bail!("MCP 服务 '{name}' 已存在；如需修改用 opencopilet mcp edit 打开配置文件");
            }
            mcp_file
                .mcp_servers
                .insert(name.clone(), config::McpServerEntry::from_token(url, token));
            config::save_mcp_servers(&mcp_file)?;
            writeln!(out, "已添加 MCP 服务 '{name}'（mcp.json）")?;
        }
        McpAction::Edit => {
            // 用系统编辑器打开 mcp.json；不存在先写模板。
            let path = config::mcp_config_path()?;
            if !path.exists() {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)
                        .with_context(|| format!("创建配置目录 {} 失败", parent.display()))?;
                }
                std::fs::write(
                    &path,
                    "{\n  \"mcpServers\": {\n    \"example\": {\n      \"url\": \"https://api.githubcopilot.com/mcp/\",\n      \"headers\": { \"Authorization\": \"Bearer <your-token>\" }\n    }\n  }\n}\n",
                )
                .with_context(|| format!("创建 MCP 配置 {} 失败", path.display()))?;
                config::set_private_permissions(&path)?;
            }
            let program = if cfg!(target_os = "macos") {
                "open"
            } else {
                "xdg-open"
            };
            std::process::Command::new(program)
                .arg(&path)
                .spawn()
                .with_context(|| format!("调用 {program} 打开 {} 失败", path.display()))?;
            writeln!(out, "已用系统编辑器打开 {}（保存后立即生效）", path.display())?;
        }
        McpAction::Remove { name } => {
            let mut mcp_file = config::load_mcp_servers().context("加载 MCP 配置失败")?;
            if mcp_file.mcp_servers.remove(&name).is_none() {
                anyhow::bail!("未配置 MCP 服务 '{name}'");
            }
            config::save_mcp_servers(&mcp_file)?;
            writeln!(out, "已删除 MCP 服务 '{name}'")?;
        }
        McpAction::List => {
            let mcp_file = config::load_mcp_servers().context("加载 MCP 配置失败")?;
            if mcp_file.mcp_servers.is_empty() {
                writeln!(out, "尚未配置 MCP 服务；用 opencopilet mcp add <name> --url <url> 添加，或 opencopilet mcp edit 直接编辑配置文件")?;
                return Ok(());
            }
            for (name, server) in &mcp_file.mcp_servers {
                writeln!(out, "{}\n  url: {}", name, server.url)?;
            }
        }
    }
    Ok(())
}

/// 脱敏：空显示 <未设置>，否则保留前 2 后 2 位，中间用 **** 替代。
#[cfg(test)]
fn mask(secret: &str) -> String {
    if secret.is_empty() {
        return "<未设置>".to_string();
    }
    let chars: Vec<char> = secret.chars().collect();
    if chars.len() <= 4 {
        return "****".to_string();
    }
    format!("{}****{}", chars[0], chars[chars.len() - 1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn invalid_command_returns_error_instead_of_exit() {
        // 回归：GUI CLI 页签执行非法命令时，parse_from 会 exit(2) 带走整个
        // 进程（表现为窗口闪退）；try_parse_from 应返回 Err 且进程存活。
        let mut out: Vec<u8> = Vec::new();
        let mut err: Vec<u8> = Vec::new();
        let result = run_with_output(["no-such-command"], &mut out, &mut err).await;
        assert!(result.is_err());
        assert!(String::from_utf8(err.clone()).unwrap().contains("no-such-command")
            || String::from_utf8(err).unwrap().contains("error"));
        // 帮助请求也应正常返回而不是 exit。
        let mut out: Vec<u8> = Vec::new();
        let mut err: Vec<u8> = Vec::new();
        let result = run_with_output(["--help"], &mut out, &mut err).await;
        assert!(result.is_ok());
        assert!(String::from_utf8(out).unwrap().contains("Usage"));
    }

    #[test]
    fn mask_short_and_long_values() {
        assert_eq!(mask(""), "<未设置>");
        assert_eq!(mask("abc"), "****");
        assert_eq!(mask("abcdefgh"), "a****h");
    }

    #[test]
    fn mode_normalize_and_labels() {
        assert_eq!(normalize_mode("fast"), "fast");
        assert_eq!(normalize_mode("EXTREME"), "extreme");
        assert_eq!(normalize_mode("bogus"), "auto");
        assert_eq!(normalize_mode(""), "auto");
        assert_eq!(mode_label("fast"), "极速");
        assert_eq!(mode_label("auto"), "自动");
        assert_eq!(mode_label("extreme"), "极致");
        assert_eq!(mode_label("nope"), "自动");
    }

    #[test]
    fn model_switch_resolves_hit_and_miss() {
        let mut cfg = config::Config::default();
        cfg.models.push(config::ModelConfig {
            name: "m1".into(),
            base_url: "http://a".into(),
            api_key: "k1".into(),
        });
        cfg.models.push(config::ModelConfig {
            name: "m2".into(),
            base_url: "http://b".into(),
            api_key: "k2".into(),
        });
        let hit = resolve_model_switch(&cfg, "m2").expect("应命中 m2");
        assert_eq!(hit.name, "m2");
        assert_eq!(hit.base_url, "http://b");
        assert!(resolve_model_switch(&cfg, "nope").is_none());
    }

    #[test]
    fn agent_accepts_mode_flag() {
        let cli = Cli::try_parse_from(["opencopilet", "agent", "--mode", "fast"])
            .expect("agent --mode 应能解析");
        match cli.command {
            Command::Agent { mode, .. } => assert_eq!(mode.as_deref(), Some("fast")),
            _ => panic!("应解析为 Agent 子命令"),
        }
    }

    #[test]
    fn chat_request_carries_execution_mode() {
        let req = opencopilet_agent::harness::ChatRequest::chat(
            "req-1",
            opencopilet_agent::harness::ModelSpec {
                name: "m".into(),
                base_url: "http://x".into(),
                api_key: "k".into(),
            },
            Vec::new(),
            "/tmp",
            Vec::new(),
            Vec::new(),
            Default::default(),
            None,
            Vec::new(),
        )
        .with_execution_mode("extreme");
        let v: serde_json::Value = serde_json::from_str(&req.to_line().unwrap()).unwrap();
        assert_eq!(v["execution_mode"], "extreme");
    }

    #[test]
    fn shell_subcommand_parses() {
        let cli = Cli::try_parse_from(["opencopilet", "shell"]).expect("shell 子命令应存在");
        assert!(matches!(cli.command, Command::Shell));
    }

    #[test]
    fn uninstall_subcommand_parses() {
        let cli = Cli::try_parse_from(["opencopilet", "uninstall"])
            .expect("uninstall 子命令应存在");
        assert!(matches!(cli.command, Command::Uninstall));
    }

    #[test]
    fn mode_subcommand_parses_optional_value() {
        let cli = Cli::try_parse_from(["opencopilet", "mode"]).expect("mode 子命令应存在");
        assert!(matches!(cli.command, Command::Mode { value: None }));

        let cli = Cli::try_parse_from(["opencopilet", "mode", "fast"]).expect("mode fast 应能解析");
        match cli.command {
            Command::Mode { value } => assert_eq!(value.as_deref(), Some("fast")),
            _ => panic!("应解析为 Mode 子命令"),
        }
    }

    #[test]
    fn mode_rejects_invalid_value() {
        assert!(MODE_IDS.contains(&"fast"));
        assert!(MODE_IDS.contains(&"auto"));
        assert!(MODE_IDS.contains(&"extreme"));
        assert!(!MODE_IDS.contains(&"bogus"));
    }

    #[test]
    fn handle_mode_at_shows_default_and_persists_valid_value() {
        let dir = std::env::temp_dir().join(format!(
            "opencopilet-cli-mode-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");

        // 初始未设置：显示默认 auto。
        let mut out: Vec<u8> = Vec::new();
        handle_mode_at(&path, None, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("当前默认执行模式：auto（自动）"), "{text}");

        // 设置 extreme：写入并回显。
        let mut out: Vec<u8> = Vec::new();
        handle_mode_at(&path, Some("extreme".into()), &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("已设置默认执行模式：extreme（极致）"), "{text}");

        // 再读：应读到 extreme。
        let mut out: Vec<u8> = Vec::new();
        handle_mode_at(&path, None, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("当前默认执行模式：extreme（极致）"), "{text}");

        // 非法值：报错且不改文件。
        let before = std::fs::read_to_string(&path).unwrap();
        let mut out: Vec<u8> = Vec::new();
        let result = handle_mode_at(&path, Some("bogus".into()), &mut out);
        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
