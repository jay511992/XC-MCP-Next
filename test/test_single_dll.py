"""Real single-DLL acceptance, using isolated IDE copies on a private desktop."""

from contextlib import asynccontextmanager
import asyncio
import ctypes
from ctypes import wintypes
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import time
import unittest
import uuid

import httpx
from mcp import ClientSession
from mcp.client.streamable_http import streamable_http_client

ROOT = Path(__file__).resolve().parents[1]
os.environ["XCIDE_WORKSPACE_LIVE"] = "1"
sys.path.insert(0, str(ROOT / "test"))
from test_workspace_cli_mcp import WorkspaceTests, adapter
adapter.load_backend()
from cli_anything.xcide.core import build, project as projects
from cli_anything.xcide.utils.win_desktop import PrivateDesktop
from cli_anything.xcide.utils.win_debug import BackgroundProcess

spec = importlib.util.spec_from_file_location("dll_instances", ROOT / "bridge/instances.py")
instances = importlib.util.module_from_spec(spec)
spec.loader.exec_module(instances)


class NamedSession:
    def __init__(self, client, name):
        self.client, self.name = client, name

    async def call_tool(self, name, arguments=None, **kwargs):
        args = dict(arguments or {})
        if name.startswith("xcide_"):
            args.setdefault("workspace_session", self.name)
        return await self.client.call_tool(name, args, **kwargs)

    async def list_tools(self):
        return await self.client.list_tools()


