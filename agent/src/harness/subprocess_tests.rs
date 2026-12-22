//! subprocess 宿主集成测试：用真实 harness Python 入口做往返。
//!
//! 需要 harness/ 已 uv sync（期 4 会做自动引导；CI 环境缺失时跳过）。

use std::time::Duration;

use super::subprocess::HarnessSubprocess;
use crate::harness::protocol::{ChatMessage, ChatRequest, ModelSpec};

fn harness_ready() -> bool {
    crate::harness::subprocess::harness_dir().join(".venv").exists()
        && crate::harness::subprocess::harness_dir()
            .join("src/opencopilet_harness/__main__.py")
            .exists()
}

#[test]
fn subprocess_roundtrip_error_event() {
    if !harness_ready() {
        eprintln!("harness 未初始化，跳过集成测试");
        return;
    }
    let mut sub = HarnessSubprocess::spawn().expect("spawn");
    let req = ChatRequest::chat(
        "t-err",
        ModelSpec {
            name: "x".into(),
            base_url: "https://invalid.invalid".into(), // 必然连接失败
            api_key: "k".into(),
        },
        vec![ChatMessage {
            role: "user".into(),
            content: "hi".into(),
        }],
        std::env::temp_dir().to_string_lossy(),
        Vec::new(),
        Vec::new(),
        Default::default(),
        None,
        Vec::new(),
    );
    sub.send(&req).unwrap();
    let ev = sub.wait_done("t-err", Duration::from_secs(120)).unwrap();
    assert_eq!(ev.kind, "error", "假模型地址应产生 error 事件");
    let _ = sub.wait();
}

#[test]
fn subprocess_bad_json_gets_error() {
    if !harness_ready() {
        eprintln!("harness 未初始化，跳过集成测试");
        return;
    }
    let mut sub = HarnessSubprocess::spawn().unwrap();
    // 直接写非法 JSON（绕过 to_line）。
    use std::io::Write;
    writeln!(sub.stdin, "not-json").unwrap();
    sub.stdin.flush().unwrap();
    let ev = sub.next_event().unwrap().expect("应收到错误事件");
    assert_eq!(ev.kind, "error");
    assert!(ev.message.unwrap().contains("解析失败"));
    sub.child.kill().ok();
}
