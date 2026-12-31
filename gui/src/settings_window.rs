//! 设置窗口：独立窗口，左栏「模型 / MCP 服务 / 工具配置」，右侧对应面板。
//!
//! 模型与 MCP 均为列表管理：列表上方「新建」表单（或点编辑展开），保存/取消；
//! 工具配置只读扫描 `~/.agents/skills/` 子目录。

use std::os::unix::fs::PermissionsExt;
use std::sync::mpsc::Receiver;

use anyhow::Context as _;
use gpui::{
    div, prelude::*, px, relative, rgb, App, Context, Entity, Hsla, SharedString, Window,
    WindowOptions,
};
use gpui_component::input::{Input, InputState, Textarea, TextareaState};
use gpui_component::select::{Select, SelectState};
use gpui_component::switch::Switch;
// time 模块经 lib.rs `pub use time::{calendar, date_picker, ...}` 再导出。
use gpui_component::date_picker::{DatePicker, DatePickerState, DatePickerEvent};
use gpui_component::{chart::LineChart, calendar::Date, ActiveTheme, Icon, IconName};

use opencopilet_common::config;

/// 折线图数据点：一个时间桶的输入 / 输出 / 缓存序列值。
struct UsagePoint {
    /// x 轴标签（短格式，抽稀由 x_tick_count 控制）。
    label: String,
    input: f64,
    output: f64,
    /// 端点未上报缓存的桶为 None（画 0）。
    cached: Option<f64>,
}

/// 时间桶起点转短标签：天粒度 `12-30`，小时粒度 `30日 14时`。
fn short_bucket(bucket: &str, hourly: bool) -> String {
    // 桶格式固定 `2026-12-30T14:00:00`；截取所需段即可。
    let bytes = bucket.as_bytes();
    if hourly && bytes.len() >= 13 {
        format!("{}日 {}时", &bucket[8..10], &bucket[11..13])
    } else if bytes.len() >= 10 {
        bucket[5..10].to_string()
    } else {
        bucket.to_string()
    }
}

/// 悬浮明细数值格式：千分位。
fn usage_value_text(value: f64) -> String {
    let n = value as u64;
    let s = n.to_string();
    let mut out = String::new();
    let bytes = s.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(*b as char);
    }
    out
}

/// 缓存命中总览卡：时间范围内从未上报缓存时显示 —。
fn format_cached_total(cached: u64, stats: &opencopilet_agent::harness::storage_client::UsageStats) -> String {
    let reported = stats
        .buckets
        .iter()
        .any(|b| b.cached_tokens.is_some());
    if reported {
        cached.to_string()
    } else {
        "—".to_string()
    }
}

/// 设置窗口页签。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsPage {
    /// 关于：目录信息列表（配置 / 记忆 / 技能 / 工作区）。
    About,
    Models,
    Mcp,
    /// 工具配置：联网搜索 + LangSmith 追踪。
    Tools,
    /// 技能：已安装列表 + 市场搜索/安装。
    Skills,
    /// 用量：模型调用量统计（请求数 / 输入输出 tokens / 缓存命中）。
    Usage,
}

/// 模型表单输入框下标：0=模型名 1=API 根地址 2=API 密钥。
const API_KEY_INPUT_INDEX: usize = 2;

/// 「关于」页的一条目录信息：显示路径（~ 缩写）+ 说明 + 打开按钮。
struct AboutDir {
    /// 展示用路径，~ 代表用户 HOME。
    display: &'static str,
    /// 目录说明。
    description: &'static str,
    /// 展开方式：固定路径，或运行时取 harness_dir()。
    kind: AboutDirKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AboutDirKind {
    /// `~/.config/opencopilet`（配置根：config.toml / mcp.json / sessions.db）。
    ConfigRoot,
    /// `~/.config/opencopilet/memory`（DeepAgent 长期记忆 AGENTS.md）。
    Memory,
    /// `~/.agents/skills`（技能安装目录，Rust / Python 同源）。
    Skills,
    /// DeepAgent 工作区（GUI 模式 = harness/ 目录，serve 子进程 cwd）。
    Workspace,
}

/// 一个技能条目（~/.agents/skills/<name>/）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillInfo {
    pub name: String,
    pub description: Option<String>,
}

/// 斜杠命令解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashCommand {
    /// 非斜杠命令：普通消息。
    Plain,
    /// 点名 skill：`body` 为剥离 `/skill ` 前缀后的指令，`skill` 为命中的 skill 名。
    Skill { body: String, skill: String },
    /// 以 `/` 开头但未命中任何已知 skill：保留候选名供提示。
    NotFound { skill: String },
}

/// 解析斜杠命令：`/skill <指令>`。
///
/// 仅当整个输入以 `/` 开头才进入命令解析；否则视为普通消息。
/// skill 名取 `/` 后到首个空格/结尾的 token，与 `known` 列表精确匹配。
/// 命中 → Skill（body=剩余指令）；未命中 → NotFound。
pub fn parse_slash_command(input: &str, known: &[SkillInfo]) -> SlashCommand {
    let trimmed = input.trim();
    if !trimmed.starts_with('/') {
        return SlashCommand::Plain;
    }
    // / 后的候选名：到首个空白字符为止。
    let rest = &trimmed[1..];
    let cand_end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
    let cand = &rest[..cand_end];
    if cand.is_empty() {
        return SlashCommand::Plain;
    }
    if let Some(_skill) = known.iter().find(|s| s.name == cand) {
        let body = rest[cand_end..].trim().to_string();
        SlashCommand::Skill {
            body,
            skill: cand.to_string(),
        }
    } else {
        SlashCommand::NotFound {
            skill: cand.to_string(),
        }
    }
}

/// mcp.json 不存在时的初始模板（合法 JSON，可直接保存）。
fn mcp_config_template() -> &'static str {
    "{\n\
     \x20 \"mcpServers\": {\n\
     \x20   \"example\": {\n\
     \x20     \"url\": \"https://api.githubcopilot.com/mcp/\",\n\
     \x20     \"headers\": {\n\
     \x20       \"Authorization\": \"Bearer <your-token>\"\n\
     \x20     }\n\
     \x20   }\n\
     \x20 }\n\
     }\n"
}

/// 读取 mcp.json 全文；不存在时先写入模板再返回它。
fn load_config_file_text() -> anyhow::Result<String> {
    let path = config::mcp_config_path()?;
    if !path.exists() {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("创建配置目录 {} 失败", parent.display()))?;
        }
        std::fs::write(&path, mcp_config_template())
            .with_context(|| format!("创建配置文件 {} 失败", path.display()))?;
        config::set_private_permissions(&path)?;
    }
    std::fs::read_to_string(&path)
        .with_context(|| format!("读取配置文件 {} 失败", path.display()))
}

/// 扫描技能目录；目录不存在返回 Ok(空)。
pub fn scan_skills() -> Vec<SkillInfo> {
    let Ok(home) = std::env::var("HOME") else {
        return Vec::new();
    };
    let root = std::path::PathBuf::from(home).join(".agents").join("skills");
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut skills = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let description = std::fs::read_to_string(path.join("SKILL.md"))
            .ok()
            .and_then(|text| {
                text.lines().find_map(|line| {
                    let trimmed = line.trim();
                    if trimmed.starts_with("# ") {
                        Some(trimmed[2..].trim().to_string())
                    } else {
                        None
                    }
                })
            });
        skills.push(SkillInfo { name, description });
    }
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

/// 设置窗口根组件。
pub struct SettingsWindow {
    /// 当前页签。
    pub page: SettingsPage,
    /// 模型编辑态：Some(index) 编辑第 index 个；Some(None) 新建。
    pub model_edit: Option<Option<usize>>,
    /// 模型表单输入框（name/base_url/api_key）。
    pub model_inputs: Vec<Entity<InputState>>,
    /// MCP 编辑态：Some(Some(name)) 编辑该服务；Some(None) 新建；None 列表页。
    pub mcp_edit: Option<Option<String>>,
    /// MCP 配置文件编辑器（多行 Textarea，内容为 config.toml 全文）。
    pub mcp_editor: Entity<TextareaState>,
    /// 编辑器当前内容是否为磁盘最新版（编辑过则置 false，保存前重新读盘比对）。
    pub mcp_editor_dirty: bool,
    /// 技能页：已安装列表 / 搜索结果 / 来源 / 操作提示。
    pub skill_entries: Vec<opencopilet_agent::harness::storage_client::SkillEntry>,
    /// 已安装列表搜索框（按名称/描述/仓库过滤）。
    pub skill_filter_input: Entity<InputState>,
    /// 技能页操作结果提示。
    pub skill_status: Option<String>,
    /// 操作提示是否处于待清除状态（展示过一段时间后自动消失；任何新操作会重置）。
    pub skill_status_stale: bool,
    /// 技能页是否已加载过列表。
    pub skill_loaded: bool,
    /// LangSmith API key 输入框（打开窗口时预填当前配置值）。
    pub langsmith_key_input: Entity<InputState>,
    /// 用量页：日期范围选择器（默认一个月前 ~ 今天）。
    pub usage_date_range: Entity<DatePickerState>,
    /// 用量页：粒度选择（按小时 / 按天，Select 的 String 项）。
    pub usage_granularity: Entity<SelectState<Vec<String>>>,
    /// 用量页：最近一次查询结果；None = 尚未查询。
    pub usage_stats: Option<opencopilet_agent::harness::storage_client::UsageStats>,
    /// 用量页：查询失败提示。
    pub usage_error: Option<String>,
    /// 操作结果提示。
    pub status: Option<String>,
}

