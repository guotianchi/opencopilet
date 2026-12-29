//! 任务 CRUD IPC 客户端（GUI 用）：经 [`HarnessService`] 调 task.* 管理动作。

use std::time::Duration;

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::Value;

use super::protocol::ChatRequest;
use super::service::HarnessService;

/// 管理动作默认超时。
const MANAGE_TIMEOUT: Duration = Duration::from_secs(10);

/// 一条任务元数据（sessions.db tasks 表）。
#[derive(Debug, Clone, Deserialize)]
pub struct TaskInfo {
    pub id: u64,
    pub title: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub model_name: Option<String>,
    #[serde(default)]
    pub execution_mode: String,
}

/// 一条持久化消息（checkpointer 回放）。
#[derive(Debug, Clone, Deserialize)]
pub struct TaskMessage {
    pub role: String,
    pub content: String,
}

/// 从 result 事件提取 data；ok=false 时报错。
fn data_of(ev: &super::protocol::HarnessEvent) -> Result<Value> {
    if ev.kind == "error" {
        anyhow::bail!(ev.message.clone().unwrap_or_else(|| "未知错误".into()));
    }
    let ok = ev.ok.unwrap_or(false);
    if !ok {
        anyhow::bail!(ev.message.clone().unwrap_or_else(|| "管理动作失败".into()));
    }
    Ok(ev.data.clone().unwrap_or(Value::Null))
}

/// 创建任务。
pub fn task_create(svc: &mut HarnessService, title: &str, model_name: Option<&str>) -> Result<TaskInfo> {
    let req = ChatRequest::manage(
        format!("tc-{}", now_millis()),
        "task.create",
        Some(serde_json::json!({ "title": title, "model_name": model_name })),
    );
    let ev = svc.manage(req, MANAGE_TIMEOUT)?;
    serde_json::from_value(data_of(&ev)?).context("解析 task.create 结果失败")
}

/// 列出全部任务。
pub fn task_list(svc: &mut HarnessService) -> Result<Vec<TaskInfo>> {
    let req = ChatRequest::manage(format!("tl-{}", now_millis()), "task.list", None);
    let ev = svc.manage(req, MANAGE_TIMEOUT)?;
    serde_json::from_value(data_of(&ev)?).context("解析 task.list 结果失败")
}

/// 删除任务（含其会话状态）。
pub fn task_delete(svc: &mut HarnessService, id: u64) -> Result<bool> {
    let req = ChatRequest::manage(
        format!("td-{}", now_millis()),
        "task.delete",
        Some(serde_json::json!({ "id": id })),
    );
    let ev = svc.manage(req, MANAGE_TIMEOUT)?;
    let data = data_of(&ev)?;
    Ok(data.get("deleted").and_then(|v| v.as_bool()).unwrap_or(false))
}

/// 设置任务绑定模型名。
pub fn task_set_model(svc: &mut HarnessService, id: u64, model_name: Option<&str>) -> Result<bool> {
    let req = ChatRequest::manage(
        format!("tsm-{}", now_millis()),
        "task.set_model",
        Some(serde_json::json!({ "id": id, "model_name": model_name })),
    );
    let ev = svc.manage(req, MANAGE_TIMEOUT)?;
    let data = data_of(&ev)?;
    Ok(data.get("updated").and_then(|v| v.as_bool()).unwrap_or(false))
}

/// 设置任务执行模式（fast | auto | extreme）。
pub fn task_set_mode(svc: &mut HarnessService, id: u64, execution_mode: &str) -> Result<bool> {
    let req = ChatRequest::manage(
        format!("tsmode-{}", now_millis()),
        "task.set_mode",
        Some(serde_json::json!({ "id": id, "execution_mode": execution_mode })),
    );
    let ev = svc.manage(req, MANAGE_TIMEOUT)?;
    let data = data_of(&ev)?;
    Ok(data.get("updated").and_then(|v| v.as_bool()).unwrap_or(false))
}

/// 重命名任务标题。
pub fn task_rename(svc: &mut HarnessService, id: u64, title: &str) -> Result<bool> {
    let req = ChatRequest::manage(
        format!("tr-{}", now_millis()),
        "task.rename",
        Some(serde_json::json!({ "id": id, "title": title })),
    );
    let ev = svc.manage(req, MANAGE_TIMEOUT)?;
    let data = data_of(&ev)?;
    Ok(data.get("updated").and_then(|v| v.as_bool()).unwrap_or(false))
}

