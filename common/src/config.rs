//! 配置数据结构与读写。
//!
//! 大模型存 `config.toml`（[[models]]）；MCP 服务存独立的 `mcp.json`
//! （`mcpServers.<name>.url` + `headers.Authorization`，兼容常见 MCP 客户端格式）。

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

/// 顶层配置（仅大模型；MCP 服务见 [`load_mcp_servers`]）。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Config {
    /// 已配置的大模型列表（多模型；旧单模型字段经 [`Config::normalized`] 迁入）。
    #[serde(default)]
    pub models: Vec<ModelConfig>,
    /// 旧版单模型字段（v1 配置兼容）：读取后归一化进 `models`，保存时不再写入。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelConfig>,
    /// 旧版内嵌 MCP 服务（v1 兼容）：首次读取迁移到 mcp.json，保存时不再写入。
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub servers: HashMap<String, McpServerConfig>,
    /// 联网搜索强度档位：`fast` | `standard` | `deep`（缺省视为 `fast`）。
    ///
    /// Python 侧 web_search 每次工具调用直接读该字段，因此 GUI 保存后立即生效。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_search_level: Option<String>,
    /// 默认 Agent 执行模式：`fast` 极速 / `auto` 自动 / `extreme` 极致
    /// （缺省视为 `auto`）。`xharness mode <值>` 写入，`agent` 未显式传
    /// `--mode` 时使用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_mode: Option<String>,
    /// LangSmith 追踪配置（Developer 免费档；None = 未配置过）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub langsmith: Option<LangSmithConfig>,
    /// 点击窗口左上角关闭按钮的行为：`hide` 隐藏窗口（默认，窗口不显示且程序留在后台）|
    /// `close` 关闭窗口并退出应用。GUI 主窗口在 `on_window_should_close` 读取该项；
    /// 设置界面以开关表示：关闭 = `hide`，开启 = `close`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_button_action: Option<String>,
}

/// LangSmith 追踪配置：GUI 设置窗口写入，Python harness 每次请求前读盘注入环境变量。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct LangSmithConfig {
    /// 是否启用追踪（false = 不注入 LANGSMITH_TRACING，langchain 不上报）。
    #[serde(default)]
    pub enabled: bool,
    /// LangSmith API key（lsv2_…，明文本地保存；文件权限 0600）。
    #[serde(default)]
    pub api_key: String,
}

impl LangSmithConfig {
    /// 有效启用状态：开关打开且 key 非空才追踪（key 缺失视为未启用）。
    pub fn effective_enabled(&self) -> bool {
        self.enabled && !self.api_key.trim().is_empty()
    }
}

/// 窗口关闭按钮行为的合法档位。
pub const CLOSE_BUTTON_ACTIONS: [&str; 2] = ["hide", "close"];

/// 关闭按钮行为是否隐藏窗口：缺省或非法值一律回退 `hide`（默认隐藏，不退出）。
pub fn close_button_hides_window(raw: Option<&str>) -> bool {
    !matches!(raw.map(str::trim).unwrap_or("hide"), "close")
}

/// 联网搜索强度的合法档位（顺序即 GUI 展示顺序）。
pub const WEB_SEARCH_LEVELS: [&str; 3] = ["fast", "standard", "deep"];

/// 归一化档位名；非法或缺省一律回退 `fast`。
pub fn normalize_web_search_level(raw: Option<&str>) -> String {
    let value = raw.unwrap_or_default().trim().to_lowercase();
    if WEB_SEARCH_LEVELS.contains(&value.as_str()) {
        value
    } else {
        WEB_SEARCH_LEVELS[0].to_string()
    }
}

/// OpenAI 兼容的大模型配置。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelConfig {
    pub name: String,
    pub base_url: String,
    pub api_key: String,
}