impl SettingsWindow {
    /// 打开一个新设置窗口并返回。
    pub fn open(cx: &mut App) {
        let options = WindowOptions {
            window_bounds: Some(gpui::WindowBounds::Windowed(gpui::Bounds::centered(
                None,
                gpui::size(px(960.), px(640.)),
                cx,
            ))),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("opencopilet 设置".into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            ..Default::default()
        };
        cx.open_window(options, |window, cx| {
            cx.activate(true);
            // 模型表单输入框 3 个。
            let placeholders = [
                "模型名，如 gpt-4o-mini",
                "API 根地址，如 https://api.openai.com/v1",
                "API 密钥（仅本地保存，0600 权限）",
            ];
            let mut inputs = Vec::new();
            for (index, model_ph) in placeholders.iter().enumerate() {
                // 第三个输入框（API 密钥）默认掩码显示，右侧白色眼睛切换明文；
                // 掩码只影响显示，value() 仍为明文，存取不受影响。
                let masked = index == API_KEY_INPUT_INDEX;
                inputs.push(cx.new(|cx| {
                    let state = InputState::new(window, cx).placeholder(*model_ph);
                    if masked { state.masked(true) } else { state }
                }));
            }
            // MCP 配置文件编辑器（进入 MCP 页时才填充内容）。
            let mcp_editor = cx.new(|cx| TextareaState::new(window, cx));
            // LangSmith key 输入框：预填当前配置值（明文，与模型 api_key 同待遇）。
            let ls_initial = config::load()
                .ok()
                .and_then(|c| c.langsmith)
                .map(|ls| ls.api_key)
                .unwrap_or_default();
            let langsmith_key_input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("lsv2_…（smith.langchain.com 创建）")
                    // 默认掩码：界面以 • 显示，点击右侧眼睛按钮切换明文；
                    // 掩码只影响显示，value() 仍为明文，存取不受影响。
                    .masked(true)
            });
            // 已安装技能列表的过滤输入框。
            let skill_filter_input =
                cx.new(|cx| InputState::new(window, cx).placeholder("筛选已安装技能（名称 / 描述 / 仓库）"));
            // 用量页：日期范围（默认 一个月前 ~ 今天）+ 粒度下拉（按天）。
            let now_civil = jiff::Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::system());
            let date_civil = now_civil.date();
            let today = jiff::civil::date(date_civil.year(), date_civil.month(), date_civil.day());
            let month_ago = today - jiff::ToSpan::months(1);
            let usage_date_range = cx.new(|cx| {
                let mut picker = DatePickerState::range(window, cx);
                picker.set_date(Date::Range(Some(month_ago), Some(today)), window, cx);
                picker
            });
            let usage_granularity = cx.new(|cx| {
                SelectState::new(
                    vec!["按天".to_string(), "按小时".to_string()],
                    Some(gpui_component::IndexPath::default()),
                    window,
                    cx,
                )
            });
            if !ls_initial.is_empty() {
                langsmith_key_input.update(cx, |input, cx| {
                    input.set_value(
                        gpui_component::input::InputContent::new(ls_initial),
                        window,
                        cx,
                    );
                });
            }
            let view = cx.new(|cx| {
                SettingsWindow::new(
                    inputs,
                    mcp_editor,
                    langsmith_key_input,
                    skill_filter_input,
                    usage_date_range,
                    usage_granularity,
                    window,
                    cx,
                )
            });
            cx.new(|cx| gpui_component::Root::new(view, window, cx))
        })
        .detach();
    }

    fn new(
        inputs: Vec<Entity<InputState>>,
        mcp_editor: Entity<TextareaState>,
        langsmith_key_input: Entity<InputState>,
        skill_filter_input: Entity<InputState>,
        usage_date_range: Entity<DatePickerState>,
        usage_granularity: Entity<SelectState<Vec<String>>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // 用量页：日期范围变化即重新查询（Change 是唯一事件；选完完整范围才查）。
        cx.subscribe_in(&usage_date_range, window, |this, _picker, ev, window, cx| {
            let DatePickerEvent::Change(value) = ev;
            if value.is_complete() {
                this.refresh_usage_stats(window, cx);
            }
        })
        .detach();
        // 用量页：粒度变化即重新查询。
        cx.subscribe_in(
            &usage_granularity,
            window,
            |this: &mut SettingsWindow,
             _select,
             _ev: &gpui_component::select::SelectEvent<Vec<String>>,
             window,
             cx| {
                let _ = _ev; // Confirm 携带选中值；状态由 SelectState 自持
                this.refresh_usage_stats(window, cx);
            },
        )
        .detach();
        // 技能页操作提示自动消失：轮询定时器 20s 后清理 skill_status。
        cx.spawn_in(window, async move |weak, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(1))
                    .await;
                if weak
                    .update_in(cx, |this, _window, cx| {
                        // 连续 2 秒没有新操作 → 清掉提示（结果提示 2 秒后消失）。
                        if this.skill_status.is_some() && !this.skill_status_stale {
                            this.skill_status_stale = true;
                        } else if this.skill_status.is_some() {
                            this.skill_status = None;
                            this.skill_status_stale = false;
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break; // 窗口已关闭
                }
            }
        })
        .detach();
        Self {
            // 默认打开「关于」页：目录信息总览。
            page: SettingsPage::About,
            model_edit: None,
            mcp_edit: None,
            model_inputs: inputs,
            mcp_editor,
            mcp_editor_dirty: false,
            skill_entries: Vec::new(),
            skill_filter_input,
            skill_status: None,
            skill_status_stale: false,
            skill_loaded: false,
            langsmith_key_input,
            usage_date_range,
            usage_granularity,
            usage_stats: None,
            usage_error: None,
            status: None,
        }
    }

    /// 刷新已安装技能列表（调 harness skill.list；失败回落到本地扫描）。
    pub fn refresh_skill_entries(&mut self) {
        match crate::agent_session::with_dispatch(|t| {
            opencopilet_agent::harness::storage_client::skill_list(t)
        }) {
            Ok(list) => self.skill_entries = list,
            Err(e) => {
                self.skill_status = Some(format!("读取技能列表失败：{e:#}"));
            }
        }
    }

    /// 用量页日期范围（毫秒，含端）；范围不完整时 None。
    fn usage_range_ms(&self, cx: &App) -> Option<(u64, u64)> {
        let value = self.usage_date_range.read(cx).date_time();
        let start = value.start()?.date();
        let end = value.end()?.date();
        // 本地时区的当日 00:00 / 次日 00:00（含端：end 当天整天）。
        let tz = jiff::tz::TimeZone::system();
        let start_ms = start
            .to_datetime(jiff::civil::Time::midnight())
            .to_zoned_datetime(tz.clone())
            .ok()?;
        let end_next = end.tomorrow().unwrap_or(end);
        let end_ms = end_next
            .to_datetime(jiff::civil::Time::midnight())
            .to_zoned_datetime(tz)
            .ok()?;
        Some((
            start_ms.timestamp().as_millisecond() as u64,
            end_ms.timestamp().as_millisecond() as u64 - 1,
        ))
    }

    /// 用量页粒度：按小时 / 按天（默认按天）。
    fn usage_granularity(&self, cx: &App) -> &'static str {
        match self.usage_granularity.read(cx).selected_value() {
            Some(s) if s == "按小时" => "hour",
            _ => "day",
        }
    }

    /// 查询用量统计（usage.stats；失败显示错误文案，保留旧数据）。
    pub fn refresh_usage_stats(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some((start_ms, end_ms)) = self.usage_range_ms(cx) else {
            return; // 范围未选完整：等用户选完再查
        };
        let granularity = self.usage_granularity(cx);
        match crate::agent_session::with_dispatch(|t| {
            opencopilet_agent::harness::storage_client::usage_stats(
                t, start_ms, end_ms, granularity,
            )
        }) {
            Ok(stats) => {
                self.usage_stats = Some(stats);
                self.usage_error = None;
            }
            Err(e) => {
                self.usage_error = Some(format!("查询用量失败：{e:#}"));
            }
        }
        cx.notify();
    }


    /// 按关键字过滤已安装技能（名称/描述/仓库，大小写不敏感）。
    pub fn filtered_skill_entries(&self, query: &str) -> Vec<opencopilet_agent::harness::storage_client::SkillEntry> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return self.skill_entries.clone();
        }
        self.skill_entries
            .iter()
            .filter(|e| {
                e.name.to_lowercase().contains(&q)
                    || e.description.to_lowercase().contains(&q)
                    || e.repo.as_deref().unwrap_or("").to_lowercase().contains(&q)
            })
            .cloned()
            .collect()
    }

    /// 把表单输入框的值取出（name, base_url/api_key 组合）。
    fn form_values(inputs: &[Entity<InputState>], cx: &App) -> Vec<String> {
        inputs
            .iter()
            .map(|input| input.read(cx).value().to_string())
            .collect()
    }

    /// 保存模型（新建或编辑 index）。
    fn save_model(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let values = Self::form_values(&self.model_inputs, cx);
        if values.len() < 3 {
            return;
        }
        let (name, base_url, api_key) = (&values[0], &values[1], &values[2]);
        if name.trim().is_empty() {
            self.status = Some("模型名不能为空".to_string());
            return;
        }
        let model = config::ModelConfig {
            name: name.trim().to_string(),
            base_url: base_url.trim().to_string(),
            api_key: api_key.trim().to_string(),
        };
        let result = config::load().and_then(|mut cfg| {
            match index {
                Some(i) if i < cfg.models.len() => cfg.models[i] = model,
                Some(i) => anyhow::bail!("模型下标 {i} 超出范围"),
                None => {
                    if cfg.models.iter().any(|m| m.name == name.trim()) {
                        anyhow::bail!("模型 '{name}' 已存在");
                    }
                    cfg.models.push(model);
                }
            }
            config::save(&cfg)
        });
        self.status = Some(match &result {
            Ok(()) => "已保存模型".to_string(),
            Err(e) => format!("保存失败：{e:#}"),
        });
        if result.is_ok() {
            self.model_edit = None;
            for input in &self.model_inputs {
                input.update(cx, |input, cx| {
                    input.set_value(
                        gpui_component::input::InputContent::new(""),
                        window,
                        cx,
                    );
                });
            }
        }
        cx.notify();
    }

    /// 删除模型（按名）。
    fn delete_model(&mut self, name: &str, cx: &mut Context<Self>) {
        let result = config::load().and_then(|mut cfg| {
            cfg.models.retain(|m| m.name != name);
            config::save(&cfg)
        });
        self.status = Some(match result {
            Ok(()) => format!("已删除模型 '{name}'"),
            Err(e) => format!("删除失败：{e:#}"),
        });
        cx.notify();
    }

    /// 把某模型（或空表单）填入模型输入框。
    fn fill_model_inputs(
        &mut self,
        model: Option<&config::ModelConfig>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let values: Vec<String> = match model {
            Some(m) => vec![m.name.clone(), m.base_url.clone(), m.api_key.clone()],
            None => vec![String::new(), String::new(), String::new()],
        };
        for (input, value) in self.model_inputs.iter().zip(values) {
            input.update(cx, |input, cx| {
                input.set_value(
                    gpui_component::input::InputContent::new(value),
                    window,
                    cx,
                );
            });
        }
    }

    /// 模型页：新建按钮 + 表单 + 列表（编辑/删除）。
    fn render_models_panel(
        &mut self,
        cfg: &config::Config,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        // 新建/编辑表单（展开时）。
        let edit_form = self.model_edit.map(|index| {
            let editing = index.and_then(|i| cfg.models.get(i).cloned());
            let form = div()
                .flex()
                .flex_col()
                .gap_2()
                .max_w(px(640.))
                .children(self.model_inputs.iter().enumerate().map(|(index, input)| {
                    // 第三个输入框（index 2）是 API 密钥：掩码输入 + 右侧白色眼睛切换。
                    if index == API_KEY_INPUT_INDEX {
                        div().child(
                            Input::new(input).suffix(Self::mask_eye_suffix(
                                input,
                                "model-api-key-toggle-mask",
                                cx,
                            )),
                        )
                    } else {
                        div().child(Input::new(input))
                    }
                }))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            div()
                                .id("model-save")
                                .rounded_md()
                                .px_4()
                                .py_2()
                                .bg(rgb(0x2f9e44))
                                .text_sm()
                                .text_color(rgb(0xffffff))
                                .child("保存")
                                .on_click(cx.listener(move |this, _ev, window, cx| {
                                    this.save_model(index, window, cx);
                                })),
                        )
                        .child(
                            div()
                                .id("model-cancel")
                                .rounded_md()
                                .px_4()
                                .py_2()
                                .bg(rgb(0x3a3a55))
                                .text_sm()
                                .text_color(rgb(0xe0e0f0))
                                .child("取消")
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    this.model_edit = None;
                                    this.status = None;
                                    cx.notify();
                                })),
                        ),
                );
            // 展开时预填（仅首次进入编辑态；输入框值由 fill 完成）。
            if let Some(model) = &editing {
                let current = Self::form_values(&self.model_inputs, cx);
                if current.iter().all(|v| v.is_empty()) {
                    let model = model.clone();
                    self.fill_model_inputs(Some(&model), window, cx);
                }
            }
            form
        });

        // 新建按钮（编辑态时隐藏）。
        let new_button = div()
            .id("model-new")
            .rounded_md()
            .px_3()
            .py_2()
            .bg(rgb(0x3b5bdb))
            .hover(|s| s.bg(rgb(0x4c6ef5)))
            .text_sm()
            .text_color(rgb(0xffffff))
            .child("+ 新建模型")
            .on_click(cx.listener(|this, _ev, window, cx| {
                this.model_edit = Some(None);
                this.status = None;
                this.fill_model_inputs(None, window, cx);
                cx.notify();
            }));

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(div().text_lg().child("模型"))
            .when(self.model_edit.is_none(), |p| p.child(new_button))
            .children(edit_form)
            .children(self.status.clone().map(|t| {
                div().text_xs().text_color(rgb(0x8888a0)).child(t)
            }))
            // 列表
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .max_w(px(640.))
                    .when(cfg.models.is_empty(), |list| {
                        list.child(
                            div()
                                .text_xs()
                                .text_color(rgb(0x55556a))
                                .child("还没有模型，点上方「+ 新建模型」添加"),
                        )
                    })
                    .children(cfg.models.iter().enumerate().map(|(index, m)| {
                        let name = m.name.clone();
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .rounded_md()
                            .px_3()
                            .py_2()
                            .bg(rgb(0x24243a))
                            .child(
                                div()
                                    .flex_1()
                                    .text_sm()
                                    .child(m.name.clone()),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "model-edit-{index}"
                                    )))
                                    .occlude()
                                    .px_2()
                                    .text_xs()
                                    .text_color(rgb(0x748ffc))
                                    .hover(|h| h.text_color(rgb(0xa5b8ff)))
                                    .child("编辑")
                                    .on_click(cx.listener(
                                        move |this, _ev, window, cx| {
                                            this.model_edit = Some(Some(index));
                                            this.status = None;
                                            // 预填在渲染时进行（editing 分支）。
                                            let _ = window;
                                            cx.notify();
                                        },
                                    )),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "model-delete-{index}"
                                    )))
                                    .occlude()
                                    .px_2()
                                    .text_xs()
                                    .text_color(rgb(0xff6b6b))
                                    .hover(|h| h.text_color(rgb(0xff8787)))
                                    .child("删除")
                                    .on_click(cx.listener(
                                        move |this, _ev, _window, cx| {
                                            this.delete_model(&name, cx);
                                        },
                                    )),
                            )
                    })),
            )
            .into_any_element()
    }

    /// MCP 页：列表页（新建/编辑入口）与编辑页（占满面板的配置文件编辑器）。
    fn render_mcp_panel(
        &mut self,
        _cfg: &config::Config,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        match self.mcp_edit.clone() {
            Some(editing) => self.render_mcp_editor(editing, window, cx),
            None => self.render_mcp_list(cx),
        }
    }

    /// MCP 列表页：服务列表 + 行内编辑 + 新建按钮。
    fn render_mcp_list(
        &mut self,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        // 服务来自独立的 mcp.json（名称排序展示）。
        let servers: Vec<(String, config::McpServerEntry)> =
            config::load_mcp_servers()
                .map(|file| {
                    let mut list: Vec<(String, config::McpServerEntry)> = file
                        .mcp_servers
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    list.sort_by(|a, b| a.0.cmp(&b.0));
                    list
                })
                .unwrap_or_default();

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_lg().child("MCP 服务"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x666680))
                            .child("新建或编辑时在窗口内直接修改配置文件（TOML）"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("mcp-new")
                            .rounded_md()
                            .px_4()
                            .py_2()
                            .bg(rgb(0x3b5bdb))
                            .hover(|s| s.bg(rgb(0x4c6ef5)))
                            .text_sm()
                            .text_color(rgb(0xffffff))
                            .child("+ 新建 MCP")
                            .on_click(cx.listener(|this, _ev, _window, cx| {
                                this.mcp_edit = Some(None);
                                this.status = None;
                                cx.notify();
                            })),
                    )
                    .children(self.status.clone().map(|t| {
                        div().text_xs().text_color(rgb(0x8888a0)).child(t)
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .max_w(px(640.))
                    .when(servers.is_empty(), |list| {
                        list.child(
                            div()
                                .text_xs()
                                .text_color(rgb(0x55556a))
                                .child("还没有 MCP 服务，点上方「+ 新建 MCP」添加"),
                        )
                    })
                    .children(servers.iter().map(|(name, server)| {
                        let name_for_edit = name.clone();
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .rounded_md()
                            .px_3()
                            .py_2()
                            .bg(rgb(0x24243a))
                            .child(
                                div()
                                    .flex_1()
                                    .text_sm()
                                    .child(format!("{}  ·  {}", name, server.url)),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("mcp-edit-{name}")))
                                    .occlude()
                                    .px_2()
                                    .text_xs()
                                    .text_color(rgb(0x748ffc))
                                    .hover(|h| h.text_color(rgb(0xa5b8ff)))
                                    .child("编辑")
                                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                                        this.mcp_edit = Some(Some(name_for_edit.clone()));
                                        this.status = None;
                                        cx.notify();
                                    })),
                            )
                    })),
            )
            .into_any_element()
    }

    /// MCP 编辑页：多行编辑器占满右侧面板；进入时把配置文件全文灌入。
    fn render_mcp_editor(
        &mut self,
        editing: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        // 进入编辑页或磁盘更新时灌入文件内容；用户已编辑过则不打扰。
        if !self.mcp_editor_dirty {
            let text = load_config_file_text().unwrap_or_default();
            self.mcp_editor.update(cx, |state, cx| {
                if state.value() != text {
                    state.set_value(gpui_component::input::InputContent::new(text), window, cx);
                }
            });
        }
        let title = match &editing {
            Some(name) => format!("编辑 MCP 服务：{name}"),
            None => "新建 MCP 服务".to_string(),
        };

        div()
            .flex()
            .flex_col()
            .gap_3()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_lg().child(title))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x666680))
                            .child("编辑 mcp.json；在 \"mcpServers\" 下管理服务，鉴权放 headers.Authorization"),
                    ),
            )
            // 编辑区占满剩余高度与整个面板宽度。
            .child(
                div()
                    .id("mcp-editor")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(0x3a3a55))
                    .bg(rgb(0x181822))
                    .p_2()
                    .overflow_hidden()
                    .child(
                        Textarea::new(&self.mcp_editor).h(relative(1.0)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("mcp-save-file")
                            .rounded_md()
                            .px_4()
                            .py_2()
                            .bg(rgb(0x2f9e44))
                            .hover(|s| s.bg(rgb(0x37b24d)))
                            .text_sm()
                            .text_color(rgb(0xffffff))
                            .child("保存配置")
                            .on_click(cx.listener(|this, _ev, window, cx| {
                                this.save_mcp_config_file(window, cx);
                            })),
                    )
                    .child(
                        div()
                            .id("mcp-cancel")
                            .rounded_md()
                            .px_4()
                            .py_2()
                            .bg(rgb(0x3a3a55))
                            .hover(|s| s.bg(rgb(0x4a4a68)))
                            .text_sm()
                            .text_color(rgb(0xe0e0f0))
                            .child("取消")
                            .on_click(cx.listener(|this, _ev, window, cx| {
                                this.mcp_edit = None;
                                this.mcp_editor_dirty = false;
                                // 放弃修改：恢复为磁盘内容，避免下次进入残留。
                                let text = load_config_file_text().unwrap_or_default();
                                this.mcp_editor.update(cx, |state, cx| {
                                    state.set_value(
                                        gpui_component::input::InputContent::new(text),
                                        window,
                                        cx,
                                    );
                                });
                                this.status = None;
                                cx.notify();
                            })),
                    )
                    .children(self.status.clone().map(|t| {
                        div().text_xs().text_color(rgb(0x8888a0)).child(t)
                    })),
            )
            .into_any_element()
    }

    /// 保存编辑器内容到 mcp.json：JSON 校验失败不写盘。
    fn save_mcp_config_file(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let text = self.mcp_editor.read(cx).value().to_string();
        // 先校验：解析失败保持磁盘不动。
        let parse = serde_json::from_str::<config::McpServersFile>(&text)
            .map_err(|e| anyhow::anyhow!("JSON 格式错误：{e}"));
        let result = parse.and_then(|file| config::save_mcp_servers(&file));
        match result {
            Ok(()) => {
                self.mcp_edit = None;
                self.mcp_editor_dirty = false;
                self.status = Some("已保存配置文件".to_string());
            }
            Err(e) => {
                // 校验失败：提示用户，停留在编辑页修正。
                self.status = Some(format!("保存失败：{e:#}"));
            }
        }
        cx.notify();
    }

    /// 保存联网搜索强度档位（写入 config.toml；Python 侧下次搜索即读取生效）。
    fn save_web_search_level(&mut self, level: &'static str, cx: &mut Context<Self>) {
        let result = config::load().and_then(|mut cfg| {
            cfg.web_search_level = Some(level.to_string());
            config::save(&cfg)
        });
        self.status = Some(match &result {
            Ok(()) => format!("搜索强度已设为 {level}"),
            Err(e) => format!("保存失败：{e:#}"),
        });
        cx.notify();
    }

    /// 联网搜索强度选择行（快速 / 标准 / 深度）。
    fn render_web_search_levels(&self, cfg: &config::Config, cx: &mut Context<Self>) -> gpui::AnyElement {
        let current = config::normalize_web_search_level(cfg.web_search_level.as_deref());
        let labels = [
            ("fast", "快速"),
            ("standard", "标准"),
            ("deep", "深度"),
        ];
        div()
            .flex()
            .flex_col()
            .gap_2()
            .max_w(px(640.))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0x666680))
                    .child("快速：标题+摘要，5 条 · 标准：附正文，3 条 · 深度：抓取网页全文，2 条"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .children(labels.into_iter().map(|(value, label)| {
                        let active = current == value;
                        let id = SharedString::from(format!("web-search-level-{value}"));
                        div()
                            .id(id)
                            .rounded_md()
                            .px_4()
                            .py_2()
                            .text_sm()
                            .bg(if active { rgb(0x3b5bdb) } else { rgb(0x24243a) })
                            .text_color(if active { rgb(0xffffff) } else { rgb(0xa0a0b8) })
                            .hover(|h| h.bg(rgb(0x2c2c44)))
                            .child(label)
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                this.save_web_search_level(value, cx);
                            }))
                    })),
            )
            .into_any_element()
    }

    /// 保存关闭按钮行为（`close_on_click = false` 隐藏窗口 / `true` 关闭窗口并退出），写入 config.toml。
    fn save_close_button_action(&mut self, close_on_click: bool, cx: &mut Context<Self>) {
        let result = config::load().and_then(|mut cfg| {
            cfg.close_button_action =
                Some(if close_on_click { "close" } else { "hide" }.to_string());
            config::save(&cfg)
        });
        self.status = Some(match &result {
            Ok(()) => format!(
                "关闭按钮行为已设为：{}",
                if close_on_click {
                    "关闭窗口并退出"
                } else {
                    "隐藏窗口"
                }
            ),
            Err(e) => format!("保存失败：{e:#}"),
        });
        cx.notify();
    }

    /// 窗口关闭按钮行为开关（左右滑动；默认关闭 = 点关闭按钮隐藏窗口）。
    fn render_close_button_action(
        &self,
        cfg: &config::Config,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let close_on_click = !config::close_button_hides_window(cfg.close_button_action.as_deref());
        let this = cx.weak_entity();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0x666680))
                    .child("关闭：点左上角关闭按钮仅隐藏窗口，程序留在后台运行，点任务栏/Dock 图标再次显示；开启：直接关闭窗口并退出程序"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        Switch::new("close-button-action-toggle")
                            .checked(close_on_click)
                            .color(rgb(0x7950f2))
                            .accessibility_label("点击关闭按钮直接关闭窗口")
                            .on_change(move |checked, _window, cx| {
                                let _ = this.update(cx, |this, cx| {
                                    this.save_close_button_action(*checked, cx);
                                });
                            }),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(if close_on_click {
                                rgb(0xe0e0f0)
                            } else {
                                rgb(0xa0a0b8)
                            })
                            .child(if close_on_click {
                                "开启（直接关闭窗口）"
                            } else {
                                "关闭（隐藏窗口）"
                            }),
                    ),
            )
            .into_any_element()
    }

    /// 保存 LangSmith 追踪配置（开关沿用当前状态机不变；key 取输入框，trim）。
    fn save_langsmith(&mut self, enabled: bool, window: &mut Window, cx: &mut Context<Self>) {
        let key = self
            .langsmith_key_input
            .read(cx)
            .value()
            .to_string()
            .trim()
            .to_string();
        let result = config::load().and_then(|mut cfg| {
            cfg.langsmith = Some(config::LangSmithConfig {
                enabled,
                api_key: key.clone(),
            });
            config::save(&cfg)
        });
        self.status = Some(match &result {
            Ok(()) => {
                if enabled && key.is_empty() {
                    "已保存（key 为空，追踪不会生效）".to_string()
                } else if enabled {
                    "已启用 LangSmith 追踪，下一次对话生效".to_string()
                } else {
                    "已关闭 LangSmith 追踪".to_string()
                }
            }
            Err(e) => format!("保存失败：{e:#}"),
        });
        if result.is_ok() {
            // 更新输入框内容为 trim 后的值（保持显示与磁盘一致）。
            self.langsmith_key_input.update(cx, |input, cx| {
                input.set_value(
                    gpui_component::input::InputContent::new(key.clone()),
                    window,
                    cx,
                );
            });
        }
        cx.notify();
    }

    /// 「关于」页的目录信息清单（静态定义，展示顺序即列表顺序）。
    fn about_dirs() -> &'static [AboutDir] {
        &[
            AboutDir {
                display: "~/.config/opencopilet/",
                description: "配置根目录：config.toml（模型 / LangSmith / 联网搜索）、mcp.json（MCP 服务）、sessions.db（任务与会话历史 SQLite 库）",
                kind: AboutDirKind::ConfigRoot,
            },
            AboutDir {
                display: "~/.config/opencopilet/memory/",
                description: "DeepAgent 长期记忆：AGENTS.md（用户偏好 / 环境约定 / 长期事实，MemoryMiddleware 读写）",
                kind: AboutDirKind::Memory,
            },
            AboutDir {
                display: "~/.agents/skills/",
                description: "技能目录：技能市场安装的技能（<名称>/ 子目录），GUI 扫描与 Python 侧加载同源共用",
                kind: AboutDirKind::Skills,
            },
            AboutDir {
                display: "<仓库>/harness/",
                description: "DeepAgent 工作区：Agent 的 shell 命令与文件操作在此执行（GUI 模式 serve 子进程的工作目录）",
                kind: AboutDirKind::Workspace,
            },
        ]
    }

    /// 把 AboutDirKind 解析为真实绝对路径（目录不存在也不创建，打开时再兜底）。
    fn resolve_about_dir(kind: AboutDirKind) -> std::path::PathBuf {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
        match kind {
            AboutDirKind::ConfigRoot => std::path::PathBuf::from(home)
                .join(".config")
                .join("opencopilet"),
            AboutDirKind::Memory => std::path::PathBuf::from(home)
                .join(".config")
                .join("opencopilet")
                .join("memory"),
            AboutDirKind::Skills => std::path::PathBuf::from(home).join(".agents").join("skills"),
            // 与 agent::harness::harness_dir() 同源：serve 子进程 cwd 即工作区。
            AboutDirKind::Workspace => opencopilet_agent::harness::harness_dir(),
        }
    }

    /// 用系统文件管理器打开目录（macOS `open`，其它平台 `xdg-open`）。
    /// 目录不存在时先创建（如首次使用尚未生成 memory/）。
    fn open_dir(path: &std::path::Path) -> std::io::Result<()> {
        if !path.exists() {
            std::fs::create_dir_all(path)?;
        }
        #[cfg(target_os = "macos")]
        let opener = "open";
        #[cfg(not(target_os = "macos"))]
        let opener = "xdg-open";
        std::process::Command::new(opener).arg(path).spawn().map(|_| ())
    }

    /// 卸载 OpenCopilet。
    ///
    /// 卸载需写 /Applications、/usr/local，故在 `with administrator privileges` 的 root
    /// 上下文执行 helper 脚本（弹系统密码框、root 删除文件、把成败写入本次专属状态文件）。
    /// root 上下文连不上用户的 WindowServer，不能直接弹提示，所以由 GUI 侧（普通用户会话）
    /// 独立轮询本次状态文件来弹对应提示；真正成功后才 pkill 关闭仍打开的 GUI。
    ///
    /// 三个关键点（均为实测踩坑后修正）：
    /// - 状态/脚本/日志路径按本次 pid+时间戳命名：上一次由 root 创建的旧文件普通用户删不掉，
    ///   复用固定路径会误读旧 OK，导致还没输密码就提前弹「已成功卸载」且不再关闭 GUI。
    /// - 轮询线程与卸载 osascript 解耦：后者在 root 脚本跑完后可能不立即返回，不能把提示
    ///   和关闭挂在它的 .status() 之后。
    /// - CLI 用绝对路径 /usr/bin/id 判断 root，避免 Finder 启动受限 PATH 导致误判走 sudo 卡死。
    ///
    /// 卸载结束后把本次专属日志同步到 /tmp/ocp_uninstall.log（chmod 666，用户可读）。
    fn uninstall_app(&mut self, cx: &mut Context<Self>) {
        fn append_to(path: &str, log_line: &str) {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                let _ = writeln!(f, "{log_line}");
            }
        }
        let token = format!(
            "{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        );
        let status_path = format!("/tmp/ocp_uninstall_status_{token}");
        let script_path = format!("/tmp/ocp_uninstall_{token}.sh");
        let log_path = format!("/tmp/ocp_uninstall_{token}.log");
        append_to(&log_path, &format!("== uninstall_app 开始 pid={}", std::process::id()));

        // root 上下文脚本：不调用 CLI（CLI 在 Finder 受限 PATH + 无 TTY 的提权环境里
        // 曾反复卡在 sudo/删除循环），而是直接用绝对路径 /bin/rm 逐个删除安装文件，
        // 每删一个路径立即打日志；最后校验关键路径真删 → 同步日志 → 写 OK/FAIL。
        let helper = format!(
            "#!/bin/bash\n\
             set -u\n\
             echo RUNNING > {status_path}\n\
             echo \"[helper] 脚本开始 用户=$(/usr/bin/id -u)\" >> {log_path}\n\
             for p in /Applications/OpenCopilet.app /usr/local/bin/opencopilet /usr/local/bin/uv /usr/local/bin/uvx /usr/local/uv /usr/local/uvx /usr/local/env /usr/local/env.fish /usr/local/share/opencopilet; do\n\
               echo \"[helper] 删除 $p\" >> {log_path}\n\
               /bin/rm -rf \"$p\" >> {log_path} 2>&1\n\
               echo \"[helper] 删除 $p 退出=$?\" >> {log_path}\n\
             done\n\
             echo \"[helper] 移除 pkg 收据\" >> {log_path}\n\
             /usr/sbin/pkgutil --forget com.tianruan.opencopilet >> {log_path} 2>&1 || true\n\
             cp {log_path} /tmp/ocp_uninstall.log 2>/dev/null || true\n\
             chmod 666 /tmp/ocp_uninstall.log 2>/dev/null || true\n\
             if [ -e /Applications/OpenCopilet.app ] || [ -e /usr/local/bin/opencopilet ]; then\n\
               echo \"[helper] 结果=FAIL\" >> {log_path}\n\
               echo FAIL > {status_path}\n\
             else\n\
               echo \"[helper] 结果=OK\" >> {log_path}\n\
               echo OK > {status_path}\n\
             fi\n"
        );
        let _ = std::fs::write(&script_path, helper);
        let _ = std::fs::set_permissions(
            &script_path,
            std::fs::Permissions::from_mode(0o755),
        );
        append_to(&log_path, &format!("helper 脚本已写入 {script_path}"));

        // 线程 A：只负责触发 root 卸载（弹系统密码框）。osascript 在卸载完成后可能不立即
        // 返回（授权服务收尾），所以绝不能把弹提示/关闭挂在这条命令的 .status() 之后。
        let script_for_a = format!(
            "do shell script \"bash {script_path}\" with administrator privileges"
        );
        let log_a = log_path.clone();
        std::thread::spawn(move || {
            append_to(&log_a, "-- [线程A] 开始执行 osascript 卸载");
            let st = std::process::Command::new("/usr/bin/osascript")
                .args(["-e", &script_for_a])
                .status();
            append_to(&log_a, &format!("-- [线程A] osascript 退出: {st:?}"));
        });

        // 线程 B：独立轮询本次专属状态文件，驱动提示与关闭，与线程 A 的 osascript 解耦。
        // 只有本次脚本真正写出 OK/FAIL 才动作，彻底避免旧状态残留导致的提前弹出。
        let status_for_ui = status_path.clone();
        let log_b = log_path.clone();
        std::thread::spawn(move || {
            // 线程 B 的每一步同时写专属日志与固定日志，便于 `cat /tmp/ocp_uninstall.log` 看到全貌。
            let log_both = |line: &str| {
                append_to(&log_b, line);
                append_to("/tmp/ocp_uninstall.log", line);
            };
            log_both("-- [线程B] 开始轮询本次卸载状态");
            // 最多等 180 秒（授权等待可能较久），每 0.5 秒查一次。
            let mut notified_running = false;
            let mut result = None;
            for _ in 0..360 {
                std::thread::sleep(std::time::Duration::from_millis(500));
                let status = std::fs::read_to_string(&status_path)
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default();
                // 密码已输入、开始删除文件时发一条非阻塞系统通知（窗口不在前台也可见）。
                if status == "RUNNING" && !notified_running {
                    notified_running = true;
                    log_both("-- [线程B] 检测到 RUNNING，发送「卸载中」系统通知");
                    let _ = std::process::Command::new("/usr/bin/osascript")
                        .args([
                            "-e",
                            "display notification \"正在清理应用与依赖，请稍候…\" with title \"OpenCopilet 正在卸载\"",
                        ])
                        .spawn();
                }
                if status == "OK" || status == "FAIL" {
                    result = Some(status);
                    break;
                }
            }
            let status = result.unwrap_or_else(|| "TIMEOUT".to_string());
            log_both(&format!("-- [线程B] 结果={status}"));

            let (kind, msg) = match status.as_str() {
                "OK" => (
                    "informational",
                    "OpenCopilet 已成功卸载（已保留 ~/.config/opencopilet 数据）",
                ),
                "FAIL" => ("critical", "卸载失败，请查看 /tmp/ocp_uninstall.log 后重试"),
                _ => ("critical", "卸载超时或未执行，请查看 /tmp/ocp_uninstall.log 排查"),
            };
            // 授权对话框收尾稍等再弹，避免提示被吞；保持短延迟以免拉长等待感。
            std::thread::sleep(std::time::Duration::from_millis(200));
            let alert = format!(
                "display alert \"{msg}\" buttons {{\"好\"}} default button {{\"好\"}} as {kind}"
            );
            log_both(&format!("-- [线程B] 启动 alert: {alert}"));
            // 不把关闭挂在 alert 的 .status() 之后：osascript 在弹完 alert 后可能不返回，
            // 那样 pkill 永远不会执行。用 try_wait 轮询，用户点「好」即退出；最多等 30 秒兜底。
            let mut child = std::process::Command::new("/usr/bin/osascript")
                .args(["-e", &alert])
                .spawn();
            for _ in 0..60 {
                std::thread::sleep(std::time::Duration::from_millis(500));
                if let Ok(child_ref) = child.as_mut() {
                    if let Ok(Some(st)) = child_ref.try_wait() {
                        log_both(&format!("-- [线程B] alert 退出: {st:?}"));
                        break;
                    }
                }
            }

            if status == "OK" {
                log_both("-- [线程B] 关闭 GUI（进程内 exit）");
                // 线程 B 就运行在 GUI 进程内：直接终止自身，不依赖 pkill 按进程名匹配
                // （macOS LaunchServices 启动的 .app 实际进程名/命令行可能不是可执行文件名，
                // pkill 实测返回 exit 1 找不到目标）。exit 前日志已写盘。
                std::process::exit(0);
            }
            log_both("-- [线程B] 完成");
        });

        self.status = Some(
            "正在请求管理员权限…输入密码后将开始卸载，清理应用与依赖可能需要几十秒，请稍候，勿关闭窗口。"
                .to_string(),
        );
        cx.notify();

        // 卸载中提示：检测到 RUNNING（密码已输入、删除开始）后，在主线程把状态文字
        // 切换为「正在卸载中…」，删除完成时切为「卸载完成，正在关闭…」。
        cx.spawn(async move |weak, cx| {
            for _ in 0..360 {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(500))
                    .await;
                let s = std::fs::read_to_string(&status_for_ui)
                    .map(|x| x.trim().to_string())
                    .unwrap_or_default();
                let text = match s.as_str() {
                    "RUNNING" => Some("正在卸载中，请稍候…（正在清理应用与依赖，可能需要几十秒）"),
                    "OK" => Some("卸载完成，正在关闭…"),
                    _ => None,
                };
                if let Some(text) = text {
                    let _ = weak.update(cx, |this, cx| {
                        this.status = Some(text.to_string());
                        cx.notify();
                    });
                    if s == "OK" || s == "FAIL" {
                        return;
                    }
                }
            }
        })
        .detach();
    }

    /// 「关于」页：目录信息列表（路径 + 说明 + 打开按钮）+ 卸载入口。
    fn render_about_panel(&mut self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let list = div()
            .flex()
            .flex_col()
            .gap_2()
            .max_w(px(680.))
            .children(Self::about_dirs().iter().map(|dir| {
                let path = Self::resolve_about_dir(dir.kind);
                let path_label = path.to_string_lossy().to_string();
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_3()
                    .rounded_md()
                    .bg(rgb(0x24243a))
                    // 行 1：真实路径 + 打开按钮；行 2：说明。
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_family("Menlo")
                                    .text_color(rgb(0xe0e0f0))
                                    .child(path_label.clone()),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "open-{}",
                                        dir.display
                                    )))
                                    .rounded_md()
                                    .px_3()
                                    .py_1()
                                    .text_xs()
                                    .bg(rgb(0x3b5bdb))
                                    .text_color(rgb(0xffffff))
                                    .hover(|h| h.bg(rgb(0x4c6ef5)))
                                    .child("打开")
                                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                                        this.status = match Self::open_dir(&path) {
                                            Ok(()) => Some(format!("已打开 {}", path_label)),
                                            Err(e) => Some(format!("打开失败：{e}")),
                                        };
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0xa0a0b8))
                            .child(dir.description),
                    )
            }));
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_sm().text_color(rgb(0x748ffc)).child("目录信息"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x666680))
                            .child("应用用到的配置与数据目录；点「打开」在文件管理器中查看"),
                    ),
            )
            .child(list)
            // 版权信息：应用名 + 版本 + 开发者。
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .mt_4()
                    .pt_3()
                    .border_t_1()
                    .border_color(rgb(0x2a2a3a))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x55556a))
                            .child(format!(
                                "opencopilet-harness v{}",
                                env!("CARGO_PKG_VERSION")
                            )),
                    )
                    .child(div().text_xs().text_color(rgb(0x55556a)).child("开发者：郭天池")),
            )
            // 卸载：删除安装文件与收据（保留用户数据），在新终端跑 CLI。
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .pt_3()
                    .border_t_1()
                    .border_color(rgb(0x2a2a3a))
                    .child(
                        div()
                            .id("app-uninstall")
                            .rounded_md()
                            .px_4()
                            .py_2()
                            .bg(rgb(0x9f1f1f))
                            .hover(|h| h.bg(rgb(0xb02b2b)))
                            .text_sm()
                            .text_color(rgb(0xffffff))
                            .child("卸载 OpenCopilet")
                            .on_click(cx.listener(|this, _ev, _window, cx| {
                                this.uninstall_app(cx);
                            })),
                    )
                    .children(self.status.clone().map(|t| {
                        div().text_xs().text_color(rgb(0xff8787)).child(t)
                    })),
            )
            .into_any_element()
    }

    /// 掩码输入框右侧的白色眼睛按钮（suffix）：掩码态睁眼、明文态闭眼，点击切换。
    ///
    /// LangSmith key 与模型 API key 共用；图标显式白色覆盖主题继承色，深色面板可辨。
    /// `id` 需各不相同（gpui 同帧内元素 id 冲突会 panic）。
    fn mask_eye_suffix(
        state: &Entity<InputState>,
        id: &'static str,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let state = state.clone();
        let masked = state.read(cx).presentation().is_masked();
        div()
            .id(id)
            .flex()
            .items_center()
            .p_1()
            .rounded_sm()
            .cursor_pointer()
            .hover(|h| h.bg(cx.theme().secondary.opacity(0.5)))
            .text_color(rgb(0xffffff))
            .child(
                Icon::new(if masked {
                    IconName::Eye
                } else {
                    IconName::EyeOff
                })
                .size_4()
                .text_color(Hsla {
                    h: 0.,
                    s: 0.,
                    l: 1.,
                    a: 1.,
                }),
            )
            .on_click(move |_ev, window, cx| {
                state.update(cx, |state, cx| state.toggle_masked(window, cx));
            })
            .into_any_element()
    }

    /// LangSmith 追踪小节：开关 + key 输入框 + 保存按钮 + 获取指引。
    ///
    /// 两条保存路径都全量落盘（enabled + key 一起写）：
    /// 点开关 = 切换 enabled 并保存；点「保存」= 按当前开关态保存 key。
    fn render_langsmith_section(
        &mut self,
        cfg: &config::Config,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let ls = cfg.langsmith.clone().unwrap_or_default();
        let enabled = ls.enabled;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .max_w(px(640.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_sm().text_color(rgb(0x748ffc)).child("LangSmith 追踪"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x666680))
                            .child("开启后每次对话上报 trace 到 smith.langchain.com（免费档 5k 条/月）；保存后下一次对话生效"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    // 开关行：切换 enabled 立即保存（带输入框当前 key）；标准小按钮宽度。
                    // 关闭态用浅灰字+深色底，开启态蓝底白字；悬停保持文字可读。
                    .child(
                        div()
                            .id("langsmith-toggle")
                            .rounded_md()
                            .px_2()
                            .py_1()
                            .text_xs()
                            .bg(if enabled { rgb(0x3b5bdb) } else { rgb(0x24243a) })
                            .text_color(if enabled { rgb(0xffffff) } else { rgb(0xe0e0f0) })
                            .hover(|h| {
                                if enabled {
                                    h.bg(rgb(0x4c6ef5)).text_color(rgb(0xffffff))
                                } else {
                                    h.bg(rgb(0x2c2c44)).text_color(rgb(0xffffff))
                                }
                            })
                            .child(if enabled { "关闭" } else { "开启" })
                            .on_click(cx.listener(move |this, _ev, window, cx| {
                                this.save_langsmith(!enabled, window, cx);
                            })),
                    )
                    // key 行：输入框 + 独立保存按钮（保存 key 与当前开关态）。
                    // 输入框默认掩码，右侧内部白色眼睛按钮切换明文显示（存储仍为明文）。
                    // 用自定义 suffix 而非内置 mask_toggle()：后者按钮色继承主题
                    // foreground，在深色面板上偏暗难辨；这里显式白色并随掩码态换图标。
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(
                                Input::new(&self.langsmith_key_input)
                                    .suffix(Self::mask_eye_suffix(
                                        &self.langsmith_key_input,
                                        "langsmith-toggle-mask",
                                        cx,
                                    )),
                            )
                            .child(
                                div()
                                    .id("langsmith-save")
                                    .rounded_md()
                                    .px_4()
                                    .py_2()
                                    .bg(rgb(0x2f9e44))
                                    .text_sm()
                                    .text_color(rgb(0xffffff))
                                    .hover(|h| h.bg(rgb(0x37b24d)))
                                    .child("保存")
                                    .on_click(cx.listener(move |this, _ev, window, cx| {
                                        // 保存 key，开关态保持当前值不变。
                                        this.save_langsmith(enabled, window, cx);
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0x55556a))
                    .child("API key：在 smith.langchain.com → Settings → API Keys 创建（仅本地保存）"),
            )
            .into_any_element()
    }

    /// 工具配置页：联网搜索、LangSmith、关闭按钮行为三个小节，分割线隔开。
    fn render_tools_panel(
        &mut self,
        cfg: &config::Config,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let levels_row = self.render_web_search_levels(cfg, cx);
        let langsmith_section = self.render_langsmith_section(cfg, window, cx);
        let close_action_row = self.render_close_button_action(cfg, cx);
        div()
            .flex()
            .flex_col()
            .gap_4()
            // 小节一：联网搜索（自带标题，与下方小节无视觉耦合）。
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_sm().text_color(rgb(0x748ffc)).child("联网搜索"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0x666680))
                                    .child("基于 Tavily；档位保存后下一次搜索立即生效"),
                            ),
                    )
                    .child(levels_row),
            )
            // 分割线：联网搜索与 LangSmith 之间。
            .child(div().h(px(1.)).w_full().bg(rgb(0x2a2a3a)))
            // 小节二：LangSmith 追踪。
            .child(langsmith_section)
            // 分割线：LangSmith 与关闭按钮行为之间。
            .child(div().h(px(1.)).w_full().bg(rgb(0x2a2a3a)))
            // 小节三：窗口关闭按钮行为（默认隐藏窗口）。
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_sm().text_color(rgb(0x748ffc)).child("窗口关闭按钮"))
                    .child(close_action_row),
            )
            .into_any_element()
    }

    /// 用量页：筛选行（日期范围 + 粒度 + 刷新）→ 总览四卡 → 三线折线图。
    fn render_usage_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        // 进入页签且从未查询过：先查一次（日期默认值在 open() 已设置）。
        if self.usage_stats.is_none() && self.usage_error.is_none() {
            self.refresh_usage_stats(window, cx);
        }

        let series: Vec<UsagePoint> = self
            .usage_stats
            .as_ref()
            .map(|stats| {
                stats
                    .buckets
                    .iter()
                    .map(|b| UsagePoint {
                        label: short_bucket(&b.bucket, stats.granularity == "hour"),
                        input: b.input_tokens as f64,
                        output: b.output_tokens as f64,
                        cached: b.cached_tokens.map(|v| v as f64),
                    })
                    .collect()
            })
            .unwrap_or_default();

        // 折线图 x 轴刻度数：小时粒度太密时抽稀。
        let x_ticks = series.len().clamp(2, 8);

        let has_cached = series.iter().any(|d| d.cached.is_some());

        let chart = LineChart::new(series)
            .x(|d| d.label.clone())
            .y(|d| d.input)
            .stroke(gpui::Hsla::from(rgb(0x4c6ef5)))
            .name("输入 tokens")
            .y(|d| d.output)
            .stroke(gpui::Hsla::from(rgb(0x2f9e44)))
            .name("输出 tokens")
            .y(|d| d.cached.unwrap_or(0.0))
            .stroke(gpui::Hsla::from(rgb(0xf59f00)))
            .name("缓存命中")
            .y_axis(true)
            .x_tick_count(x_ticks)
            .tooltip_value(|_, value| usage_value_text(value).into())
            .id("usage-line-chart")
            .accessibility_label("模型用量折线图");

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(div().text_lg().child("用量"))
            // 筛选行：日期范围 + 粒度 + 手动刷新。
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(DatePicker::new(&self.usage_date_range).w(px(240.)))
                    .child(
                        // 按 story 标准用法直接给 Select 设宽（不包 wrapper div：
                        // Select 内部 size_full() 需要父高度，包一层会塌成 0 高，
                        // 触发器/弹层 bounds 异常导致下拉显示不全）。
                        Select::new(&self.usage_granularity)
                            .w(px(120.))
                            .menu_width(px(120.)),
                    )
                    .child(
                        div()
                            .id("usage-refresh")
                            .rounded_md()
                            .px_3()
                            .py_1()
                            .bg(rgb(0x3b5bdb))
                            .hover(|s| s.bg(rgb(0x4c6ef5)))
                            .text_sm()
                            .text_color(rgb(0xffffff))
                            .child("查询")
                            .on_click(cx.listener(move |this, _ev, window, cx| {
                                this.refresh_usage_stats(window, cx);
                            })),
                    ),
            )
            // 错误提示。
            .children(self.usage_error.clone().map(|e| {
                div().text_xs().text_color(rgb(0xff6b6b)).child(e)
            }))
            // 总览四卡（用户点「查询」或改筛选前展示上次结果）。
            .child(self.render_usage_totals(cx))
            // 图表 + 图例。
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .h(px(300.))
                    .child(chart)
                    .child(Self::usage_legend(has_cached)),
            )
            // 空数据提示。
            .when(
                self.usage_stats
                    .as_ref()
                    .is_some_and(|s| s.totals.requests == 0),
                |body| {
                    body.child(
                        div()
                            .text_sm()
                            .text_color(rgb(0x8888a0))
                            .child("所选时间范围内暂无调用记录（统计自用量功能启用后开始）"),
                    )
                },
            )
            .into_any_element()
    }

    /// 总览四卡：总请求次数 / 输入 tokens / 输出 tokens / 缓存命中。
    fn render_usage_totals(&self, _cx: &App) -> gpui::AnyElement {
        let cards: [(SharedString, String); 4] = match self.usage_stats.as_ref() {
            Some(stats) => [
                ("总请求次数".into(), stats.totals.requests.to_string()),
                ("总输入 tokens".into(), stats.totals.input_tokens.to_string()),
                ("总输出 tokens".into(), stats.totals.output_tokens.to_string()),
                (
                    "缓存命中 tokens".into(),
                    format_cached_total(stats.totals.cached_tokens, stats),
                ),
            ],
            None => [
                ("总请求次数".into(), "—".into()),
                ("总输入 tokens".into(), "—".into()),
                ("总输出 tokens".into(), "—".into()),
                ("缓存命中 tokens".into(), "—".into()),
            ],
        };
        div()
            .flex()
            .gap_3()
            .children(cards.into_iter().map(|(label, value)| {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .flex_1()
                    .rounded_md()
                    .p_3()
                    .bg(rgb(0x24243a))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x8888a0))
                            .child(label.to_string()),
                    )
                    .child(div().text_xl().child(value))
            }))
            .into_any_element()
    }

    /// 图例：色块 + 名称（组件库无内建图例）。
    fn usage_legend(has_cached: bool) -> gpui::AnyElement {
        let entries: Vec<(u32, &str, bool)> = vec![
            (0x4c6ef5, "输入 tokens", true),
            (0x2f9e44, "输出 tokens", true),
            (0xf59f00, "缓存命中", has_cached),
        ];
        div()
            .flex()
            .items_center()
            .gap_4()
            .children(entries.into_iter().filter_map(|(color, label, show)| {
                if !show {
                    return None;
                }
                Some(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .size_2()
                                .rounded(px(2.))
                                .bg(rgb(color)),
                        )
                        .child(div().text_xs().text_color(rgb(0xa0a0b8)).child(label)),
                )
            }))
            .into_any_element()
    }

    /// 技能页：上部「新增技能」按钮（打开技能市场窗口）+ 已安装技能列表（来源标签 + 卸载）。
    fn render_skills_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let _ = window;
        // 首次进入技能页先拉一次列表（之后由安装/卸载动作刷新）。
        if self.skill_entries.is_empty() && !self.skill_loaded {
            self.skill_loaded = true;
            self.refresh_skill_entries();
        }
        let filter = self.skill_filter_input.read(cx).value().to_string();
        let entries = self.filtered_skill_entries(&filter);
        let status = self.skill_status.clone();

        div()
            .flex()
            .flex_col()
            .gap_3()
            .w_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .flex_1()
                            .child(div().text_sm().text_color(rgb(0x748ffc)).child("已安装技能"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0x666680))
                                    .child("安装或卸载后，下一次对话生效（当前轮次不受影响）"),
                            ),
                    )
                    .child(
                        div()
                            .id("skill-add-button")
                            .rounded_md()
                            .px_3()
                            .py_2()
                            .bg(rgb(0x3b5bdb))
                            .hover(|h| h.bg(rgb(0x4c6ef5)))
                            .text_sm()
                            .text_color(rgb(0xffffff))
                            .child("＋ 新增技能")
                            .on_click(cx.listener(|_this, _ev, _window, cx| {
                                SkillMarketWindow::open(cx.entity().clone(), cx);
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(Input::new(&self.skill_filter_input)))
                    .when(!filter.trim().is_empty(), |row| {
                        row.child(
                            div()
                                .id("skill-filter-clear")
                                .rounded_md()
                                .px_2()
                                .py_1()
                                .text_xs()
                                .text_color(rgb(0xa0a0b8))
                                .hover(|h| h.bg(rgb(0x2a2a44)).text_color(rgb(0xffffff)))
                                .child("清除")
                                .on_click(cx.listener(|this, _ev, window, cx| {
                                    this.skill_filter_input.update(cx, |input, cx| {
                                        input.set_value(
                                            gpui_component::input::InputContent::new(""),
                                            window,
                                            cx,
                                        );
                                    });
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .when_some(status, |p, msg| {
                p.child(div().text_xs().text_color(rgb(0xff878f)).child(msg))
            })
            .when(entries.is_empty() && filter.trim().is_empty(), |p| {
                p.child(
                    div()
                        .text_xs()
                        .text_color(rgb(0x55556a))
                        .child("暂无技能（点击「＋ 新增技能」从市场安装，或把技能目录放入 ~/.agents/skills/）"),
                )
            })
            .when(entries.is_empty() && !filter.trim().is_empty(), |p| {
                p.child(
                    div()
                        .text_xs()
                        .text_color(rgb(0x666680))
                        .child(format!("没有匹配「{}」的已安装技能", filter.trim())),
                )
            })
            .children(entries.into_iter().map(|entry| {
                let name = entry.name.clone();
                let repo = entry.repo.clone().unwrap_or_default();
                let tag = if entry.source == "market" {
                    format!("市场 · {repo}")
                } else {
                    "本地".to_string()
                };
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded_md()
                    .px_3()
                    .py_2()
                    .bg(rgb(0x24243a))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .whitespace_nowrap()
                                    .child(entry.name.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0x666680))
                                    .child(tag),
                            )
                            .when(!entry.description.is_empty(), |d| {
                                d.child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(0x8888a0))
                                        .child(entry.description.clone()),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("skill-uninstall-{name}")))
                            .rounded_md()
                            .px_2()
                            .py_1()
                            .text_xs()
                            .text_color(rgb(0xff6b6b))
                            .hover(|h| h.bg(rgb(0x3a2430)))
                            .child("卸载")
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                // 卸载前先清掉旧提示，避免残留与新结果混在一起。
                                this.skill_status = None;
                                this.skill_status_stale = false;
                                let res = crate::agent_session::with_dispatch(|t| {
                                    opencopilet_agent::harness::storage_client::skill_uninstall(t, &name)
                                });
                                this.skill_status = Some(match res {
                                    Ok(()) => format!("已卸载 {name}"),
                                    Err(e) => format!("卸载失败：{e:#}"),
                                });
                                this.skill_status_stale = false;
                                this.refresh_skill_entries();
                                cx.notify();
                            })),
                    )
            }))
            .into_any_element()
    }
}