class SingleDLLTests(unittest.IsolatedAsyncioTestCase):
    expected_backend = "native C++"

    @classmethod
    def prepare_host_project(cls, directory):
        project = directory / "Host.xcproj"
        project.write_text('<project name="Host"><vc config="Debug" platform="x64"/><codeExpand/></project>', encoding="utf-8")
        return project

    @classmethod
    def setUpClass(cls):
        cls.plugin = Path(os.environ.get("XCIDE_SINGLE_DLL", ROOT / "out/single-dll/plug_xcmcp.dll")).resolve()
        if not cls.plugin.is_file():
            raise RuntimeError("Run pwsh -File dll/build.ps1 first")
        cls.temp = tempfile.TemporaryDirectory(prefix="xc-single-dll-验收 ")
        cls.addClassCleanup(cls.temp.cleanup)
        cls.fixture = Path(cls.temp.name)
        cls.local = cls.fixture / ("local 用户缓存目录 加长路径验证 " + "long-cache-path-" * 3)
        cls.host_project = cls.prepare_host_project(cls.fixture)
        cls.base, cls.executable, data = build._isolated_ide(projects.resolve_ide_root(None), cls.host_project)
        cls.addClassCleanup(build._remove_isolated_ide, cls.base)
        shutil.copyfile(cls.plugin, data / "plug/plug_xcmcp.dll")
        cls.desktop = PrivateDesktop()
        cls.addClassCleanup(cls.desktop.close)
        cls.env = dict(os.environ, LOCALAPPDATA=str(cls.local),
                       XC_MCP_PORT="0", XC_MCP_INSTANCE_DIR=str(cls.fixture / "registry"),
                       XCIDE_CLI_ROOT=str(cls.fixture / "missing-cli-checkout"),
                       XCIDE_CLI_PROJECT=str(cls.fixture / "missing-project.xcproj"),
                       XC_IDE_ROOT=str(cls.fixture / "missing-installation"),
                       PYTHONHOME=str(cls.fixture / "missing-python"), PYTHONPATH=str(cls.fixture / "missing-packages"),
                       PATH=str(Path(os.environ["SystemRoot"]) / "System32"))
        cls.process = BackgroundProcess([str(cls.executable)], cls.base, cls.env, cls.desktop.name)
        cls.addClassCleanup(cls.process.close)
        deadline = time.monotonic() + 40
        while time.monotonic() < deadline:
            if cls.process.poll() is not None:
                raise RuntimeError("Test IDE exited before publishing instance")
            found = instances.discover(cls.env["XC_MCP_INSTANCE_DIR"], pid=cls.process.pid,
                                       project=str(cls.host_project), timeout=.5)
            if found:
                cls.target = found[0]
                break
            time.sleep(.2)
        else:
            raise RuntimeError("Single-DLL IDE readiness timed out")

    @classmethod
    def tearDownClass(cls):
        # Close the verified main window only. Sending WM_CLOSE to every
        # compiler/floating window can destroy IDE-owned panes out of order.
        user, _ = build._windows_api()
        visible = build._ide_windows(cls.process.pid, cls.executable, cls.desktop.handle)
        window = cls.target.health()["hwnd"]
        owner = wintypes.DWORD()
        user.GetWindowThreadProcessId(window, ctypes.byref(owner))
        if window not in visible or owner.value != cls.process.pid:
            raise AssertionError(f"Test IDE main-window identity changed: hwnd={window}, pid={owner.value}, visible={visible}")
        if not user.PostMessageW(window, 0x0010, 0, 0):
            raise ctypes.WinError(ctypes.get_last_error())
        deadline = time.monotonic() + 15
        while cls.process.poll() is None and time.monotonic() < deadline:
            time.sleep(.2)
        if cls.process.poll() not in (0, 1):
            raise AssertionError("Test IDE did not exit normally")
        log = (cls.base / "data/plug/xc_mcp_next.log").read_text(encoding="utf-8-sig")
        if not any(line.rstrip().endswith(("OnPlugExit", "OnExitPlug")) for line in log.splitlines()):
            raise AssertionError("Plugin exit callback did not complete")

    setUp = WorkspaceTests.setUp
    call = WorkspaceTests.call
    test_catalog_and_parameter_routing = WorkspaceTests.test_catalog_and_parameter_routing
    test_project_roundtrip_and_session_isolation = WorkspaceTests.test_project_roundtrip_and_session_isolation
    test_layout_inside_archive = WorkspaceTests.test_layout_inside_archive
    test_private_build_and_counter = WorkspaceTests.test_private_build_and_counter
    test_private_ide_session = WorkspaceTests.test_private_ide_session

    @asynccontextmanager
    async def client(self, *, session_name=None):
        headers = {"X-XC-Instance": self.target.instance_id}
        async with httpx.AsyncClient(headers=headers, timeout=240, trust_env=False) as http:
            async with streamable_http_client(self.target.url, http_client=http) as streams:
                async with ClientSession(streams[0], streams[1]) as client:
                    init = await client.initialize()
                    self.assertEqual(init.serverInfo.name, "xcide-mcp")
                    self.assertIn("workspace_session", init.instructions)
                    yield NamedSession(client, session_name or uuid.uuid4().hex)

    async def test_all_tools_and_default_project(self):
        self.assertFalse((self.local / "xc-mcp/runtime").exists())
        async with self.client(session_name="default") as client:
            names = {tool.name for tool in (await client.list_tools()).tools}
            self.assertEqual(len(names), 92)
            self.assertEqual(len([name for name in names if name.startswith("xcide_")]), 62)
            status = await client.call_tool("xc_status", {})
            self.assertFalse(status.isError)
            self.assertEqual(json.loads(status.content[0].text)["toolCount"], 92)
            self.assertFalse((self.local / "xc-mcp/runtime").exists())
            sources = await self.call(client, "project_sources_list")
            self.assertEqual(sources["registered_count"], 0)
            self.assertEqual(Path(sources["project_file"]), self.host_project)
            selected = await self.call(client, "session_status")
            self.assertIsNone(selected["project"])
            self.assertEqual((await self.call(client, "session_history"))["entries"], [])
            self.assertFalse((self.local / "xc-mcp/runtime").exists())
            self.assertEqual(json.loads(status.content[0].text)["workspaceBackend"], self.expected_backend)

    async def test_named_session_reconnect_and_validation(self):
        name = uuid.uuid4().hex
        async with self.client(session_name=name) as client:
            await self.call(client, "project_open", project_file=str(self.project))
            for invalid in ("../escape", "含中文", "a" * 65):
                rejected = await client.call_tool("xcide_session_status", {"workspace_session": invalid})
                self.assertTrue(rejected.isError, rejected.content)
        async with self.client(session_name=name) as client:
            self.assertEqual(Path((await self.call(client, "session_status"))["project"]), self.project)
            self.assertEqual((await self.call(client, "project_sources_list"))["registered_count"], 0)


if __name__ == "__main__":
    unittest.main(defaultTest="SingleDLLTests")