impl Config {
    /// 归一化：把旧 `model` 字段迁移进 `models`（首位），清掉旧字段。
    ///
    /// 读取配置后调用一次即可；写入前调用可保证只落新格式。
    pub fn normalized(mut self) -> Self {
        if !self.models.iter().any(|m| {
            self.model.as_ref().is_some_and(|old| old.name == m.name)
        }) {
            if let Some(old) = self.model.take() {
                self.models.insert(0, old);
            }
        } else {
            self.model = None;
        }
        self
    }

    /// 默认生效模型（列表第一个）。
    pub fn active_model(&self) -> Option<&ModelConfig> {
        self.models.first()
    }

    /// 按名称查找模型。
    pub fn model_by_name(&self, name: &str) -> Option<&ModelConfig> {
        self.models.iter().find(|m| m.name == name)
    }
}

/// 一个 MCP 服务的连接配置（当前只支持远程 HTTP）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub url: String,
    /// Bearer token（写入 mcp.json 时转成 headers.Authorization）。
    #[serde(default)]
    pub token: String,
}

/// mcp.json 顶层结构：`{ "mcpServers": { "<name>": {...} } }`。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct McpServersFile {
    #[serde(default)]
    pub mcp_servers: HashMap<String, McpServerEntry>,
}

/// mcp.json 中一个服务的条目：url + 自定义请求头。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct McpServerEntry {
    pub url: String,
    /// 请求头；鉴权用 `Authorization: Bearer <token>`。
    #[serde(default)]
    pub headers: HashMap<String, String>,
}

impl McpServerEntry {
    /// 从 url + token 构造（token 非空时生成 Authorization 头）。
    pub fn from_token(url: impl Into<String>, token: impl Into<String>) -> Self {
        let url = url.into();
        let token = token.into();
        let mut headers = HashMap::new();
        if !token.is_empty() {
            headers.insert("Authorization".to_string(), format!("Bearer {token}"));
        }
        Self { url, headers }
    }

    /// 从 Authorization 头提取 Bearer token（无则空串）。
    pub fn bearer_token(&self) -> String {
        self.headers
            .get("Authorization")
            .and_then(|value| value.strip_prefix("Bearer "))
            .unwrap_or_default()
            .trim()
            .to_string()
    }

    /// 转成内部 [`McpServerConfig`]（供 McpManager 连接）。
    pub fn to_server_config(&self) -> McpServerConfig {
        McpServerConfig {
            url: self.url.clone(),
            token: self.bearer_token(),
        }
    }
}

impl McpServersFile {
    /// 归一化为 name → McpServerConfig（供连接逻辑直接用）。
    pub fn to_server_map(&self) -> HashMap<String, McpServerConfig> {
        self.mcp_servers
            .iter()
            .map(|(name, entry)| (name.clone(), entry.to_server_config()))
            .collect()
    }
}

/// mcp.json 路径：`~/.config/xharness/mcp.json`。
pub fn mcp_config_path() -> Result<PathBuf> {
    let home = std::env::var("HOME").context("读取 HOME 环境变量失败")?;
    Ok(PathBuf::from(home)
        .join(".config")
        .join("xharness")
        .join("mcp.json"))
}

/// 从指定路径读取 mcp.json；文件不存在返回空表。
pub fn load_mcp_servers_from(path: &Path) -> Result<McpServersFile> {
    if !path.exists() {
        return Ok(McpServersFile::default());
    }
    let text = fs::read_to_string(path)
        .with_context(|| format!("读取 MCP 配置 {} 失败", path.display()))?;
    let file: McpServersFile = serde_json::from_str(&text)
        .with_context(|| format!("解析 MCP 配置 {} 失败", path.display()))?;
    Ok(file)
}