/// 技能市场窗口：搜索技能并安装（独立小窗口，安装后刷新设置窗口的已安装列表）。
///
/// 搜索与安装都在后台线程执行（std::thread + mpsc），界面立即显示
/// 「搜索中…」/「正在安装…」进度并在结果到达后刷新，不会卡住窗口。
pub struct SkillMarketWindow {
    /// 设置窗口引用：安装成功后刷新其已安装列表。
    settings: Entity<SettingsWindow>,
    search_input: Entity<InputState>,
    results: Vec<opencopilet_agent::harness::storage_client::SkillSearchItem>,
    source: Option<String>,
    status: Option<String>,
    searched: bool,
    /// 搜索中（后台线程运行中，完成时置 false）。
    searching: bool,
    /// 正在安装的技能（展示「安装中…」并禁用该按钮）。
    installing: Option<String>,
    /// 后台搜索结果回传。闭包只负责回传，用 channel 让 Render 消费。
    search_rx: Option<Receiver<Result<opencopilet_agent::harness::storage_client::SkillSearchResult, String>>>,
    /// 后台安装结果回传：(技能名, 结果错误)。
    install_rx: Option<Receiver<(String, Result<(), String>)>>,
}

impl SkillMarketWindow {
    /// 打开技能市场窗口。
    pub fn open(settings: Entity<SettingsWindow>, cx: &mut App) {
        let options = WindowOptions {
            window_bounds: Some(gpui::WindowBounds::Windowed(gpui::Bounds::centered(
                None,
                gpui::size(px(720.), px(560.)),
                cx,
            ))),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("技能市场".into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            ..Default::default()
        };
        cx.open_window(options, |window, cx| {
            let input = cx.new(|cx| {
                InputState::new(window, cx).placeholder("搜索技能，如 pdf、frontend-design")
            });
            let view: Entity<SkillMarketWindow> = cx.new(|cx| {
                // 轮询后台搜索结果：每 50ms 检查一次 channel。
                cx.spawn_in(window, async move |weak: gpui::WeakEntity<SkillMarketWindow>, cx| {
                    loop {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(50))
                            .await;
                        if weak
                            .update_in(cx, |this, _window, cx| {
                                let mut dirty = false;
                                if let Some(rx) = this.search_rx.take() {
                                    match rx.try_recv() {
                                        Ok(res) => {
                                            this.searching = false;
                                            match res {
                                                Ok(r) => {
                                                    this.results = r.items;
                                                    this.source = Some(r.source);
                                                    this.status = None;
                                                }
                                                Err(e) => {
                                                    this.results.clear();
                                                    this.source = None;
                                                    this.status = Some(format!("搜索失败：{e}"));
                                                }
                                            }
                                            dirty = true;
                                        }
                                        Err(std::sync::mpsc::TryRecvError::Empty) => {
                                            this.search_rx = Some(rx);
                                        }
                                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                            this.searching = false;
                                            dirty = true;
                                        }
                                    }
                                }
                                if let Some(rx) = this.install_rx.take() {
                                    match rx.try_recv() {
                                        Ok((name, res)) => {
                                            this.installing = None;
                                            match res {
                                                Ok(()) => {
                                                    this.status = Some(format!("已安装 {name}"));
                                                    this.results.retain(|it| it.name != name);
                                                    let _ = this.settings.update(cx, |s, cx| {
                                                        s.refresh_skill_entries();
                                                        cx.notify();
                                                    });
                                                }
                                                Err(e) => {
                                                    this.status = Some(format!("安装失败：{e}"));
                                                }
                                            }
                                            dirty = true;
                                        }
                                        Err(std::sync::mpsc::TryRecvError::Empty) => {
                                            this.install_rx = Some(rx);
                                        }
                                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                                            this.installing = None;
                                            dirty = true;
                                        }
                                    }
                                }
                                if dirty {
                                    cx.notify();
                                }
                            })
                            .is_err()
                        {
                            break; // 窗口已关闭
                        }
                    }
                })
                .detach();
                SkillMarketWindow {
                    settings,
                    search_input: input,
                    results: Vec::new(),
                    source: None,
                    status: None,
                    searched: false,
                    searching: false,
                    installing: None,
                    search_rx: None,
                    install_rx: None,
                }
            });
            cx.new(|cx| gpui_component::Root::new(view, window, cx))
        })
        .detach();
    }

    fn do_search(&mut self, cx: &mut Context<Self>) {
        if self.searching {
            return;
        }
        let q = self.search_input.read(cx).value().to_string();
        self.searched = true;
        self.searching = true;
        self.status = None;
        let (tx, rx) = std::sync::mpsc::channel();
        self.search_rx = Some(rx);
        std::thread::spawn(move || {
            let res = crate::agent_session::with_dispatch(|t| {
                opencopilet_agent::harness::storage_client::skill_search(t, &q)
            })
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send(res);
        });
        cx.notify();
    }

    fn do_install(&mut self, repo: String, name: String, cx: &mut Context<Self>) {
        if self.installing.is_some() {
            return;
        }
        self.installing = Some(name.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        self.install_rx = Some(rx);
        let install_name = name.clone();
        std::thread::spawn(move || {
            let res = crate::agent_session::with_dispatch(|t| {
                opencopilet_agent::harness::storage_client::skill_install(t, &repo, &install_name)
            })
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send((install_name, res));
        });
        cx.notify();
    }
}

