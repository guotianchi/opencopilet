# Proposal: 完整 docling 增强文件读取（read_file 支持文档转 Markdown）

## 范围

改造 Python harness 的文件读取：agent 的 `read_file` 对文档类型
（docx/xlsx/pptx/html/pdf）返回 docling 转出的 Markdown/结构化文本，
而不是现在的乱码或 base64。纯文本与图片/音视频行为不变。Rust 侧零改动。

用户已明确选择**完整 docling**（含 PyTorch 版面/表格模型，本机 M1 16GB
实测 +1.55 GB 环境 + 首次转换下 0.5 GB 模型；PDF 走本地模型转换，支持
扫描件 OCR 与表格重建）。

## 现状（已核实）

- `read_file` 分派链：`FilesystemMiddleware` 工具 → `backend.read()`；
  `LocalShellBackend` 继承 `FilesystemBackend` 且未覆盖 `read` → 写
  `DoclingShellBackend(LocalShellBackend)` 覆盖 `read` 即可全量接管，
  不动 deepagents 内部
- `FilesystemBackend.read` 返回 `ReadResult`（content + 分页元数据），
  文本类型按行分页（默认 2000 行）
- 现有 `_EXTENSION_TO_FILE_TYPE`：docx/xlsx 等未知扩展名被当 text 读出
  乱码；pdf/pptx/ppt 走 base64（仅多模态模型可用）
- 完整 docling：`pip install docling`（macOS 自带 MPS 加速，无 Linux
  CUDA 坑）；环境 +1.55 GB、模型缓存 +0.5 GB（`~/.cache/huggingface`，
  首次转换时下载）

## 做法

- 依赖：`harness/pyproject.toml` 增 `docling>=2.0`（先 CPU 索引装 torch
  再装 docling 的顺序在 macOS 非必需，macOS wheel 无 CUDA 依赖，直接装）
- 新增 `harness/src/opencopilet_harness/docling_read.py`：
  - `convert_document(path) -> str | None`：按扩展名分派——
    docx/xlsx/pptx/html/pdf → `DocumentConverter().convert()` 输出
    Markdown；其余返回 None（走原逻辑）
  - 全局单例 `DocumentConverter`（模型只加载一次）；懒加载 import
    （未用到文档类型不加载 torch）
  - 大文档截断保护：转换结果超过 ~50 KB 时截断并加提示行
  - 转换失败/加密文档 → 返回 None 或错误说明，降级为默认行为
- `agent_factory.py`：新增 `DoclingShellBackend(LocalShellBackend)`，覆盖
  `read(file_path, offset, limit)`——docling 可转换的类型直接返回全文
  `ReadResult`（超长时截断），其余类型 `super().read()`；`build_agent`
  用它替换 `LocalShellBackend`
- 系统提示词补一句：docx/xlsx/pdf 等文档直接 `read_file` 即得可读 Markdown
- 失败语义：docling 转换抛错 → 返回带错误说明的 `ReadResult`
  （模型可自行改用 execute + python 脚本），不中断回合

## 非目标

- 不做图片/音视频内容解析（维持 base64 现状）
- 不改 Rust 协议与 GUI

## 验收

- [ ] `harness` venv 安装 docling 成功（+~1.5 GB，含 CPU/MPS 版 torch）
- [ ] 单测：`.docx`（含表格）转出 Markdown 含标题与表格；`.xlsx` 转出
      表格 Markdown；`.pdf` 转出结构化文本；`.txt/.py` 走原逻辑逐字节一致；
      转换失败降级不抛异常
- [ ] `build_agent` 装配 `DoclingShellBackend`，`read_file("x.docx")`
      端到端返回 Markdown
- [ ] `cargo test --workspace` 不受影响（纯 Python 改动）

## 风险

- docling 首次 import 慢（torch 加载 1-2 s）→ 懒加载 + 单例转换器，
  未用到文档类型不加载
- 首次 PDF 转换从 HuggingFace 下 0.5 GB 模型（需联网，国内网络可能慢）→
  失败降级为错误提示，模型可改走 execute；`docling-tools models download`
  可预热
- 加密/损坏文档转换抛错 → 已设计为错误 ReadResult 降级
- xlsx 大表转 Markdown 可能巨大 → 50 KB 截断保护
- 内存：16 GB Mac 上转换时占 2-4 GB（MPS 加速），与其他进程共存可接受

## 验证

- `cd harness && uv sync`（锁定新依赖）+ 单测（真造 docx/xlsx 小文件 +
  失败降级 + 截断）+ Python 编译检查
- `cargo test --workspace` 回归（应全绿）
- 手工冒烟：粘贴 docx/pdf 让 agent 总结内容
