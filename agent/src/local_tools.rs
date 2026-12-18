//! 本地工具：读写文件、执行 shell，以及统一的工具接口。

use anyhow::{Context, Result};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::process::Command;

/// 工具执行结果。
#[derive(Debug, Clone)]
pub struct ToolResult {
    pub content: String,
    pub is_error: bool,
}

impl ToolResult {
    pub fn ok(content: impl Into<String>) -> Self {
        Self { content: content.into(), is_error: false }
    }
    pub fn err(content: impl Into<String>) -> Self {
        Self { content: content.into(), is_error: true }
    }
}

/// 统一工具接口，本地工具与 MCP 工具都实现它。
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn schema(&self) -> Value;
    /// 该操作是否危险（需用户确认）。
    fn is_dangerous(&self) -> bool { false }
    async fn execute(&self, args: &Value) -> Result<ToolResult>;
}

fn get_str<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .with_context(|| format!("缺少字符串参数 '{key}'"))
}

/// 读取文件（只读，自动执行）。
pub struct ReadFileTool;

#[async_trait]
impl Tool for ReadFileTool {
    fn name(&self) -> &str { "read_file" }
    fn description(&self) -> &str { "读取指定路径的文本文件内容" }
    fn schema(&self) -> Value {
        json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]})
    }
    async fn execute(&self, args: &Value) -> Result<ToolResult> {
        let path = get_str(args, "path")?;
        match std::fs::read_to_string(path) {
            Ok(content) => Ok(ToolResult::ok(content)),
            Err(e) => Ok(ToolResult::err(format!("读取文件 '{path}' 失败：{e}"))),
        }
    }
}

/// 写入文件（危险操作，需确认）。
pub struct WriteFileTool;

#[async_trait]
impl Tool for WriteFileTool {
    fn name(&self) -> &str { "write_file" }
    fn description(&self) -> &str { "将内容写入指定路径的文件（覆盖）" }
    fn schema(&self) -> Value {
        json!({"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"}},"required":["path","content"]})
    }
    fn is_dangerous(&self) -> bool { true }
    async fn execute(&self, args: &Value) -> Result<ToolResult> {
        let path = get_str(args, "path")?;
        let content = get_str(args, "content")?;
        match std::fs::write(path, content) {
            Ok(_) => Ok(ToolResult::ok(format!("已写入文件 '{path}'"))),
            Err(e) => Ok(ToolResult::err(format!("写入文件 '{path}' 失败：{e}"))),
        }
    }
}

/// 执行 shell 命令（危险操作，需确认）。
pub struct ShellTool;

#[async_trait]
impl Tool for ShellTool {
    fn name(&self) -> &str { "shell" }
    fn description(&self) -> &str { "执行一条 shell 命令并返回标准输出" }
    fn schema(&self) -> Value {
        json!({"type":"object","properties":{"command":{"type":"string"}},"required":["command"]})
    }
    fn is_dangerous(&self) -> bool { true }
    async fn execute(&self, args: &Value) -> Result<ToolResult> {
        let command = get_str(args, "command")?;
        let output = Command::new("sh").arg("-c").arg(command).output()
            .with_context(|| format!("执行命令 '{command}' 失败"))?;
        let mut text = String::new();
        text.push_str(&String::from_utf8_lossy(&output.stdout));
        text.push_str(&String::from_utf8_lossy(&output.stderr));
        if output.status.success() {
            Ok(ToolResult::ok(text))
        } else {
            Ok(ToolResult::err(format!("命令退出码 {:?}：{text}", output.status.code())))
        }
    }
}

/// 返回默认的本地工具集。
pub fn default_local_tools() -> Vec<Box<dyn Tool>> {
    vec![
        Box::new(ReadFileTool),
        Box::new(WriteFileTool),
        Box::new(ShellTool),
    ]
}