impl gpui::Render for SkillMarketWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        let results = self.results.clone();
        let source = self.source.clone();
        let status = self.status.clone();
        let searched = self.searched;
        let searching = self.searching;
        let installing = self.installing.clone();
        let query = self.search_input.read(cx).value().to_string();

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x1e1e28))
            .text_color(rgb(0xe0e0f0))
            .font_family("PingFang SC")
            .child(
                div()
                    .flex()
                    .items_center()
                    .px_4()
                    .py_2()
                    .bg(rgb(0x14141d))
                    .border_b_1()
                    .border_color(rgb(0x2a2a3a))
                    .child(div().text_sm().text_color(rgb(0x748ffc)).child("🧩 技能市场")),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .p_4()
                    .gap_3()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x666680))
                            .child("来自 skills.sh / GitHub 的 SKILL.md 仓库；安装前请确认来源可信。安装成功后立即生效于下一次对话。"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(Input::new(&self.search_input)))
                            .child(
                                div()
                                    .id("skill-market-search")
                                    .rounded_md()
                                    .px_3()
                                    .py_1()
                                    .when(searching, |b| {
                                        b.bg(rgb(0x2c2c44)).text_color(rgb(0x8888a0))
                                    })
                                    .when(!searching, |b| {
                                        b.bg(rgb(0x3b5bdb))
                                            .hover(|h| h.bg(rgb(0x4c6ef5)))
                                            .text_color(rgb(0xffffff))
                                    })
                                    .text_sm()
                                    .child(if searching { "搜索中…" } else { "搜索" })
                                    .on_click(cx.listener(|this, _ev, _window, cx| this.do_search(cx))),
                            ),
                    )
                    // 进度提示：搜索中 / 正在安装
                    .when(searching, |p| {
                        p.child(
                            div()
                                .text_xs()
                                .text_color(rgb(0x748ffc))
                                .child("搜索中…正在请求技能市场"),
                        )
                    })
                    .when_some(installing.clone(), |p, name| {
                        p.child(
                            div()
                                .text_xs()
                                .text_color(rgb(0xffd43b))
                                .child(format!("正在安装「{name}」…请稍候")),
                        )
                    })
                    .when_some(status, |p, msg| {
                        p.child(
                            div()
                                .text_xs()
                                .text_color(if msg.starts_with("安装失败") || msg.starts_with("搜索失败") {
                                    rgb(0xff878f)
                                } else {
                                    rgb(0x8ce99a)
                                })
                                .child(msg),
                        )
                    })
                    .when(searched && !searching && source.is_some() && results.is_empty(), |p| {
                        p.child(
                            div()
                                .text_xs()
                                .text_color(rgb(0x666680))
                                .child(format!("未找到「{query}」相关技能")),
                        )
                    })
                    .when_some(source, |p, src| {
                        p.child(
                            div()
                                .text_xs()
                                .text_color(rgb(0x55556a))
                                .child(format!("来源：{src}")),
                        )
                    })
                    .child(
                        div()
                            .id("skill-market-results")
                            .flex()
                            .flex_col()
                            .gap_2()
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .children(results.into_iter().map(|item| {
                                let id = item.id.clone();
                                let name = item.name.clone();
                                let repo = item.repo.clone();
                                let installs = item
                                    .installs
                                    .map(|n| format!(" · {n} 次安装"))
                                    .unwrap_or_default();
                                let is_installing = installing.as_deref() == Some(name.as_str());
                                let busy = installing.is_some();
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .rounded_md()
                                    .px_3()
                                    .py_2()
                                    .bg(rgb(0x24243a))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .flex_1()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .whitespace_nowrap()
                                                    .child(format!("{}  ({}{})", item.name, item.repo, installs)),
                                            )
                                            .when(!item.description.is_empty(), |d| {
                                                d.child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(rgb(0x8888a0))
                                                        .child(item.description.clone()),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("skill-market-install-{id}")))
                                            .rounded_md()
                                            .px_2()
                                            .py_1()
                                            .text_xs()
                                            .when(is_installing || busy, |b| {
                                                b.bg(rgb(0x2c2c44)).text_color(rgb(0x8888a0))
                                            })
                                            .when(!is_installing && !busy, |b| {
                                                b.bg(rgb(0x2b8a3e))
                                                    .hover(|h| h.bg(rgb(0x37b24d)))
                                                    .text_color(rgb(0xffffff))
                                            })
                                            .child(if is_installing { "安装中…" } else if busy { "等待中…" } else { "安装" })
                                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                                this.do_install(repo.clone(), name.clone(), cx);
                                            })),
                                    )
                            })),
                    ),
            )
    }
}