/// 读取任务消息（checkpointer 回放）。
pub fn task_messages(svc: &mut HarnessService, id: u64) -> Result<Vec<TaskMessage>> {
    let req = ChatRequest::manage(
        format!("tm-{}", now_millis()),
        "task.messages",
        Some(serde_json::json!({ "id": id })),
    );
    let ev = svc.manage(req, MANAGE_TIMEOUT)?;
    serde_json::from_value(data_of(&ev)?).context("解析 task.messages 结果失败")
}

/// 覆写任务线程里最后一条 assistant 回答（回写文件标记行，重启后可重建卡片）。
pub fn task_update_answer(svc: &mut HarnessService, id: u64, answer: &str) -> Result<bool> {
    let req = ChatRequest::manage(
        format!("tua-{}", now_millis()),
        "task.update_answer",
        Some(serde_json::json!({ "id": id, "answer": answer })),
    );
    let ev = svc.manage(req, MANAGE_TIMEOUT)?;
    let data = data_of(&ev)?;
    Ok(data.get("updated").and_then(|v| v.as_bool()).unwrap_or(false))
}

/// 一条已安装技能（市场或本地）。
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct SkillEntry {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// market | local
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub repo: Option<String>,
}

/// 一条市场搜索结果。
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct SkillSearchItem {
    pub id: String,
    pub name: String,
    pub repo: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub installs: Option<u64>,
}

/// 搜索结果（source = skills.sh | github | none）。
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct SkillSearchResult {
    pub source: String,
    #[serde(default)]
    pub items: Vec<SkillSearchItem>,
}

/// 列出已安装技能。
pub fn skill_list(svc: &mut HarnessService) -> Result<Vec<SkillEntry>> {
    let req = ChatRequest::manage(format!("skl-{}", now_millis()), "skill.list", None);
    let ev = svc.manage(req, MANAGE_TIMEOUT)?;
    serde_json::from_value(data_of(&ev)?).context("解析 skill.list 结果失败")
}

/// 搜索技能市场。
pub fn skill_search(svc: &mut HarnessService, query: &str) -> Result<SkillSearchResult> {
    let req = ChatRequest::manage(
        format!("sks-{}", now_millis()),
        "skill.search",
        Some(serde_json::json!({ "query": query })),
    );
    let ev = svc.manage(req, MANAGE_TIMEOUT)?;
    serde_json::from_value(data_of(&ev)?).context("解析 skill.search 结果失败")
}

/// 安装技能（repo=owner/repo，skill=技能目录名）。
pub fn skill_install(svc: &mut HarnessService, repo: &str, skill: &str) -> Result<()> {
    let req = ChatRequest::manage(
        format!("ski-{}", now_millis()),
        "skill.install",
        Some(serde_json::json!({ "repo": repo, "skill": skill })),
    );
    let ev = svc.manage(req, MANAGE_TIMEOUT)?;
    data_of(&ev)?;
    Ok(())
}

/// 卸载技能。
pub fn skill_uninstall(svc: &mut HarnessService, name: &str) -> Result<()> {
    let req = ChatRequest::manage(
        format!("sku-{}", now_millis()),
        "skill.uninstall",
        Some(serde_json::json!({ "name": name })),
    );
    let ev = svc.manage(req, MANAGE_TIMEOUT)?;
    data_of(&ev)?;
    Ok(())
}

fn now_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}


#[cfg(test)]
mod skill_tests {
    use super::*;

    #[test]
    fn skill_entry_and_search_result_deserialize() {
        let entry: SkillEntry = serde_json::from_value(serde_json::json!({
            "name": "pdf", "description": "PDF 处理", "source": "market", "repo": "anthropics/skills"
        }))
        .unwrap();
        assert_eq!(entry.name, "pdf");
        assert_eq!(entry.source, "market");
        assert_eq!(entry.repo.as_deref(), Some("anthropics/skills"));

        // 本地技能：repo 缺失、description 缺失
        let local: SkillEntry =
            serde_json::from_value(serde_json::json!({"name": "my-skill", "source": "local"}))
                .unwrap();
        assert_eq!(local.description, "");
        assert_eq!(local.repo, None);

        let res: SkillSearchResult = serde_json::from_value(serde_json::json!({
            "source": "github",
            "items": [{"id": "acme/skills@demo", "name": "demo", "repo": "acme/skills",
                       "path": "skills/demo/SKILL.md", "description": "演示", "installs": 12}]
        }))
        .unwrap();
        assert_eq!(res.source, "github");
        assert_eq!(res.items[0].installs, Some(12));
    }

    #[test]
    fn skill_manage_requests_carry_payload() {
        let req = ChatRequest::manage(
            "s1",
            "skill.install",
            Some(serde_json::json!({"repo": "acme/skills", "skill": "demo"})),
        );
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["action"], "skill.install");
        assert_eq!(v["payload"]["repo"], "acme/skills");
    }
}
