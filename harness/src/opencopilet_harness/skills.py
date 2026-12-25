"""技能市场：搜索（skills.sh 回退 GitHub search API）、安装、卸载与来源记录。

skills 目录固定 ~/.agents/skills/<name>/（与 Rust scan_skills / agent_factory 同源）。
来源记录存 ~/.config/opencopilet/skills-installed.json，区分市场安装与本地手工放置。
安全约束：skill 名白名单、单文件/文件数/总大小上限、拒绝覆盖已存在目录。
"""

from __future__ import annotations

import base64
import io
import json
import os
import re
import shutil
import time
import urllib.error
import urllib.parse
import urllib.request
from typing import Any

SKILL_NAME_RE = re.compile(r"^[a-z0-9][a-z0-9._-]{0,63}$")
MAX_FILE_BYTES = 2 * 1024 * 1024
MAX_FILES = 200
MAX_TOTAL_BYTES = 20 * 1024 * 1024
HTTP_TIMEOUT = 15
GITHUB_API = "https://api.github.com"
SKILLS_SH_SEARCH = "https://skills.sh/api/search"


def skills_root() -> str:
    home = os.environ.get("HOME") or os.path.expanduser("~")
    return os.path.join(home, ".agents", "skills")


def installed_record_path() -> str:
    home = os.environ.get("HOME") or os.path.expanduser("~")
    return os.path.join(home, ".config", "opencopilet", "skills-installed.json")


def _load_records() -> dict[str, Any]:
    try:
        with open(installed_record_path(), encoding="utf-8") as f:
            data = json.load(f)
        return data if isinstance(data, dict) else {}
    except (OSError, ValueError):
        return {}


def _save_records(records: dict[str, Any]) -> None:
    path = installed_record_path()
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        json.dump(records, f, ensure_ascii=False, indent=2)


def _parse_frontmatter(text: str) -> dict[str, str]:
    """解析 SKILL.md 头部 YAML frontmatter 的简单 key: value。"""
    lines = text.splitlines()
    if not lines or lines[0].strip() != "---":
        return {}
    out: dict[str, str] = {}
    for line in lines[1:]:
        if line.strip() == "---":
            break
        if ":" in line and not line.startswith((" ", "\t")):
            key, _, value = line.partition(":")
            out[key.strip()] = value.strip().strip('"').strip("'")
    return out


# ---------- 搜索 ----------


def _http_json(url: str, token: str | None = None) -> Any:
    # GitHub API 强制要求 User-Agent，缺省会被拒（401/403）。
    req = urllib.request.Request(
        url, headers={"Accept": "application/json", "User-Agent": "opencopilet"}
    )
    if token:
        req.add_header("Authorization", f"Bearer {token}")
    with urllib.request.urlopen(req, timeout=HTTP_TIMEOUT) as resp:
        return json.loads(resp.read().decode("utf-8"))


def _github_token() -> str | None:
    return os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN") or None


def _search_github(query: str) -> list[dict[str, Any]]:
    token = _github_token()
    q = urllib.parse.quote(f"{query} filename:SKILL.md")
    data = _http_json(f"{GITHUB_API}/search/code?q={q}&per_page=20", token)
    results: list[dict[str, Any]] = []
    for item in data.get("items", []) if isinstance(data, dict) else []:
        repo = item.get("repository") or {}
        full_name = str(repo.get("full_name", ""))
        path = str(item.get("path", ""))
        if not full_name or not path.endswith("SKILL.md"):
            continue
        owner, _, repo_name = full_name.partition("/")
        skill_dir = path[: -len("SKILL.md")].strip("/")
        name = skill_dir.rsplit("/", 1)[-1] if skill_dir else repo_name
        results.append(
            {
                "name": name,
                "repo": full_name,
                "path": path,
                "description": "",
                "installs": None,
                "id": f"{full_name}@{name}",
            }
        )
    return results


def _search_github_repos(query: str) -> list[dict[str, Any]]:
    """GitHub 仓库搜索兜底（匿名可用；search/code 需要认证）。

    返回仓库条目；安装时再通过 Trees API 按 skill 名定位 SKILL.md 目录。
    """
    token = _github_token()
    q = urllib.parse.quote(f"{query} agent-skills")
    data = _http_json(f"{GITHUB_API}/search/repositories?q={q}&per_page=20", token)
    out: list[dict[str, Any]] = []
    for repo in (data.get("items", []) if isinstance(data, dict) else []):
        full = str(repo.get("full_name", ""))
        if "/" not in full:
            continue
        name = full.split("/", 1)[1]
        out.append(
            {
                "name": name,
                "repo": full,
                "path": "",
                "description": str(repo.get("description") or ""),
                "installs": repo.get("stargazers_count"),
                "id": f"{full}@{name}",
            }
        )
    return out