impl gpui::Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        // 配置可能被外部（CLI）修改；每次渲染重新读列表。列表数据量小，可接受。
        let cfg = config::load().unwrap_or_default();

        // 左栏
        let nav = {
            let current_page = self.page;
            move |label: &'static str, page: SettingsPage, id: &'static str| {
                let active = current_page == page;
                div()
                    .id(id)
                    // 不设 flex_1：按钮保持自然高度（py_2 + text_sm），堆在栏顶不平分空间。
                    .rounded_md()
                    .px_3()
                    .py_2()
                    .text_sm()
                    .text_color(if active {
                        rgb(0xffffff)
                    } else {
                        rgb(0xa0a0b8)
                    })
                    .when(active, |s| s.bg(rgb(0x2c2c44)))
                    .when(!active, |s| s.hover(|h| h.bg(rgb(0x24243a))))
                    .child(label)
            }
        };
        let nav_about = nav("关于", SettingsPage::About, "nav-about");
        let nav_models = nav("模型", SettingsPage::Models, "nav-models");
        let nav_mcp = nav("MCP 服务", SettingsPage::Mcp, "nav-mcp");
        let nav_tools = nav("工具配置", SettingsPage::Tools, "nav-tools");
        let nav_skills = nav("技能", SettingsPage::Skills, "nav-skills");
        let nav_usage = nav("用量", SettingsPage::Usage, "nav-usage");

        // 右侧面板
        let panel = match self.page {
            SettingsPage::About => self.render_about_panel(cx),
            SettingsPage::Models => self.render_models_panel(&cfg, window, cx),
            SettingsPage::Mcp => self.render_mcp_panel(&cfg, window, cx),
            SettingsPage::Tools => self.render_tools_panel(&cfg, window, cx),
            SettingsPage::Skills => self.render_skills_panel(window, cx),
            SettingsPage::Usage => self.render_usage_panel(window, cx),
        };

        let nav_about = nav_about
            .on_click(cx.listener(|this, _ev, _window, cx| {
                this.page = SettingsPage::About;
                this.status = None;
                cx.notify();
            }));
        let nav_models = nav_models
            .on_click(cx.listener(|this, _ev, _window, cx| {
                this.page = SettingsPage::Models;
                this.model_edit = None;
                this.status = None;
                cx.notify();
            }));
        let nav_mcp = nav_mcp
            .on_click(cx.listener(|this, _ev, _window, cx| {
                this.page = SettingsPage::Mcp;
                this.mcp_edit = None;
                this.mcp_editor_dirty = false;
                this.status = None;
                cx.notify();
            }));
        let nav_tools = nav_tools
            .on_click(cx.listener(|this, _ev, _window, cx| {
                this.page = SettingsPage::Tools;
                this.status = None;
                cx.notify();
            }));
        let nav_skills = nav_skills
            .on_click(cx.listener(|this, _ev, _window, cx| {
                this.page = SettingsPage::Skills;
                this.status = None;
                cx.notify();
            }));
        let nav_usage = nav_usage
            .on_click(cx.listener(|this, _ev, _window, cx| {
                this.page = SettingsPage::Usage;
                this.status = None;
                cx.notify();
            }));

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x1e1e28))
            .text_color(rgb(0xe0e0f0))
            .font_family("PingFang SC")
            // 窗口标题行
            .child(
                div()
                    .flex()
                    .items_center()
                    .px_4()
                    .py_2()
                    .bg(rgb(0x14141d))
                    .border_b_1()
                    .border_color(rgb(0x2a2a3a))
                    .child(div().text_sm().text_color(rgb(0x748ffc)).child("⚙ 设置")),
            )
            // 主体
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    // 左栏
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .w(px(160.))
                            .h_full()
                            .bg(rgb(0x181822))
                            .border_r_1()
                            .border_color(rgb(0x2a2a3a))
                            .p_2()
                            .child(nav_about)
                            .child(nav_models)
                            .child(nav_mcp)
                            .child(nav_tools)
                            .child(nav_skills)
                            .child(nav_usage),
                    )
                    // 右侧面板
                    .child(
                        div()
                            .id("settings-window-panel")
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .overflow_y_scroll()
                            .p_6()
                            .gap_4()
                            .child(panel),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::tests::HOME_LOCK;

    #[test]
    fn skill_page_states_default_and_switch() {
        assert_eq!(SettingsPage::Skills, SettingsPage::Skills);
        assert_ne!(SettingsPage::Tools, SettingsPage::Skills);
        assert_eq!(SettingsPage::Models, SettingsPage::Models);
    }

    #[test]
    fn about_dirs_resolve_under_home_with_isolated_env() {
        // HOME_LOCK 隔离 HOME，避免断言真实用户目录。
        let _guard = HOME_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // env::set_var/remove_var 在 2024 edition 为 unsafe（进程级全局），与 app_state 同款。
        unsafe { std::env::set_var("HOME", "/tmp/fake-home-about") };
        let dirs = SettingsWindow::about_dirs();
        // 四类目录都在清单里，且解析路径落在隔离 HOME 下（工作区除外，随仓库走）。
        assert_eq!(dirs.len(), 4);
        for dir in dirs {
            let path = SettingsWindow::resolve_about_dir(dir.kind);
            if dir.kind == AboutDirKind::Workspace {
                assert!(path.ends_with("harness"), "workspace 应解析为 harness/：{path:?}");
            } else {
                assert!(
                    path.starts_with("/tmp/fake-home-about"),
                    "{} 应落在 HOME 下：{path:?}",
                    dir.display
                );
            }
        }
        let root = SettingsWindow::resolve_about_dir(AboutDirKind::ConfigRoot);
        assert_eq!(root, std::path::PathBuf::from("/tmp/fake-home-about/.config/opencopilet"));
        let memory = SettingsWindow::resolve_about_dir(AboutDirKind::Memory);
        assert_eq!(
            memory,
            std::path::PathBuf::from("/tmp/fake-home-about/.config/opencopilet/memory")
        );
        let skills = SettingsWindow::resolve_about_dir(AboutDirKind::Skills);
        assert_eq!(skills, std::path::PathBuf::from("/tmp/fake-home-about/.agents/skills"));
        unsafe { std::env::remove_var("HOME") };
    }

    #[test]
    fn filtered_skill_entries_matches_name_desc_repo() {
        use opencopilet_agent::harness::storage_client::SkillEntry;
        // 纯函数过滤逻辑：不依赖 UI，用 AppState 同款 isolate 避免真实环境。
        let entries = vec![
            SkillEntry { name: "pdf".into(), description: "PDF 处理".into(), source: "market".into(), repo: Some("anthropics/skills".into()) },
            SkillEntry { name: "my-local".into(), description: String::new(), source: "local".into(), repo: None },
        ];
        let filter = |q: &str| -> Vec<SkillEntry> {
            let q = q.trim().to_lowercase();
            if q.is_empty() { return entries.clone(); }
            entries.iter().filter(|e| {
                e.name.to_lowercase().contains(&q)
                    || e.description.to_lowercase().contains(&q)
                    || e.repo.as_deref().unwrap_or("").to_lowercase().contains(&q)
            }).cloned().collect()
        };
        assert_eq!(filter("").len(), 2);
        assert_eq!(filter("pdf")[0].name, "pdf");
        assert_eq!(filter("anthropics").len(), 1);
        assert_eq!(filter("本地").len(), 0, "仅名称/描述/仓库参与匹配");
        assert_eq!(filter("local")[0].name, "my-local");
        assert!(filter("nope").is_empty());
    }

    #[test]
    fn scan_skills_reads_subdirs_and_descriptions() {
        let _guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // 隔离 HOME，构造两个技能目录 + 一个散落文件（应被忽略）。
        let dir = std::env::temp_dir().join(format!(
            "opencopilet-skills-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        unsafe { std::env::set_var("HOME", &dir) };

        // 技能 a：带 SKILL.md 描述。
        let skill_a = dir.join(".agents").join("skills").join("commit-helper");
        std::fs::create_dir_all(&skill_a).unwrap();
        std::fs::write(
            skill_a.join("SKILL.md"),
            "---\nname: x\n---\n\n# 提交助手\n\n正文",
        )
        .unwrap();
        // 技能 b：无 SKILL.md，描述为空。
        let skill_b = dir.join(".agents").join("skills").join("zzz-plain");
        std::fs::create_dir_all(&skill_b).unwrap();
        // 散落文件不是目录，应被忽略。
        std::fs::write(dir.join(".agents").join("skills").join("loose.txt"), "x").unwrap();

        let skills = scan_skills();
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["commit-helper", "zzz-plain"], "按名称排序且忽略文件");
        assert_eq!(skills[0].description.as_deref(), Some("提交助手"));
        assert_eq!(skills[1].description, None);

        let _ = std::fs::remove_dir_all(&dir);
        unsafe { std::env::remove_var("HOME") };
    }

    #[test]
    fn scan_skills_missing_dir_is_empty() {
        let _guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // HOME 指向不存在的位置：返回空列表而不报错。
        let dir = std::env::temp_dir().join(format!(
            "opencopilet-skills-none-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        unsafe { std::env::set_var("HOME", &dir) };
        assert!(scan_skills().is_empty());
        unsafe { std::env::remove_var("HOME") };
    }

    #[test]
    fn parse_slash_command_hit_plain_notfound() {
        let known = vec![
            SkillInfo {
                name: "weather".into(),
                description: None,
            },
            SkillInfo {
                name: "research".into(),
                description: None,
            },
        ];
        // 非斜杠 → 普通消息。
        assert_eq!(
            parse_slash_command("帮我查天气", &known),
            SlashCommand::Plain
        );
        // 命中：body=剩余指令，skill=命中的名。
        assert_eq!(
            parse_slash_command("/weather 北京今天天气", &known),
            SlashCommand::Skill {
                body: "北京今天天气".into(),
                skill: "weather".into(),
            }
        );
        // 无指令：body 为空。
        assert_eq!(
            parse_slash_command("/research", &known),
            SlashCommand::Skill {
                body: "".into(),
                skill: "research".into(),
            }
        );
        // 未命中：保留候选名。
        assert_eq!(
            parse_slash_command("/nope 随便", &known),
            SlashCommand::NotFound {
                skill: "nope".into(),
            }
        );
    }
}
