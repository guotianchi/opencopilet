//! OpenCopilet：配置大模型、连接 MCP 服务、通过 CLI 或 agent 操作工具。
//!
//! `run()` 是库入口，GUI 复用同一套 clap 命令处理；二进制只是薄封装。

use anyhow::{Context, ensure};
use clap::{Parser, Subcommand};

/// 库对外的结果别名。
pub type Result = anyhow::Result<()>;
use mcpilot_common::config::{self, McpServerConfig, ModelConfig};
use mcpilot_mcp::manager::McpManager;
use std::io::{self, Write};
use std::time::Duration;

#[derive(Debug, Parser)]
#[command(name = "opencopilet", version, about = "OpenCopilet — LLM + MCP command line tool")]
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
        Command::Agent { prompt, model } => {
            handle_agent(
                AgentArgs {
                    prompt,
                    model,
                },
                out,
                err,
            )
            .await
        }
        Command::Config(args) => handle_config(args, out),
        Command::Connect(args) => handle_connect(args, out, err).await,
    }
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
    },
    /// （兼容旧用法）config model/mcp/set/show 等价别名
    #[command(hide = true)]
    Config(ConfigArgs),
    /// （兼容旧用法）connect <server> 引导连接
    #[command(hide = true)]
    Connect(ConnectArgs),
}

#[derive(Debug, clap::Args)]
struct ConfigArgs {
    #[command(subcommand)]
    action: ConfigAction,
}

#[derive(Debug, Subcommand)]
enum ConfigAction {
    /// 设置首个模型的单项配置（兼容旧用法：model/base_url/api_key）
    Set {
        key: String,
        value: String,
    },
    /// 显示当前配置（多模型 + MCP 服务）
    Show,
    /// 管理模型列表（= model 子命令）
    #[command(subcommand)]
    Model(ModelAction),
    /// 管理 MCP 服务配置（= mcp 子命令）
    #[command(subcommand)]
    Mcp(McpAction),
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
struct ConnectArgs {
    /// 服务名（如 github）
    server: String,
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

    let model_spec = mcpilot_agent::harness::ModelSpec {
        name: model.name,
        base_url: model.base_url,
        api_key: model.api_key,
    };
    let mcp_specs: Vec<mcpilot_agent::harness::McpServerSpec> = mcp_file
        .mcp_servers
        .iter()
        .map(|(name, entry)| mcpilot_agent::harness::McpServerSpec {
            name: name.clone(),
            url: entry.url.clone(),
            headers: entry.headers.clone(),
        })
        .collect();
    let dangerous = vec!["write_file".to_string(), "shell".to_string()];
    let workspace_root = std::env::current_dir().context("读取当前目录失败")?;

    let mut sub = mcpilot_agent::harness::HarnessSubprocess::spawn()?;
    let mut history: Vec<mcpilot_agent::harness::ChatMessage> = Vec::new();

