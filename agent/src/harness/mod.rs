//! Deep Agents（Python）桥接：协议、子进程宿主、常驻服务与存储客户端。

pub mod protocol;
pub mod service;
pub mod storage_client;
pub mod subprocess;
#[cfg(test)]
mod service_tests;
#[cfg(test)]
mod subprocess_tests;

pub use protocol::{
    parse_event_line, ChatMessage, ChatRequest, HarnessEvent, McpServerSpec, ModelSpec,
    StopConditions,
};
pub use service::{EventPoll, HarnessService};
pub use storage_client::{task_create, task_delete, task_list, task_messages, task_set_model,
    TaskInfo, TaskMessage};
pub use subprocess::{harness_dir, HarnessSubprocess};
