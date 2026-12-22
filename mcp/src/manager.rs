//! MCP 客户端封装：基于 rmcp 的远程 HTTP transport，按配置管理多个 server。

use anyhow::{Context, Result};
use opencopilet_common::config::McpServerConfig;
use rmcp::{
    ClientHandler, RoleClient,
    model::{CallToolRequestParams, ClientConfig, ProtocolVersion},
    service::{RunningService, serve_client},
    transport::{
        StreamableHttpClientTransport,
        streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::Value;
use std::collections::HashMap;

/// 一个已连接的 MCP server 客户端。
pub struct McpClient {
    service: RunningService<RoleClient, ClientConfig>,
}

/// 管理工具集：维护多个已连接的 server。
#[derive(Default)]
pub struct McpManager {
    clients: HashMap<String, McpClient>,
}

/// 工具摘要，供 CLI 展示与 LLM schema 使用。
#[derive(Debug, Clone)]
pub struct ToolInfo {
    pub name: String,
    pub description: Option<String>,
    pub input_schema: Value,
}

impl McpManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// 连接到一个远程 HTTP MCP server 并登记。
    pub async fn connect(&mut self, name: &str, config: &McpServerConfig) -> Result<()> {
        let transport_cfg = StreamableHttpClientTransportConfig::with_uri(config.url.clone())
            .auth_header(config.token.clone());
        let transport = StreamableHttpClientTransport::from_config(transport_cfg);
        // GitHub 远程 MCP 只支持 2025-06-18 的会话式握手，
        // rmcp 默认的 2026-07-28 无会话握手会导致 initialized 通知 404。
        let client_config = ClientConfig::new(Default::default(), Default::default())
            .with_protocol_version(ProtocolVersion::V_2025_06_18);
        let service = serve_client(client_config, transport)
            .await
            .with_context(|| format!("连接 MCP server '{name}' 失败"))?;
        self.clients.insert(name.to_string(), McpClient { service });
        Ok(())
    }

    /// 是否已连接某个 server。
    pub fn is_connected(&self, name: &str) -> bool {
        self.clients.contains_key(name)
    }

    /// 列出某个 server 的工具。
    pub async fn list_tools(&self, name: &str) -> Result<Vec<ToolInfo>> {
        let client = self
            .clients
            .get(name)
            .with_context(|| format!("MCP server '{name}' 未连接"))?;
        let result = client
            .service
            .peer()
            .list_tools(None)
            .await
            .with_context(|| format!("列出 '{name}' 工具失败"))?;
        Ok(result
            .tools
            .into_iter()
            .map(|tool| ToolInfo {
                name: tool.name.to_string(),
                description: tool.description.map(|d| d.to_string()),
                input_schema: serde_json::to_value(tool.input_schema).unwrap_or(Value::Null),
            })
            .collect())
    }

    /// 调用某个 server 的工具，参数为 JSON 对象。
    pub async fn call_tool(&self, name: &str, tool: &str, input: &str) -> Result<Value> {
        let client = self
            .clients
            .get(name)
            .with_context(|| format!("MCP server '{name}' 未连接"))?;
        let arguments: serde_json::Map<String, Value> = serde_json::from_str(input)
            .with_context(|| format!("工具参数不是合法 JSON 对象：{input}"))?;
        let params = CallToolRequestParams::new(tool.to_string()).with_arguments(arguments);
        let result = client
            .service
            .peer()
            .call_tool(params)
            .await
            .with_context(|| format!("调用工具 '{tool}' 失败"))?;
        serde_json::to_value(result).context("序列化工具结果失败")
    }

    /// 汇总所有 server 的工具，供 agent 使用。
    pub async fn all_tools(&self) -> Result<Vec<(String, ToolInfo)>> {
        let mut all = Vec::new();
        for name in self.clients.keys() {
            for tool in self.list_tools(name).await? {
                all.push((name.clone(), tool));
            }
        }
        Ok(all)
    }
}

// 使用 `()` 作为 ClientHandler（rmcp 提供了默认实现）。
const _: fn() = || {
    fn assert_client_handler<T: ClientHandler>() {}
    assert_client_handler::<()>();
    assert_client_handler::<ClientConfig>();
};

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unconnected_server_reports_error() {
        let manager = McpManager::new();
        assert!(!manager.is_connected("github"));
        assert!(manager.list_tools("github").await.is_err());
        assert!(manager.call_tool("github", "x", "{}").await.is_err());
    }

}
