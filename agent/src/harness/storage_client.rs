//! 任务 CRUD IPC 客户端：经 Harness 常驻服务调 task.* / skill.* 管理动作。
//!
//! 多任务并行改造后所有函数不再借 `&mut HarnessService`：发送走共享连接的
//! 发送锁（瞬间持有），result 事件由中央分发线程按 req.id 路由回来——管理
//! 动作与长轮次 chat 并发互不阻塞。`svc` 形参保留为 `()` 占位以便调用方
//! 渐进迁移；GUI 侧统一经 `crate::agent_session` 的分发入口调用。

use std::time::Duration;

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::Value;

use super::protocol::{ChatRequest, HarnessEvent};
use super::service::HarnessService;

/// 管理动作默认超时。
pub const MANAGE_TIMEOUT: Duration = Duration::from_secs(10);

/// 管理动作传输抽象：GUI 用中央分发器（manage_call），CLI/测试用直连服务。
///
/// 返回该动作的 result/error 事件。做成 trait 是为了让 storage_client 的
/// 函数在两种宿主下复用同一套解析逻辑。
pub trait ManageTransport {
    fn manage_call(&mut self, action: &str, payload: Option<Value>) -> Result<HarnessEvent>;
}

/// 直连服务实现（CLI 每请求子进程、单线程场景）：发送后自己收 result，
/// 跳过其它请求的事件——原 HarnessService::manage 的行为。
impl ManageTransport for HarnessService {
    fn manage_call(&mut self, action: &str, payload: Option<Value>) -> Result<HarnessEvent> {
        let req = ChatRequest::manage(
            format!("m-{}", now_millis()),
            action,
            payload,
        );
        self.manage(req, MANAGE_TIMEOUT)
    }
}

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
pub fn task_create(t: &mut impl ManageTransport, title: &str, model_name: Option<&str>) -> Result<TaskInfo> {
    let ev = t.manage_call(
        "task.create",
        Some(serde_json::json!({ "title": title, "model_name": model_name })),
    )?;
    serde_json::from_value(data_of(&ev)?).context("解析 task.create 结果失败")
}

/// 列出全部任务。
pub fn task_list(t: &mut impl ManageTransport) -> Result<Vec<TaskInfo>> {
    let ev = t.manage_call("task.list", None)?;
    serde_json::from_value(data_of(&ev)?).context("解析 task.list 结果失败")
}

/// 删除任务（含其会话状态）。
pub fn task_delete(t: &mut impl ManageTransport, id: u64) -> Result<bool> {
    let ev = t.manage_call("task.delete", Some(serde_json::json!({ "id": id })))?;
    let data = data_of(&ev)?;
    Ok(data.get("deleted").and_then(|v| v.as_bool()).unwrap_or(false))
}

/// 设置任务绑定模型名。
pub fn task_set_model(t: &mut impl ManageTransport, id: u64, model_name: Option<&str>) -> Result<bool> {
    let ev = t.manage_call(
        "task.set_model",
        Some(serde_json::json!({ "id": id, "model_name": model_name })),
    )?;
    let data = data_of(&ev)?;
    Ok(data.get("updated").and_then(|v| v.as_bool()).unwrap_or(false))
}

/// 设置任务执行模式（fast | auto | extreme）。
pub fn task_set_mode(t: &mut impl ManageTransport, id: u64, execution_mode: &str) -> Result<bool> {
    let ev = t.manage_call(
        "task.set_mode",
        Some(serde_json::json!({ "id": id, "execution_mode": execution_mode })),
    )?;
    let data = data_of(&ev)?;
    Ok(data.get("updated").and_then(|v| v.as_bool()).unwrap_or(false))
}

/// 重命名任务标题。
pub fn task_rename(t: &mut impl ManageTransport, id: u64, title: &str) -> Result<bool> {
    let ev = t.manage_call(
        "task.rename",
        Some(serde_json::json!({ "id": id, "title": title })),
    )?;
    let data = data_of(&ev)?;
    Ok(data.get("updated").and_then(|v| v.as_bool()).unwrap_or(false))
}

/// 读取任务消息（checkpointer 回放）。
pub fn task_messages(t: &mut impl ManageTransport, id: u64) -> Result<Vec<TaskMessage>> {
    let ev = t.manage_call("task.messages", Some(serde_json::json!({ "id": id })))?;
    serde_json::from_value(data_of(&ev)?).context("解析 task.messages 结果失败")
}

