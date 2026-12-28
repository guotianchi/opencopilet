# Tasks: opencopilet-docling-read

## Tasks

- [x] 1 依赖：`harness/pyproject.toml` 增 `docling>=2.0`，`uv lock`/`uv sync`
      锁定（macOS wheel 无 CUDA 依赖）；确认 import 与版本（2.159.2，
      venv 134MB→1.1GB）
- [x] 2 `docling_read.py`：按扩展名分派转换（docx/xlsx/pptx/html/pdf →
      docling Markdown），全局单例 `DocumentConverter`、懒加载、50 KB
      截断、失败降级；单测 12 项全绿（真造 docx/xlsx + 失败降级 + 截断）
- [x] 3 `agent_factory.py`：`DoclingShellBackend` 覆盖 `read` 接管文档
      类型，其余走父类；替换装配；系统提示词补充说明；类型分派单测
- [x] 4 回归：Python 编译/单测 + `cargo test --workspace` 53 全绿 +
      workflow complete