def _search_skills_sh(query: str) -> list[dict[str, Any]]:
    """skills.sh 搜索：响应项形如 {id: "owner/repo/skill", source, skillId, name, installs}。"""
    data = _http_json(f"{SKILLS_SH_SEARCH}?q={urllib.parse.quote(query)}")
    items = data if isinstance(data, list) else (data.get("skills") or data.get("results") or []) if isinstance(data, dict) else []
    out: list[dict[str, Any]] = []
    for it in items:
        if not isinstance(it, dict):
            continue
        full = str(it.get("source") or it.get("repo") or it.get("repo_full_name") or "")
        if not full and it.get("id"):
            # id 形如 owner/repo/skill → 前两段为仓库
            parts = str(it["id"]).split("/")
            if len(parts) >= 2:
                full = "/".join(parts[:2])
        name = str(it.get("skillId") or it.get("name") or "")
        if not full or "/" not in full or not name:
            continue
        out.append(
            {
                "name": name,
                "repo": full,
                "path": str(it.get("path", "")),
                "description": str(it.get("description", "")),
                "installs": it.get("installs"),
                "id": f"{full}@{name}",
            }
        )
    return out


def search(query: str) -> dict[str, Any]:
    """搜索技能市场。返回 {items, source}；source = skills.sh | github | none。

    skills.sh 优先；不可用或空结果时回退 GitHub 仓库搜索（匿名 API，
    search/code 需要认证不可匿名用，故走 search/repositories）。
    """
    query = query.strip()
    if not query:
        return {"items": [], "source": "none"}
    try:
        items = _search_skills_sh(query)
        if items:
            return {"items": items, "source": "skills.sh"}
    except (urllib.error.URLError, OSError, ValueError):
        pass
    try:
        items = _search_github_repos(query)
        if items:
            return {"items": items, "source": "github"}
    except urllib.error.HTTPError as e:
        if e.code in (403, 429):
            raise RuntimeError("GitHub API 限流，请稍后重试或设置 GITHUB_TOKEN") from e
        raise RuntimeError(f"技能市场搜索失败：HTTP {e.code}") from e
    except (urllib.error.URLError, OSError, ValueError) as e:
        raise RuntimeError(f"技能市场搜索失败：{e}") from e
    return {"items": [], "source": "none"}


# ---------- 列表 / 卸载 ----------


def list_installed() -> list[dict[str, Any]]:
    """列出已安装技能：[{name, description, source: market|local, repo?}]。"""
    root = skills_root()
    records = _load_records()
    out: list[dict[str, Any]] = []
    try:
        entries = sorted(os.listdir(root))
    except OSError:
        entries = []
    for name in entries:
        path = os.path.join(root, name)
        if not os.path.isdir(path):
            continue
        desc = ""
        try:
            with open(os.path.join(path, "SKILL.md"), encoding="utf-8") as f:
                desc = _parse_frontmatter(f.read()).get("description", "")
        except OSError:
            pass
        rec = records.get(name)
        out.append(
            {
                "name": name,
                "description": desc,
                "source": "market" if isinstance(rec, dict) else "local",
                "repo": rec.get("repo") if isinstance(rec, dict) else None,
            }
        )
    return out


def uninstall(name: str) -> dict[str, Any]:
    if not SKILL_NAME_RE.match(name):
        return {"ok": False, "error": f"非法技能名：{name}"}
    path = os.path.join(skills_root(), name)
    if not os.path.isdir(path):
        return {"ok": False, "error": f"技能不存在：{name}"}
    shutil.rmtree(path)
    records = _load_records()
    if records.pop(name, None) is not None:
        _save_records(records)
    return {"ok": True, "name": name}


# ---------- 安装 ----------

MAX_TARBALL_BYTES = 50 * 1024 * 1024


def _download_tarball(owner: str, repo_name: str, branch: str) -> bytes:
    """下载仓库 tar.gz（codeload.github.com 不在 API 限流范围内，匿名可用）。"""
    url = f"https://codeload.github.com/{owner}/{repo_name}/tar.gz/refs/heads/{branch}"
    req = urllib.request.Request(url, headers={"User-Agent": "opencopilet"})
    with urllib.request.urlopen(req, timeout=120) as resp:
        data = resp.read(MAX_TARBALL_BYTES + 1)
    if len(data) > MAX_TARBALL_BYTES:
        raise ValueError(f"仓库压缩包超过上限 {MAX_TARBALL_BYTES // (1024 * 1024)}MB")
    return data


def _skill_dir_from_tarball(data: bytes, skill: str) -> str | None:
    """在 tar.gz 中定位目标 skill 的目录前缀（相对仓库根）。

    支持任意层级目录名 == skill 的 SKILL.md（如 skills/pdf/SKILL.md、
    skills-main/skills/pdf/SKILL.md）或仓库根的单个 SKILL.md。
    """
    import tarfile

    tf = tarfile.open(fileobj=io.BytesIO(data), mode="r:gz")
    try:
        names = [m.name for m in tf.getmembers() if m.isfile()]
        # tar 首段是 "repo-main/"；剥掉它得到仓库内相对路径。
        def rel_of(name: str) -> str:
            parts = name.split("/")
            return "/".join(parts[1:]) if len(parts) > 1 else parts[0]

        skill_mds = [rel_of(n) for n in names if rel_of(n).endswith("SKILL.md")]
        for p in skill_mds:
            parts = p.split("/")
            if len(parts) >= 2 and parts[-2] == skill:
                return "/".join(parts[:-1])
        if "SKILL.md" in skill_mds:
            return ""
        return None
    finally:
        tf.close()


