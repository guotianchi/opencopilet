import os
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, "src")

from opencopilet_harness import agent_factory as af


class MemoryFileTests(unittest.TestCase):
    """task 1：记忆文件路径与初始化（临时 HOME 隔离，避免污染真实 ~）。"""

    def setUp(self):
        self._home = tempfile.mkdtemp(prefix="opencopilet-mem-")
        self._patch = patch.object(
            af.os.path, "expanduser", side_effect=lambda p: p.replace("~", self._home)
        )
        self._patch.start()
        self.addCleanup(self._patch.stop)

    def test_first_call_creates_template(self):
        path = af._ensure_memory_file()
        self.assertTrue(os.path.exists(path))
        with open(path, encoding="utf-8") as f:
            content = f.read()
        self.assertEqual(content, af._MEMORY_TEMPLATE)
        self.assertIn("用户偏好", content)
        self.assertIn("环境与约定", content)
        self.assertIn("长期事实", content)

    def test_existing_file_not_overwritten(self):
        # 先创建模板
        path = af._ensure_memory_file()
        # 模拟 agent 之后写入的偏好
        with open(path, "w", encoding="utf-8") as f:
            f.write("# 用户偏好\n- 我叫小明\n")
        # 再次调用不应覆盖
        again = af._ensure_memory_file()
        self.assertEqual(path, again)
        with open(path, encoding="utf-8") as f:
            self.assertIn("我叫小明", f.read())

    def test_path_is_absolute(self):
        path = af._memory_path()
        self.assertTrue(os.path.isabs(path))
        self.assertTrue(path.endswith(".config/opencopilet/memory/AGENTS.md"))


class BuildAgentMemoryTests(unittest.TestCase):
    """task 2：build_agent 把 memory=[绝对路径] 传给 create_deep_agent。"""

    def setUp(self):
        self._home = tempfile.mkdtemp(prefix="opencopilet-mem-")
        self._expand = patch.object(
            af.os.path, "expanduser", side_effect=lambda p: p.replace("~", self._home)
        )
        self._expand.start()
        self.addCleanup(self._expand.stop)

    def test_create_deep_agent_receives_memory_absolute_path(self):
        from opencopilet_harness.protocol import ChatRequest, ModelSpec

        req = ChatRequest(
            id="r1",
            model=ModelSpec(name="m", base_url="http://x", api_key="k"),
            workspace_root=self._home,
        )
        captured = {}

        def fake_create(**kwargs):
            captured.update(kwargs)
            # 返回一个最少可用对象，stream 不被调用
            class _A:
                pass
            return _A()

        import deepagents
        with patch.object(deepagents, "create_deep_agent", side_effect=fake_create), \
             patch.object(af, "_build_mcp_tools", return_value=([], [])):
            af.build_agent(req)
        self.assertEqual(captured["memory"], [self._home + "/.config/opencopilet/memory/AGENTS.md"])


class MemoryInjectTests(unittest.TestCase):
    """task 3：MemoryMiddleware 把记忆读入 memory_contents 并注入 system prompt。"""

    def test_middleware_loads_and_injects(self):
        from deepagents.middleware.memory import MemoryMiddleware

        # 用一个能 download_files 的最小后端替身，返回固定内容
        class FakeBackend:
            def download_files(self, paths):
                return [type("R", (), {
                    "error": None,
                    "content": "# 用户偏好\n- 我叫小明\n".encode("utf-8"),
                })() for _ in paths]

            async def adownload_files(self, paths):
                return self.download_files(paths)

        mw = MemoryMiddleware(backend=FakeBackend(), sources=["/x/AGENTS.md"])
        state = mw.before_agent(state={}, runtime=None, config={})
        self.assertIn("memory_contents", state)
        self.assertEqual(state["memory_contents"]["/x/AGENTS.md"], "# 用户偏好\n- 我叫小明\n")
        # 不依赖真实模型：验证注入格式函数
        rendered = mw._format_agent_memory(state["memory_contents"])
        self.assertIn("用户偏好", rendered)
        self.assertIn("我叫小明", rendered)


if __name__ == "__main__":
    unittest.main(verbosity=2)
