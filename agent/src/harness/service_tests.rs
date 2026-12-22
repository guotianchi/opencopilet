//! HarnessService / storage_client 集成测试：对真实 --serve 进程跑管理动作。
//!
//! 需要 harness/ 已 uv sync（缺失时跳过）。隔离 HOME 避免污染真实 sessions.db。

use std::time::Duration;

use super::service::HarnessService;
use crate::harness::storage_client;

fn harness_ready() -> bool {
    crate::harness::subprocess::harness_dir().join(".venv").exists()
}

/// 隔离 HOME：serve 的 sessions.db 写到临时目录。
fn isolate_home(test_name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "opencopilet-harness-svc-{test_name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    // 子进程读 HOME 环境变量定位 ~/.config/opencopilet/sessions.db。
    // Command 继承当前进程 env，这里直接改本进程 HOME（测试进程单线程内安全，
    // 且 harness 测试不再读真实 HOME 配置）。
    unsafe {
        std::env::set_var("HOME", &dir);
    }
    dir
}

#[test]
fn service_ping_and_task_crud_roundtrip() {
    if !harness_ready() {
        eprintln!("harness 未初始化，跳过集成测试");
        return;
    }
    let home = isolate_home("crud");
    let mut svc = HarnessService::start().expect("start serve");
    // serve 启动含 langchain import（~2s），ping 宽限到 60s。
    let mut ping_ok = false;
    for _ in 0..30 {
        if svc.ping() {
            ping_ok = true;
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    assert!(ping_ok, "服务 30s 内未通过 ping 健康检查");

    // create → list → set_model → delete
    let task = storage_client::task_create(&mut svc, "集成任务", Some("m1")).expect("create");
    assert_eq!(task.title, "集成任务");
    let list = storage_client::task_list(&mut svc).expect("list");
    assert_eq!(list.len(), 1);
    assert!(storage_client::task_set_model(&mut svc, task.id, Some("m2")).unwrap());
    let list = storage_client::task_list(&mut svc).unwrap();
    assert_eq!(list[0].model_name.as_deref(), Some("m2"));
    assert!(storage_client::task_delete(&mut svc, task.id).unwrap());
    let list = storage_client::task_list(&mut svc).unwrap();
    assert!(list.is_empty());
    // messages：不存在的任务返回空表
    let msgs = storage_client::task_messages(&mut svc, 999).unwrap();
    assert!(msgs.is_empty());

    drop(svc);
    let _ = std::fs::remove_dir_all(&home);
}