/// 读取默认路径的 mcp.json（含旧 config.toml [servers] 的一次性迁移）。
pub fn load_mcp_servers() -> Result<McpServersFile> {
    let path = mcp_config_path()?;
    let mut file = load_mcp_servers_from(&path)?;
    // 旧配置迁移：config.toml 还带 [servers] 且 mcp.json 还没有对应条目时，
    // 把旧条目搬进 mcp.json 并从 config.toml 移除（写回新格式）。
    let legacy = load()?;
    if !legacy.servers.is_empty() {
        let mut migrated = false;
        for (name, server) in &legacy.servers {
            if !file.mcp_servers.contains_key(name) {
                file.mcp_servers
                    .insert(name.clone(), McpServerEntry::from_token(server.url.clone(), server.token.clone()));
                migrated = true;
            }
        }
        if migrated {
            save_mcp_servers_to(&path, &file)?;
            let mut cleaned = legacy;
            cleaned.servers.clear();
            let _ = save(&cleaned);
        }
    }
    Ok(file)
}

/// 保存 mcp.json 到指定路径（0600 权限，JSON 美化输出）。
pub fn save_mcp_servers_to(path: &Path, file: &McpServersFile) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("创建配置目录 {} 失败", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(file).context("序列化 MCP 配置失败")?;
    let mut out = fs::File::create(path)
        .with_context(|| format!("创建 MCP 配置 {} 失败", path.display()))?;
    out.write_all(text.as_bytes())
        .with_context(|| format!("写入 MCP 配置 {} 失败", path.display()))?;
    writeln!(out)?;
    set_private_permissions(path)?;
    Ok(())
}

/// 保存 mcp.json 到默认路径。
pub fn save_mcp_servers(file: &McpServersFile) -> Result<()> {
    save_mcp_servers_to(&mcp_config_path()?, file)
}

/// 返回配置文件路径：`~/.config/xharness/config.toml`。
pub fn config_path() -> Result<PathBuf> {
    let home = std::env::var("HOME").context("读取 HOME 环境变量失败")?;
    Ok(PathBuf::from(home)
        .join(".config")
        .join("xharness")
        .join("config.toml"))
}

/// 从指定路径加载配置。文件不存在时返回默认空配置；旧格式自动归一化。
pub fn load_from(path: &Path) -> Result<Config> {
    if !path.exists() {
        return Ok(Config::default());
    }
    let text = fs::read_to_string(path)
        .with_context(|| format!("读取配置文件 {} 失败", path.display()))?;
    let config: Config =
        toml::from_str(&text).with_context(|| format!("解析配置文件 {} 失败", path.display()))?;
    Ok(config.normalized())
}

/// 从默认路径加载配置。
pub fn load() -> Result<Config> {
    load_from(&config_path()?)
}

/// 保存配置到指定路径，自动创建父目录，并在 Unix 上设置 0600 权限。
///
/// 保存前归一化：旧 `model` 字段不落盘。
pub fn save_to(path: &Path, config: &Config) -> Result<()> {
    let config = config.clone().normalized();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("创建配置目录 {} 失败", parent.display()))?;
    }
    let text = toml::to_string_pretty(&config).context("序列化配置失败")?;
    let mut file = fs::File::create(path)
        .with_context(|| format!("创建配置文件 {} 失败", path.display()))?;
    file.write_all(text.as_bytes())
        .with_context(|| format!("写入配置文件 {} 失败", path.display()))?;
    set_private_permissions(path)?;
    Ok(())
}

/// 保存到默认路径。
pub fn save(config: &Config) -> Result<()> {
    save_to(&config_path()?, config)
}

/// 设置文件权限为仅当前用户可读写（0600）。非 Unix 平台为空操作。
#[cfg(unix)]
pub fn set_private_permissions(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("设置配置文件 {} 权限失败", path.display()))
}

#[cfg(not(unix))]
pub fn set_private_permissions(_path: &Path) -> Result<()> {
    Ok(())
}

