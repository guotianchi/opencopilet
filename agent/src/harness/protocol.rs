//! stdio 行分隔 JSON 协议（与 harness/src/opencopilet_harness/protocol.py 对拍）。

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 模型三件套（Rust 侧配置权威，随请求传参）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelSpec {
    pub name: String,
    pub base_url: String,
    pub api_key: String,
}

/// 一个 MCP 服务（mcp.json 归一化后形态）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerSpec {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub headers: std::collections::HashMap<String, String>,
}

/// 停止条件（默认：轮数 50 / 超时 15min / 子 agent 深度 1）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StopConditions {
    #[serde(default = "default_max_rounds")]
    pub max_rounds: u32,
    #[serde(default = "default_timeout_sec")]
    pub timeout_sec: u64,
    #[serde(default = "default_subagent_depth")]
    pub subagent_depth: u32,
}

fn default_max_rounds() -> u32 {
    50
}
fn default_timeout_sec() -> u64 {
    900
}
fn default_subagent_depth() -> u32 {
    1
}

impl Default for StopConditions {
    fn default() -> Self {
        Self {
            max_rounds: default_max_rounds(),
            timeout_sec: default_timeout_sec(),
            subagent_depth: default_subagent_depth(),
        }
    }
}

/// 一条对话消息（完整历史随请求回放）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String, // user | assistant
    pub content: String,
}

/// chat 请求（Rust → Python 的一行 JSON）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatRequest {
    /// 消息类型，恒为 "request"。
    #[serde(rename = "type")]
    pub kind: String, // "request"
    /// 请求 id（事件回传时关联）。
    pub id: String,
    /// 管理动作：chat | ping | task.create | task.list | task.delete | task.set_model | task.messages
    pub action: String,
    /// chat 动作的参数。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub messages: Vec<ChatMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_servers: Vec<McpServerSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dangerous_tools: Vec<String>,
    #[serde(default)]
    pub stop: StopConditions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<u64>,
    /// 用户点名挂载的 skill（斜杠命令解析而来；空=模型自主渐进加载）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned_skills: Vec<String>,
    /// 执行模式：auto=router 判定；fast=直入 react_direct；extreme=直入 planner。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub execution_mode: String,
    /// 管理动作的负载（task.create 的 title 等）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
}

impl ChatRequest {
    /// 构造 chat 请求。
    pub fn chat(
        id: impl Into<String>,
        model: ModelSpec,
        messages: Vec<ChatMessage>,
        workspace_root: impl Into<String>,
        mcp_servers: Vec<McpServerSpec>,
        dangerous_tools: Vec<String>,
        stop: StopConditions,
        task_id: Option<u64>,
        pinned_skills: Vec<String>,
    ) -> Self {
        Self {
            kind: "request".into(),
            id: id.into(),
            action: "chat".into(),
            model: Some(model),
            messages,
            workspace_root: Some(workspace_root.into()),
            mcp_servers,
            dangerous_tools,
            stop,
            task_id,
            pinned_skills,
            execution_mode: String::new(),
            payload: None,
        }
    }

    /// 设置执行模式（fast | auto | extreme）。
    pub fn with_execution_mode(mut self, execution_mode: impl Into<String>) -> Self {
        self.execution_mode = execution_mode.into();
        self
    }

    /// 构造管理动作请求（ping / task.*）。
    pub fn manage(id: impl Into<String>, action: impl Into<String>, payload: Option<Value>) -> Self {
        Self {
            kind: "request".into(),
            id: id.into(),
            action: action.into(),
            model: None,
            messages: Vec::new(),
            workspace_root: None,
            mcp_servers: Vec::new(),
            dangerous_tools: Vec::new(),
            stop: StopConditions::default(),
            task_id: None,
            pinned_skills: Vec::new(),
            execution_mode: String::new(),
            payload,
        }
    }

    /// 序列化为一行（不含换行符）。
    pub fn to_line(&self) -> Result<String> {
        serde_json::to_string(self).context("序列化请求失败")
    }
}

