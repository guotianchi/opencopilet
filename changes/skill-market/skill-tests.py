import sys, os, json, tempfile, base64
sys.path.insert(0, "src")
from unittest.mock import patch
from opencopilet_harness import skills as sk

home = tempfile.mkdtemp()
os.environ["HOME"] = home
os.environ.pop("GITHUB_TOKEN", None)
os.environ.pop("GH_TOKEN", None)

BLOB_A = base64.b64encode("---\nname: demo\ndescription: 演示技能\n---\n# demo\n".encode("utf-8")).decode()
BLOB_B = base64.b64encode(b"print('hi')\n").decode()

def make_tar(name_prefix, files):
    import tarfile, io
    buf = io.BytesIO()
    tf = tarfile.open(fileobj=buf, mode="w:gz")
    for rel, content in files.items():
        data = content if isinstance(content, bytes) else content.encode("utf-8")
        ti = tarfile.TarInfo(name_prefix + rel)
        ti.size = len(data)
        tf.addfile(ti, io.BytesIO(data))
    tf.close()
    return buf.getvalue()

TAR = make_tar("skills-main/", {
    "skills/demo/SKILL.md": "---\nname: demo\ndescription: 演示技能\n---\n# demo\n",
    "skills/demo/scripts/run.py": "print('hi')\n",
    "skills/demo/big.bin": b"x" * (5 * 1024 * 1024),
    "skills/other/SKILL.md": "---\nname: other\ndescription: 别的\n---\n",
    "README.md": "repo readme\n",
})

def fake_http(url, token=None):
    if url.endswith("/api/search?q=demo"):
        raise ValueError("skills.sh 不可用")  # 回退 GitHub
    if url.endswith("/api/search?q=demo-sh"):
        return {"skills": [{"id": "acme/skills/demo", "source": "acme/skills", "skillId": "demo", "name": "demo", "installs": 42}]}
    if "search/code" in url:
        return {"items": [{"repository": {"full_name": "acme/skills"}, "path": "skills/demo/SKILL.md"}]}
    if "search/repositories" in url:
        return {"items": [{"full_name": "acme/skills", "description": "示例仓库", "stargazers_count": 7}]}
    raise AssertionError(f"unexpected url {url}")

def fake_tar(owner, repo_name, branch):
    if owner == "acme" and repo_name == "skills":
        return TAR
    raise AssertionError(f"unexpected tarball {owner}/{repo_name}@{branch}")

# 1. 搜索：skills.sh 失败回退 GitHub 仓库搜索
with patch.object(sk, "_http_json", side_effect=fake_http):
    res = sk.search("demo")
assert res["source"] == "github", res
assert res["items"][0]["repo"] == "acme/skills", res
assert res["items"][0]["description"] == "示例仓库", res
print("PASS 1: search 回退 GitHub 仓库搜索")

# 1b. skills.sh 响应解析（字段 source + skillId）
with patch.object(sk, "_http_json", side_effect=fake_http):
    r = sk.search("demo-sh")
assert r["source"] == "skills.sh" and r["items"][0]["repo"] == "acme/skills" and r["items"][0]["name"] == "demo", r
print("PASS 1b: skills.sh 响应解析（source/skillId）")

# 2. 安装：tar.gz 目录匹配、只提取目标目录、超大文件跳过、来源记录
with patch.object(sk, "_http_json", side_effect=fake_http), patch.object(sk, "_download_tarball", side_effect=fake_tar):
    r = sk.install("acme/skills", "demo")
assert r["ok"] is True, r
target = os.path.join(home, ".agents", "skills", "demo")
assert open(os.path.join(target, "SKILL.md")).read().startswith("---")
assert os.path.exists(os.path.join(target, "scripts", "run.py"))
assert not os.path.exists(os.path.join(target, "big.bin")), "超大文件应跳过"
assert not os.path.exists(os.path.join(target, "README.md")), "目录外包不应下载"
assert not os.path.exists(os.path.join(target, "other")), "其他技能目录不应下载"
rec = json.load(open(os.path.join(home, ".config", "opencopilet", "skills-installed.json")))
assert rec["demo"]["repo"] == "acme/skills", rec
print("PASS 2: 安装 tar.gz 目录匹配/大小跳过/来源记录")

# 3. 重名拒绝 / 非法名拒绝
with patch.object(sk, "_http_json", side_effect=fake_http), patch.object(sk, "_download_tarball", side_effect=fake_tar):
    assert sk.install("acme/skills", "demo")["ok"] is False
assert sk.install("acme/skills", "../evil")["ok"] is False
print("PASS 3: 重名与非法名拒绝")

# 4. 列表与卸载
inst = sk.list_installed()
assert inst == [{"name": "demo", "description": "演示技能", "source": "market", "repo": "acme/skills"}], inst
u = sk.uninstall("demo")
assert u["ok"] is True and not os.path.exists(target)
assert sk.list_installed() == []
print("PASS 4: list 来源标签与 uninstall")

# 5. 管理动作 skill.list
from opencopilet_harness.__main__ import _handle_manage
from opencopilet_harness.protocol import decode_line
req = decode_line(json.dumps({"type": "request", "id": "m1", "action": "skill.list", "payload": {}}))
out = json.loads(_handle_manage(req, None))
assert out["ok"] is True and out["data"] == [], out
print("PASS 5: 管理动作 skill.list")
print("ALL SKILL TESTS PASSED")
