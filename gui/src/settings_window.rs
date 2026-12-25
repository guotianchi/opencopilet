//! 设置窗口：独立窗口，左栏「模型 / MCP 服务 / 工具配置」，右侧对应面板。
//!
//! 模型与 MCP 均为列表管理：列表上方「新建」表单（或点编辑展开），保存/取消；
//! 工具配置只读扫描 `~/.agents/skills/` 子目录。

use anyhow::Context as _;
use gpui::{
    div, prelude::*, px, relative, rgb, App, Context, Entity, SharedString, Window,
    WindowOptions,
};
use gpui_component::input::{Input, InputState, Textarea, TextareaState};

use opencopilet_common::config;

/// 设置窗口页签。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsPage {
    Models,
    Mcp,
    Skills,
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
    /// 技能列表缓存（打开窗口时扫描一次）。
    pub skills: Vec<SkillInfo>,
    /// LangSmith API key 输入框（打开窗口时预填当前配置值）。
    pub langsmith_key_input: Entity<InputState>,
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
            for model_ph in placeholders {
                inputs.push(cx.new(|cx| InputState::new(window, cx).placeholder(model_ph)));
            }
            // MCP 配置文件编辑器（进入 MCP 页时才填充内容）。
            let mcp_editor = cx.new(|cx| TextareaState::new(window, cx));
            // LangSmith key 输入框：预填当前配置值（明文，与模型 api_key 同待遇）。
            let ls_initial = config::load()
                .ok()
                .and_then(|c| c.langsmith)
                .map(|ls| ls.api_key)
                .unwrap_or_default();
            let langsmith_key_input =
                cx.new(|cx| InputState::new(window, cx).placeholder("lsv2_…（smith.langchain.com 创建）"));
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
                SettingsWindow::new(inputs, mcp_editor, langsmith_key_input, window, cx)
            });
            cx.new(|cx| gpui_component::Root::new(view, window, cx))
        })
        .detach();
    }

    fn new(
        inputs: Vec<Entity<InputState>>,
        mcp_editor: Entity<TextareaState>,
        langsmith_key_input: Entity<InputState>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self {
            page: SettingsPage::Models,
            model_edit: None,
            mcp_edit: None,
            model_inputs: inputs,
            mcp_editor,
            mcp_editor_dirty: false,
            skills: scan_skills(),
            langsmith_key_input,
            status: None,
        }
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
                .children(self.model_inputs.iter().map(|input| {
                    div()
                        .child(Input::new(input))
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
                    // 开关行：切换 enabled 立即保存（带输入框当前 key）。
                    .child(
                        div()
                            .id("langsmith-toggle")
                            .rounded_md()
                            .px_4()
                            .py_2()
                            .text_sm()
                            .bg(if enabled { rgb(0x3b5bdb) } else { rgb(0x24243a) })
                            .text_color(if enabled { rgb(0xffffff) } else { rgb(0xa0a0b8) })
                            .hover(|h| h.bg(rgb(0x2c2c44)))
                            .child(if enabled { "已启用（点击关闭）" } else { "已关闭（点击开启）" })
                            .on_click(cx.listener(move |this, _ev, window, cx| {
                                this.save_langsmith(!enabled, window, cx);
                            })),
                    )
                    // key 行：输入框 + 独立保存按钮（保存 key 与当前开关态）。
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.langsmith_key_input)))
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

    /// 工具配置页：联网搜索、LangSmith、技能三个独立小节，分割线隔开。
    fn render_skills_panel(
        &mut self,
        cfg: &config::Config,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let levels_row = self.render_web_search_levels(cfg, cx);
        let langsmith_section = self.render_langsmith_section(cfg, window, cx);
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
            // 分割线：LangSmith 与技能之间。
            .child(div().h(px(1.)).w_full().bg(rgb(0x2a2a3a)))
            // 小节三：技能列表。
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
                            .child(div().text_sm().text_color(rgb(0x748ffc)).child("技能"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0x666680))
                                    .child("只读展示 ~/.agents/skills/ 下的技能目录"),
                            ),
                    ),
            )
            .when(self.skills.is_empty(), |panel| {
                panel.child(
                    div()
                        .text_xs()
                        .text_color(rgb(0x55556a))
                        .child("目录不存在或暂无技能（把技能目录放入 ~/.agents/skills/ 后重启生效）"),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .max_w(px(640.))
                    .children(self.skills.iter().map(|skill| {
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
                                    .child(skill.name.clone()),
                            )
                            .children(skill.description.clone().map(|desc| {
                                div()
                                    .text_xs()
                                    .text_color(rgb(0x8888a0))
                                    .child(desc)
                            }))
                    })),
            )
            .into_any_element()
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
                    .flex_1()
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
        let nav_models = nav("模型", SettingsPage::Models, "nav-models");
        let nav_mcp = nav("MCP 服务", SettingsPage::Mcp, "nav-mcp");
        let nav_skills = nav("工具配置", SettingsPage::Skills, "nav-skills");

        // 右侧面板
        let panel = match self.page {
            SettingsPage::Models => self.render_models_panel(&cfg, window, cx),
            SettingsPage::Mcp => self.render_mcp_panel(&cfg, window, cx),
            SettingsPage::Skills => self.render_skills_panel(&cfg, window, cx),
        };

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
        let nav_skills = nav_skills
            .on_click(cx.listener(|this, _ev, _window, cx| {
                this.page = SettingsPage::Skills;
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
                            .child(nav_models)
                            .child(nav_mcp)
                            .child(nav_skills),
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