/// Python → Rust 的一行事件。
#[derive(Debug, Clone, Deserialize)]
pub struct HarnessEvent {
    /// 事件类型：token | tool_call | tool_result | todos_update | subagent_start
    /// | subagent_done | confirm_request | done | error | result
    #[serde(rename = "type")]
    pub kind: String,
    pub id: String,
    /// done：最终回答。
    #[serde(default)]
    pub answer: Option<String>,
    /// error / result(ok=false)：错误信息。
    #[serde(default)]
    pub message: Option<String>,
    /// token：增量文本。
    #[serde(default)]
    pub text: Option<String>,
    /// token 通道："stream"（聊天区流式）| "info"（活动日志滚动，子任务中间输出）。
    #[serde(default)]
    pub channel: Option<String>,
    /// confirm_request / tool_call 等：负载。
    #[serde(default)]
    pub confirm_id: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    /// result：管理动作结果。
    #[serde(default)]
    pub ok: Option<bool>,
    #[serde(default)]
    pub data: Option<Value>,
    /// 过程事件：工具/子 agent 名。
    #[serde(default)]
    pub name: Option<String>,
    /// tool_result：是否成功。
    #[serde(default)]
    pub tool_ok: Option<bool>,
    /// tool_result / tool_call：结果文本或参数 JSON。
    #[serde(default)]
    pub result: Option<String>,
    /// tool_call：参数。
    #[serde(default)]
    pub args: Option<Value>,
    /// todos_update：清单。
    #[serde(default)]
    pub todos: Option<Value>,
    /// router_decision：react | plan。
    #[serde(default)]
    pub mode: Option<String>,
    /// router_decision：判定理由（含跳过路由的用户模式说明）。
    #[serde(default)]
    pub reason: Option<String>,
    /// plan_created：子任务数组 [{id,title,description,depends_on}]。
    #[serde(default)]
    pub plan: Option<Value>,
    /// plan_progress：子任务 id。
    #[serde(default)]
    pub sub_id: Option<String>,
    /// plan_progress：running | done | failed。
    #[serde(default)]
    pub status: Option<String>,
    /// plan_progress：子任务结果摘要（Python 字段名 result_summary）。
    #[serde(default, rename = "result_summary")]
    pub result_summary: Option<String>,
    /// review_result：未达成项。
    #[serde(default)]
    pub gaps: Option<Value>,
    /// review_result：剩余重规划次数。
    #[serde(default)]
    pub rounds_left: Option<u32>,
}