/// 一次性迁移旧目录名（opencopilet 时代）的数据到新目录：
/// `~/.config/opencopilet` → `~/.config/xharness`，`~/OpenCopilet` → `~/XHarness`。
///
/// 规则：源不存在、或目标已存在（视为已迁移/已有新数据）时跳过；
/// 迁移失败仅记录错误不阻断启动（旧数据仍原地保留，可手工处理）。
pub fn migrate_legacy_data_dirs() {
    let Ok(home) = std::env::var("HOME") else {
        return;
    };
    let pairs = [
        (
            PathBuf::from(&home).join(".config").join("opencopilet"),
            PathBuf::from(&home).join(".config").join("xharness"),
        ),
        (
            PathBuf::from(&home).join("OpenCopilet"),
            PathBuf::from(&home).join("XHarness"),
        ),
    ];
    for (legacy, target) in pairs {
        if !legacy.exists() || target.exists() {
            continue;
        }
        if let Some(parent) = target.parent() {
            if let Err(err) = fs::create_dir_all(parent) {
                eprintln!("迁移旧数据目录失败：无法创建 {}: {err}", parent.display());
                continue;
            }
        }
        if let Err(err) = fs::rename(&legacy, &target) {
            eprintln!(
                "迁移旧数据目录失败：{} → {}: {err}（旧数据保留，可手工 mv）",
                legacy.display(),
                target.display()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 修改全局 HOME 环境变量的测试须持有此锁串行执行，避免并行互踩。
    static HOME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn sample_config() -> Config {
        let mut servers = HashMap::new();
        servers.insert(
            "github".to_string(),
            McpServerConfig {
                url: "https://api.githubcopilot.com/mcp/".to_string(),
                token: "test-token".to_string(),
            },
        );
        Config {
            models: vec![ModelConfig {
                name: "gpt-4o".to_string(),
                base_url: "https://api.openai.com/v1".to_string(),
                api_key: "test-key".to_string(),
            }],
            model: None,
            servers,
            web_search_level: Some("standard".to_string()),
            execution_mode: Some("fast".to_string()),
            langsmith: Some(LangSmithConfig {
                enabled: true,
                api_key: "lsv2_test".to_string(),
            }),
            close_button_action: None,
        }
    }

    #[test]
    fn roundtrip_preserves_all_fields() {
        let config = sample_config();
        let text = toml::to_string_pretty(&config).unwrap();
        let parsed: Config = toml::from_str::<Config>(&text).unwrap().normalized();
        assert_eq!(parsed.models[0].name, "gpt-4o");
        assert_eq!(parsed.models[0].api_key, "test-key");
        assert!(parsed.model.is_none(), "新格式不保留旧字段");
        assert_eq!(parsed.servers["github"].token, "test-token");
        assert_eq!(parsed.execution_mode.as_deref(), Some("fast"));
    }

    #[test]
    fn legacy_servers_migrate_into_mcp_json() {
        let _home_guard = HOME_LOCK.lock().unwrap();
        // 隔离 HOME。
        let dir = std::env::temp_dir().join(format!(
            "xharness-migrate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        unsafe { std::env::set_var("HOME", &dir) };

        // 预置旧格式 config.toml（带 [servers]）。
        let legacy = sample_config();
        save(&legacy).unwrap();

        // 首次 load_mcp_servers：旧 [servers] 迁入 mcp.json。
        let file = load_mcp_servers().unwrap();
        let entry = file.mcp_servers.get("github").unwrap();
        assert_eq!(entry.url, "https://api.githubcopilot.com/mcp/");
        assert_eq!(entry.bearer_token(), "test-token");
        assert_eq!(
            entry.headers.get("Authorization").map(String::as_str),
            Some("Bearer test-token")
        );

        // config.toml 的 [servers] 已清空；再次读取稳定。
        let again = load_mcp_servers().unwrap();
        assert_eq!(again.mcp_servers.len(), 1);
        assert!(load().unwrap().servers.is_empty());

        let _ = fs::remove_dir_all(&dir);
        unsafe { std::env::remove_var("HOME") };
    }

    #[test]
    fn mcp_json_roundtrip_entry_and_token() {
        let mut file = McpServersFile::default();
        file.mcp_servers.insert(
            "github".to_string(),
            McpServerEntry::from_token("https://api.githubcopilot.com/mcp/", "ghp_x"),
        );
        let text = serde_json::to_string_pretty(&file).unwrap();
        // 结构对齐常见 MCP 客户端格式：mcpServers.<name>.url/headers。
        assert!(text.contains("\"mcpServers\""));
        assert!(text.contains("\"Authorization\": \"Bearer ghp_x\""));
        let parsed: McpServersFile = serde_json::from_str(&text).unwrap();
        let entry = parsed.mcp_servers.get("github").unwrap();
        assert_eq!(entry.url, "https://api.githubcopilot.com/mcp/");
        let cfg = entry.to_server_config();
        assert_eq!(cfg.token, "ghp_x");

        // 无 token 的条目：headers 可省略，bearer 为空。
        let bare: McpServersFile =
            serde_json::from_str(r#"{"mcpServers":{"a":{"url":"https://x"}}}"#).unwrap();
        assert!(bare.mcp_servers["a"].bearer_token().is_empty());
    }

    #[test]
    fn legacy_single_model_migrates_into_models() {
        // 旧格式：只有 model 字段。
        let legacy = r#"
[model]
name = "gpt-4o"
base_url = "https://api.openai.com/v1"
api_key = "old-key"
"#;
        let parsed: Config = toml::from_str(legacy).unwrap();
        assert!(parsed.models.is_empty());
        let normalized = parsed.normalized();
        assert_eq!(normalized.models.len(), 1);
        assert_eq!(normalized.models[0].name, "gpt-4o");
        assert_eq!(normalized.models[0].api_key, "old-key");
        assert!(normalized.model.is_none());
        assert!(normalized.active_model().is_some());
    }

    #[test]
    fn model_lookup_by_name() {
        let config = sample_config();
        assert!(config.model_by_name("gpt-4o").is_some());
        assert!(config.model_by_name("no-such").is_none());
        assert_eq!(config.active_model().unwrap().name, "gpt-4o");
    }

    #[test]
    fn web_search_level_roundtrips_and_defaults() {
        // 有值：往返保持原样。
        let mut cfg = sample_config();
        cfg.web_search_level = Some("deep".to_string());
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert!(text.contains("web_search_level"));
        let parsed: Config = toml::from_str::<Config>(&text).unwrap();
        assert_eq!(parsed.web_search_level.as_deref(), Some("deep"));

        // 旧配置无该字段：解析为 None，归一化后回退 fast。
        let legacy = sample_config();
        let text = toml::to_string_pretty(&{
            let mut c = legacy;
            c.web_search_level = None;
            c
        })
        .unwrap();
        assert!(!text.contains("web_search_level"), "缺省不写盘");
        let parsed: Config = toml::from_str::<Config>(&text).unwrap();
        assert!(parsed.web_search_level.is_none());
        assert_eq!(normalize_web_search_level(None), "fast");
        assert_eq!(normalize_web_search_level(Some("standard")), "standard");
        assert_eq!(normalize_web_search_level(Some(" DEEP ")), "deep");
        assert_eq!(normalize_web_search_level(Some("bogus")), "fast");
    }

    #[test]
    fn langsmith_roundtrips_and_effective_enabled() {
        // 完整配置往返。
        let cfg = sample_config();
        let text = toml::to_string_pretty(&cfg).unwrap();
        assert!(text.contains("[langsmith]"));
        let parsed: Config = toml::from_str::<Config>(&text).unwrap();
        let ls = parsed.langsmith.unwrap();
        assert!(ls.enabled);
        assert_eq!(ls.api_key, "lsv2_test");
        assert!(ls.effective_enabled());

        // 开关开但 key 为空：不视为启用。
        let empty_key = LangSmithConfig {
            enabled: true,
            api_key: "  ".to_string(),
        };
        assert!(!empty_key.effective_enabled());

        // key 有但开关关：不启用。
        let disabled = LangSmithConfig {
            enabled: false,
            api_key: "lsv2_x".to_string(),
        };
        assert!(!disabled.effective_enabled());

        // 旧配置无 [langsmith] 段：解析为 None，不写盘。
        let legacy = sample_config();
        let text = toml::to_string_pretty(&{
            let mut c = legacy;
            c.langsmith = None;
            c
        })
        .unwrap();
        assert!(!text.contains("langsmith"), "缺省不写盘");
        let parsed: Config = toml::from_str::<Config>(&text).unwrap();
        assert!(parsed.langsmith.is_none());
    }

    #[test]
    fn missing_file_yields_default() {
        let path = std::env::temp_dir().join(format!("xharness-nonexistent-{}.toml", std::process::id()));
        let _ = fs::remove_file(&path);
        let config = load_from(&path).unwrap();
        assert!(config.models.is_empty());
        assert!(config.servers.is_empty());
        let json_path = std::env::temp_dir().join(format!("xharness-nonexistent-{}.json", std::process::id()));
        let _ = fs::remove_file(&json_path);
        let file = load_mcp_servers_from(&json_path).unwrap();
        assert!(file.mcp_servers.is_empty());
    }

    #[test]
    fn save_then_load_roundtrip() {
        let dir = std::env::temp_dir().join(format!("xharness-test-{}", std::process::id()));
        let path = dir.join("config.toml");
        let _ = fs::remove_dir_all(&dir);
        save_to(&path, &sample_config()).unwrap();
        let loaded = load_from(&path).unwrap();
        assert_eq!(loaded.models[0].api_key, "test-key");
        assert_eq!(loaded.servers.len(), 1);

        // mcp.json 保存 + 回读。
        let mut file = McpServersFile::default();
        file.mcp_servers.insert(
            "github".to_string(),
            McpServerEntry::from_token("https://api.githubcopilot.com/mcp/", "t"),
        );
        let json_path = dir.join("mcp.json");
        save_mcp_servers_to(&json_path, &file).unwrap();
        let loaded_file = load_mcp_servers_from(&json_path).unwrap();
        assert_eq!(loaded_file.mcp_servers["github"].url, "https://api.githubcopilot.com/mcp/");
        assert_eq!(loaded_file.mcp_servers["github"].bearer_token(), "t");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn saved_file_has_0600_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("xharness-perm-{}", std::process::id()));
        let path = dir.join("config.toml");
        let _ = fs::remove_dir_all(&dir);
        save_to(&path, &sample_config()).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn close_button_action_defaults_to_hide() {
        assert!(close_button_hides_window(None));
        assert!(close_button_hides_window(Some("hide")));
        assert!(close_button_hides_window(Some("invalid")));
        assert!(!close_button_hides_window(Some("close")));
        assert!(!close_button_hides_window(Some(" close ")));
    }

    #[cfg(unix)]
    #[test]
    fn legacy_data_dirs_migrate_to_new_names() {
        use std::env;
        let _home_guard = HOME_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!(
            "xharness-legacy-migrate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".config/opencopilet")).unwrap();
        fs::create_dir_all(dir.join("OpenCopilet/workspace")).unwrap();
        fs::write(dir.join(".config/opencopilet/config.toml"), "x = 1").unwrap();
        let prev_home = unsafe { std::env::var("HOME").ok() };
        unsafe { std::env::set_var("HOME", &dir) };

        migrate_legacy_data_dirs();

        assert!(dir.join(".config/xharness/config.toml").exists());
        assert!(!dir.join(".config/opencopilet").exists());
        assert!(dir.join("XHarness/workspace").exists());
        assert!(!dir.join("OpenCopilet").exists());

        // 目标已存在时跳过，不覆盖新数据。
        fs::create_dir_all(dir.join(".config/opencopilet")).unwrap();
        migrate_legacy_data_dirs();
        assert!(dir.join(".config/opencopilet").exists());
        assert!(dir.join(".config/xharness/config.toml").exists());

        match prev_home {
            Some(h) => unsafe { std::env::set_var("HOME", h) },
            None => unsafe { std::env::remove_var("HOME") },
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
