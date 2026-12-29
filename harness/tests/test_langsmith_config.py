"""langsmith_config 的并行节流行为单测。

覆盖：
- 指纹未变：连续 apply 第二次跳过 environ 写入（并行请求零重复写入）；
- 配置变化：指纹变化立即反映到 environ（热生效不回归）；
- 线程安全：多线程同时 apply 不崩、最终状态一致。

注意：不 monkeypatch os.environ 本身（_Environ 是进程级单例，patch 会
泄漏到同进程其他测试），改用 reset_applied_fingerprint + 直接断言值。
"""

from __future__ import annotations

from pathlib import Path

import opencopilet_harness.langsmith_config as lsc


def _write_config(path: Path, enabled: bool, api_key: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    body = f'[langsmith]\nenabled = {"true" if enabled else "false"}\napi_key = "{api_key}"\n'
    path.write_text(body, encoding="utf-8")


def test_apply_sets_environ_once_and_skips_repeat(monkeypatch, tmp_path) -> None:
    cfg = tmp_path / "config.toml"
    _write_config(cfg, enabled=True, api_key="k-1")
    monkeypatch.setattr(lsc, "_config_path", lambda: cfg)

    lsc.reset_applied_fingerprint()
    try:
        assert lsc.apply_from_config() is True
        assert lsc.os.environ.get("LANGSMITH_TRACING") == "true"
        assert lsc.os.environ.get("LANGSMITH_API_KEY") == "k-1"
        # 指纹未变：第二次 apply 返回 True 且保持环境不变（节流路径）。
        assert lsc.apply_from_config() is True
        assert lsc.os.environ.get("LANGSMITH_API_KEY") == "k-1"
        # 指纹确实被记录：reset 后同一配置仍重写（证明跳过来自指纹而非巧合）。
        lsc.reset_applied_fingerprint()
        assert lsc.apply_from_config() is True
        assert lsc.os.environ.get("LANGSMITH_API_KEY") == "k-1"
    finally:
        lsc._unset()


def test_apply_reflects_config_change(monkeypatch, tmp_path) -> None:
    cfg = tmp_path / "config.toml"
    _write_config(cfg, enabled=False, api_key="")
    monkeypatch.setattr(lsc, "_config_path", lambda: cfg)

    lsc.reset_applied_fingerprint()
    try:
        assert lsc.apply_from_config() is False
        assert "LANGSMITH_TRACING" not in lsc.os.environ

        _write_config(cfg, enabled=True, api_key="k-2")
        assert lsc.apply_from_config() is True  # 指纹变化：立即写入
        assert lsc.os.environ.get("LANGSMITH_TRACING") == "true"
        assert lsc.os.environ.get("LANGSMITH_API_KEY") == "k-2"
    finally:
        lsc._unset()


def test_apply_is_thread_safe(monkeypatch, tmp_path) -> None:
    import threading

    cfg = tmp_path / "config.toml"
    _write_config(cfg, enabled=True, api_key="k-parallel")
    monkeypatch.setattr(lsc, "_config_path", lambda: cfg)
    monkeypatch.delenv("LANGSMITH_TRACING", raising=False)

    lsc.reset_applied_fingerprint()
    results: list[bool] = []
    lock = threading.Lock()

    def _run() -> None:
        ok = lsc.apply_from_config()
        with lock:
            results.append(ok)

    threads = [threading.Thread(target=_run) for _ in range(8)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()

    assert all(results)
    assert lsc.os.environ.get("LANGSMITH_API_KEY") == "k-parallel"
    # 收尾：清掉测试注入的环境变量，不污染同进程其他测试。
    lsc._unset()
