//! 把 MCP server 的工具适配为 agent 的统一 Tool 接口。

use anyhow::Result;
use async_trait::async_trait;
use serde_json::Value;
use std::sync::Arc;

use opencopilet_mcp::manager::{McpManager, ToolInfo};

use crate::local_tools::ToolResult;
use crate::local_tools::Tool;

/// 一个 MCP 工具适配为 agent 可调用的 Tool。
pub struct McpTool {
    manager: Arc<McpManager>,
    server: String,
    info: ToolInfo,
}

impl McpTool {
    pub fn new(manager: Arc<McpManager>, server: String, info: ToolInfo) -> Self {
        Self { manager, server, info }
    }
}

#[async_trait]
impl Tool for McpTool {
    fn name(&self) -> &str { &self.info.name }
    fn description(&self) -> &str { self.info.description.as_deref().unwrap_or("") }
    fn schema(&self) -> Value { self.info.input_schema.clone() }
    async fn execute(&self, args: &Value) -> Result<ToolResult> {
        let input = serde_json::to_string(args)?;
        match self.manager.call_tool(&self.server, &self.info.name, &input).await {
            Ok(value) => Ok(ToolResult::ok(serde_json::to_string_pretty(&value)?)),
            Err(e) => Ok(ToolResult::err(format!("{e:#}"))),
        }
    }
}

/// 从已连接的 McpManager 收集所有 MCP 工具为统一的 Tool 列表。
pub async fn collect_mcp_tools(manager: Arc<McpManager>) -> Result<Vec<Box<dyn Tool>>> {
    let all = manager.all_tools().await?;
    Ok(all
        .into_iter()
        .map(|(server, info)| Box::new(McpTool::new(Arc::clone(&manager), server, info)) as Box<dyn Tool>)
        .collect())
}