/// 解析一行事件。
pub fn parse_event_line(line: &str) -> Result<HarnessEvent> {
    serde_json::from_str(line).with_context(|| format!("解析事件行失败：{line}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_request_line_matches_python_contract() {
        let req = ChatRequest::chat(
            "req-1",
            ModelSpec {
                name: "gpt-4o".into(),
                base_url: "https://api.openai.com/v1".into(),
                api_key: "sk".into(),
            },
            vec![ChatMessage {
                role: "user".into(),
                content: "你好".into(),
            }],
            "/tmp/ws",
            vec![McpServerSpec {
                name: "github".into(),
                url: "https://api.githubcopilot.com/mcp/".into(),
                headers: [("Authorization".to_string(), "Bearer t".to_string())]
                    .into_iter()
                    .collect(),
            }],
            vec!["write_file".into(), "shell".into()],
            StopConditions::default(),
            Some(7),
            vec!["weather".into()],
        );
        let line = req.to_line().unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["type"], "request");
        assert_eq!(v["id"], "req-1");
        assert_eq!(v["action"], "chat");
        assert_eq!(v["model"]["name"], "gpt-4o");
        assert_eq!(v["messages"][0]["role"], "user");
        assert_eq!(v["workspace_root"], "/tmp/ws");
        assert_eq!(v["mcp_servers"][0]["headers"]["Authorization"], "Bearer t");
        assert_eq!(v["dangerous_tools"][0], "write_file");
        assert_eq!(v["stop"]["max_rounds"], 50);
        assert_eq!(v["stop"]["timeout_sec"], 900);
        assert_eq!(v["stop"]["subagent_depth"], 1);
        assert_eq!(v["task_id"], 7);
        assert_eq!(v["pinned_skills"][0], "weather");
    }

    #[test]
    fn chat_request_empty_pinned_skills_not_serialized() {
        let req = ChatRequest::chat(
            "req-2",
            ModelSpec {
                name: "gpt-4o".into(),
                base_url: "https://api.openai.com/v1".into(),
                api_key: "sk".into(),
            },
            vec![ChatMessage {
                role: "user".into(),
                content: "你好".into(),
            }],
            "/tmp/ws",
            vec![],
            vec![],
            StopConditions::default(),
            None,
            vec![],
        );
        let v: Value = serde_json::from_str(&req.to_line().unwrap()).unwrap();
        assert!(v.get("pinned_skills").is_none(), "空 pinned_skills 不序列化");
        assert!(v.get("execution_mode").is_none(), "未指定执行模式时不序列化");
    }

    #[test]
    fn chat_request_execution_mode_roundtrip() {
        for mode in ["fast", "auto", "extreme"] {
            let req = ChatRequest::chat(
                "req-mode",
                ModelSpec {
                    name: "glm".into(),
                    base_url: "https://api.example.com/v1".into(),
                    api_key: "sk".into(),
                },
                vec![ChatMessage {
                    role: "user".into(),
                    content: "你好".into(),
                }],
                "/tmp/ws",
                vec![],
                vec![],
                StopConditions::default(),
                None,
                vec![],
            )
            .with_execution_mode(mode);
            let v: Value = serde_json::from_str(&req.to_line().unwrap()).unwrap();
            assert_eq!(v["execution_mode"], mode);
        }
        let legacy: ChatRequest = serde_json::from_str(
            r#"{"type":"request","id":"m0","action":"task.create","payload":{}}"#,
        )
        .unwrap();
        assert_eq!(legacy.execution_mode, "");
    }

    #[test]
    fn manage_request_has_no_chat_fields() {
        let req = ChatRequest::manage(
            "m1",
            "task.create",
            Some(serde_json::json!({"title": "任务", "model_name": null})),
        );
        let v: Value = serde_json::from_str(&req.to_line().unwrap()).unwrap();
        assert_eq!(v["action"], "task.create");
        assert!(v["model"].is_null(), "管理动作不携带 model");
        assert!(v.get("messages").is_none(), "空 messages 不序列化");
    }

    #[test]
    fn parse_done_event() {
        let ev = parse_event_line(r#"{"type":"done","id":"r1","answer":"答案"}"#).unwrap();
        assert_eq!(ev.kind, "done");
        assert_eq!(ev.answer.as_deref(), Some("答案"));
    }

    #[test]
    fn parse_error_event() {
        let ev = parse_event_line(
            r#"{"type":"error","id":"r1","message":"执行失败：Connection error."}"#,
        )
        .unwrap();
        assert_eq!(ev.kind, "error");
        assert!(ev.message.unwrap().contains("Connection error"));
    }

    #[test]
    fn parse_process_events() {
        for (line, kind) in [
            (r#"{"type":"token","id":"r1","text":"你"}"#, "token"),
            (
                r#"{"type":"confirm_request","id":"r1","confirm_id":"c1","summary":"shell: rm"}"#,
                "confirm_request",
            ),
            (
                r#"{"type":"todos_update","id":"r1","todos":[{"content":"a","status":"pending"}]}"#,
                "todos_update",
            ),
            (
                r#"{"type":"subagent_start","id":"r1","task":"写测试"}"#,
                "subagent_start",
            ),
            (
                r#"{"type":"tool_result","id":"r1","name":"shell","ok":true,"result":"ok"}"#,
                "tool_result",
            ),
            (
                r#"{"type":"skill_loaded","id":"r1","name":"weather"}"#,
                "skill_loaded",
            ),
            (
                r#"{"type":"result","id":"m1","ok":true,"data":[{"id":1}]}"#,
                "result",
            ),
            (
                r#"{"type":"router_decision","id":"r1","mode":"plan","reason":"多步骤"}"#,
                "router_decision",
            ),
            (
                r#"{"type":"plan_created","id":"r1","mode":"plan","plan":[{"id":"s1","title":"查","description":"查资料","depends_on":[]}]}"#,
                "plan_created",
            ),
            (
                r#"{"type":"plan_progress","id":"r1","sub_id":"s1","status":"done","result_summary":"已查到"}"#,
                "plan_progress",
            ),
            (
                r#"{"type":"review_result","id":"r1","ok":false,"gaps":["缺图表"],"rounds_left":1}"#,
                "review_result",
            ),
        ] {
            let ev = parse_event_line(line).unwrap();
            assert_eq!(ev.kind, kind, "line: {line}");
        }
    }

    #[test]
    fn parse_orchestration_event_fields() {
        // 对拍：Python 侧 orchestrator 事件字段能无损读出
        let ev = parse_event_line(
            r#"{"type":"plan_created","id":"r1","mode":"plan","plan":[{"id":"s1","title":"查","description":"查资料","depends_on":["s0"]}]}"#,
        )
        .unwrap();
        assert_eq!(ev.mode.as_deref(), Some("plan"));
        let rd = parse_event_line(
            r#"{"type":"router_decision","id":"r1","mode":"react","reason":"用户选择「快速」，跳过路由"}"#,
        )
        .unwrap();
        assert_eq!(rd.reason.as_deref(), Some("用户选择「快速」，跳过路由"));
        let plan = ev.plan.unwrap();
        assert_eq!(plan[0]["id"], "s1");
        assert_eq!(plan[0]["depends_on"][0], "s0");

        let ev = parse_event_line(
            r#"{"type":"plan_progress","id":"r1","sub_id":"s1","status":"failed","result_summary":"超时"}"#,
        )
        .unwrap();
        assert_eq!(ev.sub_id.as_deref(), Some("s1"));
        assert_eq!(ev.status.as_deref(), Some("failed"));
        assert_eq!(ev.result_summary.as_deref(), Some("超时"));

        let ev = parse_event_line(
            r#"{"type":"review_result","id":"r1","ok":true,"gaps":[],"rounds_left":2}"#,
        )
        .unwrap();
        assert_eq!(ev.ok, Some(true)); // review_result 与 result 事件共用 ok 字段
        assert_eq!(ev.gaps.unwrap().as_array().unwrap().len(), 0);
        assert_eq!(ev.rounds_left, Some(2));
    }
}