    match args.prompt {
        Some(prompt) => {
            history.push(mcpilot_agent::harness::ChatMessage {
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
                out,
                err,
            )?;
        }
        // REPL：历史在 Rust 侧内存维护，每轮全量回放。
        None => {
            writeln!(out, "进入交互模式，输入 :quit / :exit / :q 退出，Ctrl-D 结束。")?;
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

                history.push(mcpilot_agent::harness::ChatMessage {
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
                    out,
                    err,
                );
                match answer {
                    Ok(text) => {
                        history.push(mcpilot_agent::harness::ChatMessage {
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

/// 发一次 chat 请求并消费事件流直到终态；返回最终回答。
///
/// token 逐段写 `out`；todos/工具/子 agent 打灰色过程行到 `err`；
/// confirm_request 终端 y/N 回传；error 事件转 Err。
fn harness_chat(
    sub: &mut mcpilot_agent::harness::HarnessSubprocess,
    model: &mcpilot_agent::harness::ModelSpec,
    history: &[mcpilot_agent::harness::ChatMessage],
    workspace_root: &str,
    mcp_servers: &[mcpilot_agent::harness::McpServerSpec],
    dangerous: &[String],
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> anyhow::Result<String> {
    let req = mcpilot_agent::harness::ChatRequest::chat(
        format!("req-{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()),
        model.clone(),
        history.to_vec(),
        workspace_root,
        mcp_servers.to_vec(),
        dangerous.to_vec(),
        Default::default(),
        None,
    );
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
                let ok = ev.tool_ok.unwrap_or(true);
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

/// connect <server>：引导输入 URL/token，保存到 mcp.json 并试连列出工具。
async fn handle_connect(args: ConnectArgs, out: &mut dyn Write, _err: &mut dyn Write) -> Result {
    let mut mcp_file = config::load_mcp_servers().context("加载 MCP 配置失败")?;
    let existing = mcp_file.mcp_servers.get(&args.server);
    let default_url = existing
        .map(|s| s.url.clone())
        .unwrap_or_else(|| "https://api.githubcopilot.com/mcp/".to_string());
    let url = prompt_with_default("MCP URL", &default_url);
    let default_token = existing.map(|s| s.bearer_token()).unwrap_or_default();
    let token = prompt_with_default("Bearer token（PAT）", &default_token);

    let server_cfg = McpServerConfig {
        url,
        token: token.clone(),
    };
    let mut manager = McpManager::new();
    manager
        .connect(&args.server, &server_cfg)
        .await
        .context("连接 MCP 服务失败，配置未保存")?;
    let tools = manager.list_tools(&args.server).await?;
    writeln!(out, "连接成功，可用工具 {} 个：", tools.len())?;
    for tool in tools {
        writeln!(out, "  - {}", tool.name)?;
    }

    mcp_file
        .mcp_servers
        .insert(args.server.clone(), config::McpServerEntry::from_token(server_cfg.url, token));
    config::save_mcp_servers(&mcp_file)?;
    writeln!(out, "已保存服务 '{}' 到 mcp.json", args.server)?;
    Ok(())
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
                let local = mcpilot_agent::local_tools::default_local_tools();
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

/// 从 stdin 读一行，空输入返回默认值。
fn prompt_with_default(label: &str, default: &str) -> String {
    print!("{label} [{default}]: ");
    let _ = io::stdout().flush();
    let mut line = String::new();
    let _ = io::stdin().read_line(&mut line);
    let trimmed = line.trim();
    if trimmed.is_empty() {
        default.to_string()
    } else {
        trimmed.to_string()
    }
}

fn handle_config(args: ConfigArgs, out: &mut dyn Write) -> Result {
    match args.action {
        ConfigAction::Set { key, value } => {
            let mut cfg = config::load().context("加载配置失败")?;
            // config set 作用于第一个模型（无则创建）。
            if cfg.models.is_empty() {
                cfg.models.push(ModelConfig {
                    name: String::new(),
                    base_url: String::new(),
                    api_key: String::new(),
                });
            }
            let model = &mut cfg.models[0];
            match key.as_str() {
                "model" => model.name = value,
                "base_url" => model.base_url = value,
                "api_key" => model.api_key = value,
                other => anyhow::bail!("未知配置项 '{other}'，可选：model / base_url / api_key"),
            }
            config::save(&cfg)?;
            writeln!(out, "已设置 {key}")?;
        }
        ConfigAction::Show => {
            let cfg = config::load().context("加载配置失败")?;
            if cfg.models.is_empty() {
                writeln!(out, "尚未配置大模型")?;
            }
            for (index, m) in cfg.models.iter().enumerate() {
                if index > 0 {
                    writeln!(out)?;
                }
                // 第一个为默认生效模型，与 model use 的语义一致。
                if index == 0 {
                    writeln!(out, "model: {}（默认）", m.name)?;
                } else {
                    writeln!(out, "model: {}", m.name)?;
                }
                writeln!(out, "base_url: {}", m.base_url)?;
                writeln!(out, "api_key: {}", mask(&m.api_key))?;
            }
            // MCP 服务来自 mcp.json。
            let mcp_file = config::load_mcp_servers().context("加载 MCP 配置失败")?;
            if mcp_file.mcp_servers.is_empty() {
                writeln!(out)?;
                writeln!(out, "尚未配置 MCP 服务")?;
            }
            for (name, server) in &mcp_file.mcp_servers {
                writeln!(out, "server.{name}.url: {}", server.url)?;
                writeln!(out, "server.{name}.token: {}", mask(&server.bearer_token()))?;
            }
        }
        ConfigAction::Model(action) => handle_model(action, out)?,
        ConfigAction::Mcp(action) => handle_mcp(action, out)?,
    }
    Ok(())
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
    async fn config_show_via_run_parses() {
        // parse_from 的第一个元素是程序名；run() 需要自动补 argv[0]。
        let result = run(["config", "show"]).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn run_with_output_captures_config_show() {
        let mut out: Vec<u8> = Vec::new();
        let mut err: Vec<u8> = Vec::new();
        run_with_output(["config", "show"], &mut out, &mut err)
            .await
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains("model") || text.contains("尚未配置大模型"),
            "输出应含配置信息，实际：{text}"
        );
        assert!(String::from_utf8(err).unwrap().is_empty());
    }

    #[tokio::test]
    async fn run_with_output_captures_config_set() {
        // 用隔离 HOME 避免污染真实配置。
        let dir = std::env::temp_dir().join(format!("mcpilot-runwo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Rust 2024 中 set_var 是 unsafe（多线程下有未定义行为风险）；
        // 测试进程单线程使用可接受。
        unsafe { std::env::set_var("HOME", &dir) };

        let mut out: Vec<u8> = Vec::new();
        let mut err: Vec<u8> = Vec::new();
        run_with_output(["config", "set", "model", "gui-model"], &mut out, &mut err)
            .await
            .unwrap();
        assert!(String::from_utf8(out.clone()).unwrap().contains("已设置 model"));

        out.clear();
        run_with_output(["config", "show"], &mut out, &mut err)
            .await
            .unwrap();
        assert!(String::from_utf8(out).unwrap().contains("gui-model"));

        let _ = std::fs::remove_dir_all(&dir);
    }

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
}
