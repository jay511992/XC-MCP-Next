"""Exercise the workspace stdio service against the real CLI, not a running plugin."""

from contextlib import asynccontextmanager
from datetime import timedelta
import asyncio
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock
import zipfile

from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client

ROOT = Path(__file__).resolve().parents[1]
ADAPTER = Path(os.environ.get("XCIDE_WORKSPACE_ADAPTER", ROOT / "bridge/workspace_cli_mcp.py")).resolve()
spec = importlib.util.spec_from_file_location("workspace_cli_mcp", ADAPTER)
adapter = importlib.util.module_from_spec(spec)
spec.loader.exec_module(adapter)


class WorkspaceTests(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="ws-mcp-test-")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.project = self.root / "中文 工程" / "Demo.xcproj"
        self.project.parent.mkdir()
        self.project.write_text('<project name="Demo"><vc config="Debug" platform="x64"/>'
                                '<codeExpand/></project>', encoding="utf-8")
        self.source = self.project.parent / "--助手.xc"
        self.source.write_text("函数 工作区探针()\n", encoding="utf-8")

    @asynccontextmanager
    async def client(self, *, with_ide=False, instance=None):
        env = dict(os.environ)
        env.pop("XCIDE_CLI_PROJECT", None)
        env["CLI_ANYTHING_XCIDE_HOME"] = str(self.root / "must-not-use-global-session")
        for key in ("XC_MCP_INSTANCE", "XC_MCP_URL", "XC_MCP_PROJECT"):
            env.pop(key, None)
        env["XC_MCP_INSTANCE_DIR"] = str(self.root / "instances")
        if instance is not None:
            env["XC_MCP_INSTANCE"] = instance
        args = ["-I", "-B", "-X", "utf8", str(ADAPTER)]
        if with_ide:
            args.append("--with-ide")
        params = StdioServerParameters(command=sys.executable, args=args,
                                       env=env, cwd=self.root)
        async with stdio_client(params) as streams, ClientSession(*streams) as client:
            initialized = await client.initialize()
            self.assertEqual(initialized.serverInfo.name, "xcide-workspace-cli")
            yield client

    async def test_missing_live_ide_keeps_workspace_tools(self):
        async with self.client(with_ide=True) as client:
            tools = (await client.list_tools()).tools
            self.assertTrue(tools)
            self.assertTrue(all(tool.name.startswith("xcide_") for tool in tools))
            await self.call(client, "project_open", project_file=str(self.project))
            self.assertEqual((await self.call(client, "project_sources_list"))["registered_count"], 0)

    async def call(self, client, tool_name, **arguments):
        response = await client.call_tool("xcide_" + tool_name, arguments, read_timeout_seconds=timedelta(minutes=4))
        self.assertFalse(response.isError, response.content)
        return json.loads(response.content[0].text)

    async def test_catalog_and_parameter_routing(self):
        async with self.client() as client:
            tools = (await client.list_tools()).tools
            schemas = {tool.name: tool.inputSchema for tool in tools}
            self.assertEqual(len(tools), len(schemas))
            self.assertNotIn("xcide_repl", schemas)
            for name in ("project_new", "project_config_set", "project_debug_bookmark_add", "resource_show",
                         "interface_nodes", "module_dependencies", "reference_search", "archive_export",
                         "theme_info", "preview_capture", "build", "runtime_test", "session_history"):
                self.assertIn("xcide_" + name, schemas)
            self.assertIn("instance", schemas["xcide_ide_call"]["required"])
            self.assertEqual(schemas["xcide_runtime_run"]["properties"]["arguments"]["items"], {"type": "string"})
            self.assertEqual(schemas["xcide_build"]["properties"]["timeout"]["minimum"], 30)
            plan = await self.call(client, "ide_call", instance=str(self.root / "not-started"),
                                   tool="xc_get_project", dry_run=True)
            self.assertEqual((plan["tool"], plan["dry_run"]), ("xc_get_project", True))
            plan = await self.call(client, "build", workspace_project=str(self.project), timeout=30.0,
                                   diagnostics=True, dry_run=True)
            self.assertTrue(plan["dry_run"] and plan["diagnostics"])
            args = ["--help", "中文 空格", '含"引号"']
            run = await self.call(client, "runtime_run", exe="unused.exe", output="reports", arguments=args, dry_run=True)
            self.assertEqual(run["arguments"], args)
            for name, invalid in [("editor_read", {}), ("build", {"typo": True}), ("build", {"timeout": 1}),
                                  ("build", {"dry_run": "false"}), ("not_a_tool", {})]:
                with self.subTest(name=name, invalid=invalid):
                    self.assertTrue((await client.call_tool("xcide_" + name, invalid)).isError)

    async def test_project_roundtrip_and_session_isolation(self):
        async with self.client() as client, self.client() as neighbour:
            await self.call(client, "project_open", project_file=str(self.project))
            original = self.project.read_bytes()
            payload = await self.call(client, "project_sources_add", source_path=self.source.name, dry_run=True)
            self.assertTrue(payload["dry_run"])
            self.assertEqual(self.project.read_bytes(), original)
            self.assertTrue((await self.call(client, "project_sources_add", source_path=self.source.name))["added"])
            self.assertEqual((await self.call(client, "project_sources_list"))["registered_count"], 1)
            self.assertIn("工作区探针", (await self.call(client, "editor_read", path=self.source.name))["content"])
            outside = self.root / "outside.xc"
            outside.write_text("untouched", encoding="utf-8")
            fixture_ide = self.root / "offline-ide"
            fixture_ide.mkdir()
            (fixture_ide / "炫彩IDE.exe").touch()
            refused = await client.call_tool("xcide_editor_read", {"path": str(outside), "workspace_ide": str(fixture_ide)})
            self.assertTrue(refused.isError)
            self.assertFalse(json.loads(refused.content[0].text)["ok"])
            self.assertIsNone((await self.call(neighbour, "session_status"))["project"])
            self.assertTrue((await neighbour.call_tool("xcide_project_sources_list", {})).isError)
            conflict = await client.call_tool("xcide_project_sources_remove", {
                "workspace_project": str(self.project), "target_project": str(self.root / "other.xcproj"),
                "source_path": self.source.name})
            self.assertTrue(conflict.isError)
            self.assertTrue((await self.call(client, "project_sources_remove", source_path=self.source.name))["removed"])
            self.assertTrue(self.source.is_file())
            self.assertFalse((self.root / "must-not-use-global-session").exists())

    async def test_layout_inside_archive(self):
        archive = self.project.parent / "界面包.zip"
        with zipfile.ZipFile(archive, "w") as bundle:
            bundle.writestr("布局/main.xml", '<head/><windowUI><buttonUI name="确定"/></windowUI>')
        async with self.client() as client:
            source = {"workspace_project": str(self.project), "path": archive.name}
            catalog = await self.call(client, "archive_list", **source)
            member = catalog["items"][0]["id"]
            nodes = await self.call(client, "interface_nodes", **source, member=member, tag="buttonUI", limit=1)
            node = await self.call(client, "interface_node", **source, member=member, identifier=nodes["items"][0]["id"])
            self.assertEqual(node["item"]["attributes"]["name"], "确定")
            self.assertEqual(nodes["source"]["sha256"], node["source"]["sha256"])

    async def test_project_override_never_retargets_next_relative_write(self):
        other = self.root / "B" / "Other.xcproj"
        other.parent.mkdir()
        shutil.copyfile(self.project, other)
        other_source = other.parent / self.source.name
        other_source.write_text("keep B", encoding="utf-8")
        async with self.client() as client:
            async def status(**arguments):
                return await self.call(client, "session_status", **arguments)

            self.assertEqual((await status(workspace_project=str(other)))["project"], str(other))
            self.assertIsNone((await status())["project"])
            await self.call(client, "project_open", project_file=str(self.project))
            original = await status()
            self.assertEqual((await status(workspace_project=str(other)))["project"], str(other))
            self.assertEqual(await status(), original)
            replacement = self.root / "replacement.txt"
            replacement.write_text("changed A", encoding="utf-8")
            await self.call(client, "editor_write", path=self.source.name, input_file=str(replacement))
            self.assertIn("changed A", self.source.read_text(encoding="utf-8-sig"))
            self.assertEqual(other_source.read_text(encoding="utf-8"), "keep B")
            failed = await client.call_tool("xcide_project_open", {"project_file": str(self.root / "missing.xcproj")})
            self.assertTrue(failed.isError)
            await self.call(client, "project_open", project_file=str(other), dry_run=True)
            self.assertEqual(await status(), original)
            await self.call(client, "project_open", workspace_project=str(other), project_file=str(other))
            self.assertEqual((await status())["history_count"], original["history_count"] + 1)
            self.assertEqual((await self.call(client, "session_undo", workspace_project=str(other)))["project"],
                             str(self.project))
            await self.call(client, "session_redo", dry_run=True)
            self.assertEqual((await status())["project"], str(self.project))
            self.assertEqual((await self.call(client, "session_redo"))["project"], str(other))

    async def test_worker_implicit_build_selection_and_explicit_new_copy(self):
        import anyio
        backend = adapter.load_backend()
        from cli_anything.xcide.core.session import Session

        tools = {tool.spec.name: tool for tool in map(adapter.WorkspaceTool, adapter.leaves(backend.cli))}
        original = self.root / "connection.json"
        connection = Session(original)
        connection.select(project=self.project)
        connection.save()
        initial = original.read_bytes()
        before = self.project
        for name in ("xcide_build", "xcide_project_new", "xcide_example_copy"):
            target = self.root / (name + ".xcproj")

            async def worker(*args, input, **kwargs):
                argv = json.loads(input)
                staged = Session(argv[argv.index("--session-file") + 1])
                self.assertNotEqual(staged.path, original)
                self.assertEqual(staged.project, str(before))
                staged.select(project=target, action="build.target" if name == "xcide_build" else name)
                staged.save()
                return subprocess.CompletedProcess([], 0, json.dumps({"ok": True, "project_file": str(target)}).encode(), b"")

            with self.subTest(name=name), mock.patch.object(anyio, "run_process", worker):
                _, failed = await adapter.workspace_call(tools[name], {}, original, [], {})
                self.assertFalse(failed)
                if name == "xcide_build":
                    self.assertEqual(original.read_bytes(), initial)
                else:
                    connection = Session(original)
                    self.assertEqual(connection.project, str(target))
                    self.assertEqual(connection.undo()["project"], str(before))
                    before = target

    @unittest.skipUnless(os.environ.get("XCIDE_WORKSPACE_LIVE") == "1", "opt-in: real Windows IDE/compiler/UI test")
    async def test_live_plugin_binding(self):
        adapter.load_backend()
        from cli_anything.xcide.core import build, project as projects
        from cli_anything.xcide.utils.win_desktop import PrivateDesktop
        from cli_anything.xcide.utils.win_debug import BackgroundProcess

        spec = importlib.util.spec_from_file_location("bundle_instances", ADAPTER.parent / "instances.py")
        instances = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(instances)
        plugin = Path(os.environ.get("XCIDE_WORKSPACE_PLUGIN", ROOT / "out/native-dll/plug_xcmcp.dll"))
        self.assertTrue(plugin.is_file(), "Build plug_xcmcp.dll first")
        installation = projects.resolve_ide_root(None)
        async with self.client() as client:
            a = await self.call(client, "project_new", directory=str(self.root), name="Live A")
            b = await self.call(client, "project_new", directory=str(self.root), name="Live B")

        @asynccontextmanager
        async def private_plugin(project_file):
            base, executable, data = build._isolated_ide(installation, Path(project_file))
            desktop, process = None, None
            try:
                shutil.copyfile(plugin, data / "plug/plug_xcmcp.dll")
                desktop = PrivateDesktop()
                env = dict(os.environ, XC_MCP_PORT="0", XC_MCP_INSTANCE_DIR=str(self.root / "instances"),
                           LOCALAPPDATA=str(self.root / "local"))
                process = BackgroundProcess([str(executable)], base, env, desktop.name)
                deadline = time.monotonic() + 35
                while time.monotonic() < deadline:
                    self.assertIsNone(process.poll(), "Private IDE exited before readiness")
                    found = instances.discover(env["XC_MCP_INSTANCE_DIR"], pid=process.pid,
                                               project=project_file, timeout=.5)
                    if found:
                        break
                    await asyncio.sleep(.2)
                else:
                    self.fail("Private IDE did not publish a matching instance")

                async def close():
                    await asyncio.to_thread(build._close_ide, process.pid, executable, desktop.handle, 15)
                    # This IDE also returns 1 after WM_CLOSE with no plugins loaded.
                    self.assertIn(process.poll(), (0, 1), "Private IDE did not exit normally")
                    log = (data / "plug/xc_mcp_next.log").read_text(encoding="utf-8-sig")
                    self.assertTrue("OnPlugExit" in log or "OnExitPlug" in log, log)

                yield found[0], process, close
                if process.poll() is None:
                    await close()
            finally:
                # Kill-on-close covers only this test-created process tree on failure.
                if process:
                    process.close()
                if desktop:
                    desktop.close()
                build._remove_isolated_ide(base)

        async with private_plugin(a["project_file"]) as (target_a, proc_a, close_a), \
                private_plugin(b["project_file"]) as (target_b, proc_b, close_b):
            for selector in (None, "nonexistent-instance"):
                async with self.client(with_ide=True, instance=selector) as client:
                    names = {tool.name for tool in (await client.list_tools()).tools}
                    self.assertIn("xcide_build", names)
                    self.assertNotIn("xc_status", names)
            async with self.client(with_ide=True, instance=target_a.instance_id) as client:
                names = {tool.name for tool in (await client.list_tools()).tools}
                self.assertEqual(len([name for name in names if name.startswith("xc_")]), 30)
                self.assertIn("xcide_build", names)
                status = await client.call_tool("xc_status", {})
                self.assertFalse(status.isError, status.content)
                self.assertEqual(json.loads(status.content[0].text)["pid"], proc_a.pid)
                await close_a()
                self.assertTrue((await client.call_tool("xc_status", {})).isError)
                self.assertIsNone(proc_b.poll())
                await self.call(client, "project_open", project_file=b["project_file"])
            async with self.client(with_ide=True, instance=target_b.instance_id) as client:
                status = await client.call_tool("xc_status", {})
                self.assertFalse(status.isError, status.content)
                self.assertEqual(json.loads(status.content[0].text)["pid"], proc_b.pid)

    @unittest.skipUnless(os.environ.get("XCIDE_WORKSPACE_LIVE") == "1", "opt-in: real Windows IDE/compiler/UI test")
    async def test_private_ide_session(self):
        async with self.client() as client:
            await self.call(client, "project_new", directory=str(self.root), name="MCP Session",
                            configuration="调试版", platform="x64")
            directory = str(self.root / "private-session")
            try:
                started = await self.call(client, "ide_start", directory=directory, timeout=90, idle_timeout=120)
                self.assertEqual(started["status"], "running")
                result = await self.call(client, "ide_call", instance=directory, tool="xc_get_project")
                self.assertIn("MCP Session", json.dumps(result, ensure_ascii=False))
            finally:
                if (Path(directory) / "instance.json").is_file():
                    stopped = await self.call(client, "ide_stop", instance=directory)
                    self.assertEqual(stopped["status"], "stopped")
                    self.assertFalse(stopped.get("cleanup_error"))

    @unittest.skipUnless(os.environ.get("XCIDE_WORKSPACE_LIVE") == "1", "opt-in: real Windows IDE/compiler/UI test")
    async def test_private_build_and_counter(self):
        package = Path(adapter.load_backend().__file__).parent
        examples = package / "examples"
        async with self.client() as client:
            new = await self.call(client, "project_new", directory=str(self.root), name="MCP Counter",
                                  configuration="调试版", platform="x64")
            project = Path(new["project_file"])
            await self.call(client, "module_add", module_file="module_xcgui_class.h", with_dependencies=True)
            await self.call(client, "editor_write", path="main.xc", input_file=str(examples / "automation_counter.xc"))
            shutil.copyfile(package / "native/automation_bridge.h", project.parent / "automation_bridge.h")
            built = await self.call(client, "build", diagnostics=True, timeout=90)
            self.assertTrue(built["compiler"]["compiled"])
            self.assertEqual(built["compiler"]["errorCount"], 0)
            self.assertEqual(built["exe"]["architecture"], "AMD64")
            self.assertFalse(built["automation"]["foreground_input"])
            ran = await self.call(client, "runtime_test", scenario=str(examples / "automation_counter.json"),
                                  exe=built["exe"]["path"], output=str(self.root / "reports"), timeout=40)
            self.assertEqual(ran["exit_code"], 0)
            self.assertFalse(ran["terminated"])
            self.assertIn("COUNT=, 1", ran["debug_output"])
            self.assertIn("TEXT=, 中文Automation", ran["debug_output"])
            screenshots = [step["screenshot"] for step in ran["steps"] if "screenshot" in step]
            self.assertEqual(len(screenshots), 2)
            self.assertTrue(all(frame["nonblank"] for frame in screenshots))
            broken = self.root / "broken.xc"
            broken.write_text("函数 整型 入口函数_窗口()\n\t不存在的函数()\n\t返回 0\n", encoding="utf-8")
            await self.call(client, "editor_write", path="main.xc", input_file=str(broken))
            failure = await client.call_tool("xcide_build", {"diagnostics": True, "timeout": 90},
                                             read_timeout_seconds=timedelta(minutes=4))
            self.assertTrue(failure.isError)
            errors = json.loads(failure.content[0].text)
            self.assertGreater(errors["compiler"]["errorCount"], 0)
            self.assertIsNone(errors["exe"])
            self.assertTrue(any(item.get("line") == 2 and "不存在的函数" in item["message"]
                                for item in errors["diagnostics"]))

    def test_cli_error_channels(self):
        for stdout, stderr, code in [(b'{"ok":false,"diagnostics":[42]}', b'warning', 1),
                                     (b'', b'{"ok":false,"error":"disk"}', 1), (b'not json', b'', 0)]:
            with self.subTest(stdout=stdout, stderr=stderr):
                result, failed = adapter.cli_result(subprocess.CompletedProcess([], code, stdout, stderr))
                self.assertTrue(failed)
                self.assertFalse(result["ok"])
                if stdout.startswith(b"{"):
                    self.assertEqual(result["diagnostics"], [42])
                    self.assertEqual(result["cli_stderr"], "warning")


if __name__ == "__main__":
    unittest.main()
