# skill-market

## Purpose

技能页与第三方技能市场：设置窗口的「技能」独立页签，支持搜索市场、从 GitHub 安装/卸载到 `~/.agents/skills/`，并记录来源。

## Requirements

### Requirement: 技能独立页签与技能市场窗口

设置窗口 SHALL 提供独立的「技能」导航页，与「工具配置」页签分离。布局 SHALL 为上下结构：上部「＋ 新增技能」按钮，下部已安装技能列表（名称、描述、来源标签「市场 · owner/repo」或「本地」、卸载按钮），并提示「下一次对话生效（当前轮次不受影响）」。已安装列表 SHALL 提供搜索框（按名称/描述/仓库过滤，大小写不敏感，带「清除」按钮；无匹配时显示提示）。点击「＋ 新增技能」SHALL 弹出独立的「技能市场」窗口（不内嵌在技能页），窗口内含搜索框、结果列表（名称/仓库/安装量/描述）与安装按钮；搜索与安装 SHALL 在后台执行，进行中显示「搜索中…」/「正在安装…」进度（按钮禁用并显示等待态），完成后刷新结果或提示错误；安装成功后 SHALL 刷新技能页已安装列表，并移除对应搜索结果。

#### Scenario: 从市场窗口安装技能

- **WHEN** 点击技能页「＋ 新增技能」并搜索、点击某条结果的「安装」且安装成功
- **THEN** 技能市场窗口显示「已安装 <name>」，设置窗口技能页的已安装列表出现该技能

### Requirement: 市场搜索

Python harness SHALL 提供 `skill.search` 管理动作：先尝试 skills.sh 搜索接口（响应项含 `id=owner/repo/skill`、`source`、`skillId`、`installs`），失败或空结果时回退 GitHub 仓库搜索 `search/repositories`（匿名可用；`search/code` 需认证不可匿名用；可选 `GITHUB_TOKEN`/`GH_TOKEN` 鉴权）；GitHub 限流 SHALL 返回明确错误文案而非静默失败。所有 HTTP 请求 SHALL 带 `User-Agent`。结果 SHALL 为 `{source, items:[{id,name,repo,path,description,installs}]}`，`source = skills.sh | github | none`。

### Requirement: 安装与安全约束

`skill.install` SHALL 通过匿名可用的 GitHub codeload tar.gz（`refs/heads/<default_branch>`，不受 API 60 次/小时限流影响）下载 `owner/repo`，在压缩包内定位目标 `skill` 目录（任意层级目录名匹配，或仓库根 `SKILL.md`），只提取该目录下文件写入 `~/.agents/skills/<skill>/`。SHALL 拒绝非法技能名（仅允许 `[a-z0-9._-]`）、已存在同名目录、缺少 `SKILL.md`、文件数 > 200、总大小 > 20MB、压缩包 > 50MB；单个文件 > 2MB SHALL 跳过。来源 SHALL 记录在 `~/.config/opencopilet/skills-installed.json`。

### Requirement: 卸载与管理动作

`skill.uninstall` SHALL 删除 `~/.agents/skills/<name>/` 并清除来源记录；`skill.list` SHALL 返回已安装列表（含 `source: market|local`）。所有 `skill.*` 管理动作 SHALL 在 harness 常驻服务中经 executor 执行，避免阻塞 ping/取消。Rust 侧 `storage_client` SHALL 提供 `skill_list` / `skill_search` / `skill_install` / `skill_uninstall`。

#### Scenario: 安装后生效

- **WHEN** 用户从市场安装技能成功
- **THEN** `~/.agents/skills/<skill>/` 出现该技能目录，左栏列表出现该技能且来源标签为「市场 · owner/repo」
- **AND** `build_agent` 每轮强制重扫 skill 目录，下一次对话即加载该技能