def _extract_skill(data: bytes, prefix: str, target: str) -> None:
    """从 tar.gz 中提取 prefix 目录下文件到 target（跳过超大文件与路径穿越）。"""
    import tarfile

    prefix = f"{prefix}/" if prefix else ""
    tf = tarfile.open(fileobj=io.BytesIO(data), mode="r:gz")
    try:
        members = [m for m in tf.getmembers() if m.isfile()]
        rels = []
        for m in members:
            parts = m.name.split("/")
            if len(parts) < 2:
                continue
            rel = "/".join(parts[1:])
            if not rel.startswith(prefix):
                continue
            inner = rel[len(prefix) :]
            if not inner or ".." in inner.split("/"):
                continue
            if m.size > MAX_FILE_BYTES:
                continue
            rels.append((m, inner))
        if len(rels) > MAX_FILES:
            raise ValueError(f"技能文件数超过上限 {MAX_FILES}")
        if not any(inner == "SKILL.md" for _, inner in rels):
            raise ValueError("技能缺少 SKILL.md")
        total = sum(m.size for m, _ in rels)
        if total > MAX_TOTAL_BYTES:
            raise ValueError(f"技能总大小超过上限 {MAX_TOTAL_BYTES // (1024 * 1024)}MB")

        os.makedirs(target, exist_ok=False)
        for m, inner in rels:
            dest = os.path.join(target, inner)
            os.makedirs(os.path.dirname(dest), exist_ok=True)
            f = tf.extractfile(m)
            if f is None:
                continue
            with open(dest, "wb") as out:
                shutil.copyfileobj(f, out)
    except Exception:
        shutil.rmtree(target, ignore_errors=True)
        raise
    finally:
        tf.close()


def _install_github(repo: str, skill: str, token: str | None) -> dict[str, Any]:
    """从 GitHub 仓库安装指定 skill 目录到 ~/.agents/skills/<skill>/。

    优先走匿名可用的 codeload tar.gz（不受 API 60 次/小时限流影响）；
    获取默认分支失败时回退 GitHub API。
    """
    owner, _, repo_name = repo.partition("/")
    if not owner or not repo_name:
        return {"ok": False, "error": f"仓库格式应为 owner/repo：{repo}"}
    if not SKILL_NAME_RE.match(skill):
        return {"ok": False, "error": f"非法技能名：{skill}"}

    target = os.path.join(skills_root(), skill)
    if os.path.exists(target):
        return {"ok": False, "error": f"技能已存在：{skill}（请先卸载再安装）"}

    # 默认分支：先问 API；失败则用常见默认值尝试（限流下仍可安装）。
    branch = ""
    if token:
        try:
            meta = _http_json(f"{GITHUB_API}/repos/{owner}/{repo_name}", token)
            branch = str(meta.get("default_branch", "")) if isinstance(meta, dict) else ""
        except (urllib.error.URLError, OSError, ValueError):
            branch = ""
    else:
        branch = "main"

    candidates = [b for b in [branch, "main", "master"] if b]
    last_err: Exception | None = None
    data: bytes | None = None
    for b in candidates:
        try:
            data = _download_tarball(owner, repo_name, b)
            break
        except urllib.error.HTTPError as e:
            last_err = e
            if e.code not in (404, 400):
                break
            continue
        except (urllib.error.URLError, OSError) as e:
            last_err = e
            break
    if data is None:
        if isinstance(last_err, urllib.error.HTTPError):
            return {"ok": False, "error": f"下载失败：HTTP {last_err.code}"}
        return {"ok": False, "error": f"下载失败：{last_err}"}

    matched = _skill_dir_from_tarball(data, skill)
    if matched is None:
        return {"ok": False, "error": f"仓库 {repo} 中未找到技能 {skill}"}
    try:
        _extract_skill(data, matched, target)
    except ValueError as e:
        return {"ok": False, "error": str(e)}

    records = _load_records()
    records[skill] = {
        "repo": f"{owner}/{repo_name}",
        "path": matched,
        "installed_at": int(time.time()),
    }
    _save_records(records)
    return {"ok": True, "name": skill, "path": target}


def install(repo: str, skill: str) -> dict[str, Any]:
    """安装技能：repo = "owner/repo"，skill = 技能目录名。"""
    try:
        return _install_github(repo, skill, _github_token())
    except urllib.error.HTTPError as e:
        if e.code in (403, 429):
            return {"ok": False, "error": "GitHub API 限流，请稍后重试或设置 GITHUB_TOKEN"}
        return {"ok": False, "error": f"下载失败：HTTP {e.code}"}
    except (urllib.error.URLError, OSError, ValueError) as e:
        return {"ok": False, "error": f"下载失败：{e}"}