/// 覆写任务线程里最后一条 assistant 回答（回写文件标记行，重启后可重建卡片）。
pub fn task_update_answer(t: &mut impl ManageTransport, id: u64, answer: &str) -> Result<bool> {
    let ev = t.manage_call(
        "task.update_answer",
        Some(serde_json::json!({ "id": id, "answer": answer })),
    )?;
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
pub fn skill_list(t: &mut impl ManageTransport) -> Result<Vec<SkillEntry>> {
    let ev = t.manage_call("skill.list", None)?;
    serde_json::from_value(data_of(&ev)?).context("解析 skill.list 结果失败")
}

/// 搜索技能市场。
pub fn skill_search(t: &mut impl ManageTransport, query: &str) -> Result<SkillSearchResult> {
    let ev = t.manage_call("skill.search", Some(serde_json::json!({ "query": query })))?;
    serde_json::from_value(data_of(&ev)?).context("解析 skill.search 结果失败")
}

/// 安装技能（repo=owner/repo，skill=技能目录名）。
pub fn skill_install(t: &mut impl ManageTransport, repo: &str, skill: &str) -> Result<()> {
    let ev = t.manage_call(
        "skill.install",
        Some(serde_json::json!({ "repo": repo, "skill": skill })),
    )?;
    data_of(&ev)?;
    Ok(())
}

/// 卸载技能。
pub fn skill_uninstall(t: &mut impl ManageTransport, name: &str) -> Result<()> {
    let ev = t.manage_call("skill.uninstall", Some(serde_json::json!({ "name": name })))?;
    data_of(&ev)?;
    Ok(())
}

/// 用量总览（时间范围内合计）。
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct UsageTotals {
    #[serde(default)]
    pub requests: u64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_tokens: u64,
}

/// 一个时间桶（hour 或 day 粒度）的用量。
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct UsageBucket {
    /// 本地时区桶起点，ISO 格式：`2026-12-30T14:00:00`。
    pub bucket: String,
    #[serde(default)]
    pub requests: u64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    /// 端点未上报缓存的桶为 None（GUI 显示 — / 曲线断开）。
    #[serde(default)]
    pub cached_tokens: Option<u64>,
}

/// 用量统计查询结果。
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct UsageStats {
    pub granularity: String,
    pub totals: UsageTotals,
    #[serde(default)]
    pub buckets: Vec<UsageBucket>,
}

/// 查询模型用量统计（时间范围 epoch 毫秒含端；granularity = hour | day）。
pub fn usage_stats(
    t: &mut impl ManageTransport,
    start_ms: u64,
    end_ms: u64,
    granularity: &str,
) -> Result<UsageStats> {
    let ev = t.manage_call(
        "usage.stats",
        Some(serde_json::json!({
            "start_ms": start_ms,
            "end_ms": end_ms,
            "granularity": granularity,
        })),
    )?;
    serde_json::from_value(data_of(&ev)?).context("解析 usage.stats 结果失败")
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

    #[test]
    fn usage_stats_deserializes_totals_buckets_and_null_cache() {
        let stats: UsageStats = serde_json::from_value(serde_json::json!({
            "granularity": "hour",
            "totals": {"requests": 12, "input_tokens": 3456, "output_tokens": 789,
                       "cached_tokens": 100},
            "buckets": [
                {"bucket": "2026-12-30T14:00:00", "requests": 7, "input_tokens": 2000,
                 "output_tokens": 500, "cached_tokens": 100},
                {"bucket": "2026-12-30T15:00:00", "requests": 5, "input_tokens": 1456,
                 "output_tokens": 289, "cached_tokens": null}
            ]
        }))
        .unwrap();
        assert_eq!(stats.totals.requests, 12);
        assert_eq!(stats.buckets.len(), 2);
        assert_eq!(stats.buckets[0].cached_tokens, Some(100));
        assert_eq!(stats.buckets[1].cached_tokens, None);

        // 宽松缺省：totals 字段缺失不报错。
        let empty: UsageStats = serde_json::from_value(serde_json::json!({
            "granularity": "day", "totals": {}, "buckets": []
        }))
        .unwrap();
        assert_eq!(empty.totals.input_tokens, 0);
        assert!(empty.buckets.is_empty());
    }
}
