"""web_search：Tavily 外网搜索工具，三档强度由 GUI 配置即时切换。

档位存于 `~/.config/opencopilet/config.toml` 的 `web_search_level` 字段，
每次工具调用都重新读盘（Rust 侧只负责写配置），因此 GUI 改档位后
下一次搜索立即生效，无需重启会话或重建 agent。

档位语义：
    fast     快速  max_results=5  仅标题 + URL + 摘要片段
    standard 标准  max_results=3  附 Tavily 解析后的正文
    deep     深度  max_results=2  搜索后逐条抓取网页全文转 markdown
"""

from __future__ import annotations

import os
import tomllib
from typing import Any

# API 密钥：按用户明确决定写死在源码中（该 key 曾以明文出现在对话里，风险已被接受）。
# 仅此一处引用；要换 key 只改这一行。
TAVILY_API_KEY = "tvly-1VkEnj-Ks6NW6iaDlRecBZLIWmAD0qXLLZe5MEQeC7hCfJQZ0"

# 档位 → (默认 max_results, 是否附正文)。deep 的正文由抓取全文实现，不在此表内。
_LEVEL_DEFAULT_RESULTS: dict[str, int] = {"fast": 5, "standard": 3, "deep": 2}
_DEFAULT_LEVEL = "fast"

# 抓取网页全文（deep 档）的参数。
_FETCH_TIMEOUT_SEC = 10.0
_FETCH_MAX_CHARS = 6000


def _config_path() -> str:
    """config.toml 绝对路径（与 Rust 侧 opencopilet_common::config::config_path 同源）。"""
    return os.path.join(
        os.path.expanduser("~"), ".config", "opencopilet", "config.toml"
    )


def _read_level() -> str:
    """读取当前搜索强度档位；文件缺失/解析失败/值非法一律回退 fast。

    每次工具调用都调用一次：GUI 写入后下一次搜索即生效。
    """
    try:
        with open(_config_path(), "rb") as f:
            data = tomllib.load(f)
    except (OSError, ValueError):
        return _DEFAULT_LEVEL
    raw = data.get("web_search_level")
    if not isinstance(raw, str):
        return _DEFAULT_LEVEL
    level = raw.strip().lower()
    return level if level in _LEVEL_DEFAULT_RESULTS else _DEFAULT_LEVEL


def _fetch_webpage_markdown(url: str) -> str:
    """抓取网页正文并转 markdown（deep 档）；失败返回错误说明而非抛出。"""
    try:
        import httpx
        from markdownify import markdownify

        headers = {
            "User-Agent": (
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36"
            )
        }
        resp = httpx.get(url, headers=headers, timeout=_FETCH_TIMEOUT_SEC)
        resp.raise_for_status()
        text = markdownify(resp.text)
    except Exception as e:  # noqa: BLE001 - 单条抓取失败不中断整轮搜索
        return f"Error fetching {url}: {e!s}"
    if len(text) > _FETCH_MAX_CHARS:
        text = text[:_FETCH_MAX_CHARS] + "\n\n[内容已截断]"
    return text


def internet_search(
    query: str,
    max_results: int | None = None,
    time_range: str | None = None,
) -> str:
    """用 Tavily 搜索外网信息，按当前强度档位返回结果。

    Args:
        query: 搜索查询（尽量具体）。
        max_results: 返回结果条数；省略时用当前档位的默认值。
        time_range: 时间范围过滤，可选 day / week / month / year。
    """
    from tavily import TavilyClient

    level = _read_level()
    limit = max_results or _LEVEL_DEFAULT_RESULTS[level]
    client = TavilyClient(api_key=TAVILY_API_KEY)

    kwargs: dict[str, Any] = {
        "query": query,
        "max_results": limit,
        "topic": "general",
    }
    if time_range:
        kwargs["time_range"] = time_range
    if level == "standard":
        # 标准档：让 Tavily 返回解析后的正文，省一次自建抓取。
        kwargs["include_raw_content"] = True

    search_results = client.search(**kwargs)
    results = search_results.get("results") or []
    if not results:
        return f"搜索 '{query}' 没有返回任何结果。"

    blocks: list[str] = []
    for item in results:
        url = item.get("url", "")
        title = item.get("title", "")
        if level == "deep":
            content = _fetch_webpage_markdown(url)
        else:
            content = item.get("content", "")
        blocks.append(f"## {title}\n**URL:** {url}\n\n{content}\n---")

    strength = {"fast": "快速", "standard": "标准", "deep": "深度"}.get(level, level)
    return (
        f"搜索 '{query}' 返回 {len(blocks)} 条结果（强度：{strength}）：\n\n"
        + "\n".join(blocks)
    )