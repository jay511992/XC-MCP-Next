"""Exercise every advertised DLL tool on a real isolated IDE; retain evidence."""

from contextlib import asynccontextmanager
from datetime import datetime, timedelta
import argparse
import asyncio
import ctypes
from ctypes import wintypes
import hashlib
import httpx
import json
import os
from pathlib import Path
import shutil
import sys
import time
import unittest
import xml.etree.ElementTree as ET
from zipfile import ZipFile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "test"))
from test_single_dll import SingleDLLTests, adapter, build, projects
from test_native_workspace import NativeWorkspaceCases, ProcessAudit


def write_json(path, value):
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


class EvidenceClient:
    def __init__(self, owner, client):
        self.owner, self.client = owner, client

    async def list_tools(self):
        result = await self.client.list_tools()
        self.owner.__class__.catalog = {t.name: t.model_dump(exclude_none=True) for t in result.tools}
        write_json(self.owner.report_root / "catalog.json", list(self.owner.catalog.values()))
        return result

    async def call_tool(self, name, arguments=None, **kwargs):
        started = time.monotonic()
        entry = {"case": self.owner._testMethodName, "tool": name, "arguments": arguments or {},
                 "success": False, "dry_run": bool((arguments or {}).get("dry_run"))}
        try:
            result = await self.client.call_tool(name, arguments, **kwargs)
            entry["response"] = result.model_dump(exclude_none=True)
            try:
                payload = json.loads(result.content[0].text)
            except (ValueError, AttributeError, IndexError):
                payload = {}
            entry["success"] = not result.isError and payload.get("ok") is not False
            entry["dry_run"] = bool(entry["arguments"].get("dry_run"))
            return result
        except BaseException as exc:
            entry.update(success=False, transport_error=str(exc))
            raise
        finally:
            entry["elapsed_seconds"] = round(time.monotonic() - started, 3)
            self.owner.records.append(entry)
            write_json(self.owner.report_root / "calls" / f"{len(self.owner.records):04d}-{name}.json", entry)


class FunctionalTests(NativeWorkspaceCases, SingleDLLTests):
    records = []
    catalog = {}

    @classmethod
    def setUpClass(cls):
        super().setUpClass()
        cls.process_audit = ProcessAudit(cls.process.pid)

    @classmethod
    def prepare_host_project(cls, directory):
        result = projects.create_project(directory, "HostNative", configuration="调试版", platform="x64")
        project = Path(result["project_file"])
        # Native importFile resolves an existing IDE project-tree directory.
        # Create the batch directory before the host scans its project tree.
        (project.parent / "bulk").mkdir()
        return project

    def setUp(self):
        # Keep projects, compiler diagnostics, runtime reports and screenshots.
        methods = unittest.TestLoader().getTestCaseNames(type(self))
        self.root = self.report_root / "cases" / f"{methods.index(self._testMethodName):02d}"
        self.root.mkdir(parents=True)
        write_json(self.root / "case.json", {"name": self._testMethodName})
        self.project = self.root / "中文 工程/Demo.xcproj"
        self.project.parent.mkdir()
        self.project.write_text('<project name="Demo"><vc config="Debug" platform="x64"/><codeExpand/></project>', encoding="utf-8")
        self.source = self.project.parent / "--助手.xc"
        self.source.write_text("函数 工作区探针()\n", encoding="utf-8")

    @classmethod
    def tearDownClass(cls):
        user, _ = build._windows_api()
        user.GetClassNameW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
        windows = []
        for hwnd in build._ide_windows(cls.process.pid, cls.executable, cls.desktop.handle):
            name, title = ctypes.create_unicode_buffer(256), ctypes.create_unicode_buffer(512)
            user.GetClassNameW(hwnd, name, len(name))
            user.GetWindowTextW(hwnd, title, len(title))
            windows.append({"hwnd": hwnd, "class": name.value, "title": title.value})
        write_json(cls.report_root / "before-shutdown.json", {"identity": cls.target.info, "windows": windows})
        try:
            super().tearDownClass()
        except BaseException:
            # Retain shutdown diagnostics before the fixture's Job cleanup.
            try:
                response = httpx.post(cls.target.url, timeout=4, trust_env=False,
                    headers={"X-XC-Instance": cls.target.instance_id},
                    json={"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                          "params": {"name": "xc_get_dialogs", "arguments": {}}})
                write_json(cls.report_root / "shutdown-dialogs.json", response.json())
            except Exception as exc:
                write_json(cls.report_root / "shutdown-dialogs.json", {"error": str(exc)})
            raise
        finally:
            audit = cls.process_audit.finish()
            write_json(cls.report_root / "native-process-audit.json", audit)
            if audit["status"] != "passed":
                raise AssertionError(f"Native process audit failed: {audit}")
            log = cls.base / "data/plug/xc_mcp_next.log"
            if log.exists():
                shutil.copyfile(log, cls.report_root / "ide.log")

    @asynccontextmanager
    async def client(self, **kwargs):
        async with super().client(**kwargs) as client:
            yield EvidenceClient(self, client)

    async def native(self, client, tool_name, **arguments):
        result = await client.call_tool(tool_name, arguments, read_timeout_seconds=timedelta(minutes=4))
        self.assertFalse(result.isError, result.content)
        data = json.loads(result.content[0].text)
        self.assertIsNot(data.get("ok"), False, data)
        return data

    def contains(self, data, text):
        self.assertIn(text, json.dumps(data, ensure_ascii=False), data)

    async def test_all_tools_and_default_project(self):
        self.assertFalse((self.local / "xc-mcp/runtime").exists())
        async with self.client(session_name="default") as client:
            names = {tool.name for tool in (await client.list_tools()).tools}
            self.assertEqual(len(names), 92)
            self.assertEqual(sum(n.startswith("xcide_") for n in names), 62)
            status = await self.native(client, "xc_status")
            self.assertEqual(status["toolCount"], len(names))
            self.assertEqual(status["version"], "1.4.0")
            self.assertEqual(status["workspaceBackend"], self.expected_backend)
            self.assertFalse((self.local / "xc-mcp/runtime").exists())
            sources = await self.call(client, "project_sources_list")
            self.assertGreater(sources["registered_count"], 0)
            self.assertEqual(Path(sources["project_file"]), self.host_project)
            self.assertIsNone((await self.call(client, "session_status"))["project"])
            if self.expected_backend == "native Rust":
                # The release DLL must display new traffic without test hooks.
                refreshed = await self.native(client, "xc_status")
                self.assertTrue(refreshed["mcpLogPane"] and refreshed["mcpLogVisible"])
                self.assertGreater(refreshed["mcpLogLines"], status["mcpLogLines"])
                self.assertGreater(refreshed["mcpLogRows"], 0)
                self.assertEqual(refreshed["mcpLogDropped"], 0)
                window = int(self.target.health()["hwnd"])
                self.assertIn(window, build._ide_windows(self.process.pid, self.executable, self.desktop.handle))
                sys.path.insert(0, str(ROOT / "test/rust-migration"))
                try:
                    from pane_capture import capture
                finally:
                    sys.path.pop(0)
                capture(window, self.report_root / "pane.png")
            self.assertEqual((await self.call(client, "session_history"))["entries"], [])
            self.assertFalse((self.local / "xc-mcp/runtime").exists())

    async def test_catalog_native_libraries(self):
        async with self.client() as client:
            self.contains(await self.call(client, "status"), "xcide")
            templates = await self.call(client, "project_template_list", query="空白", limit=10)
            self.assertGreater(templates["count"], 0)
            refs = await self.call(client, "reference_sources")
            self.contains(refs, "snippets")
            snippets = await self.call(client, "reference_search", kind="snippets", query="如果", limit=3)
            item = snippets["items"][0]
            self.contains(await self.call(client, "reference_show", kind="snippets", identifier=item["id"]), "如果")
            themes = await self.call(client, "theme_list", limit=5)
            theme = themes["themes"][0]
            self.contains(await self.call(client, "theme_info", theme_id=theme["id"]), theme["id"])
            # The minimal isolated IDE excludes the installed examples. Select
            # the real installation explicitly for read/copy of those assets.
            installation = str(projects.resolve_ide_root(None))
            examples = await self.call(client, "example_list", query="按钮", limit=5, workspace_ide=installation)
            example_id = examples["examples"][0]["id"]
            details = await self.call(client, "example_info", example_id=example_id, workspace_ide=installation)
            self.assertGreater(details["file_count"], 0)
            plan = await self.call(client, "example_copy", directory=str(self.root), name="Example", example_id=example_id, dry_run=True, workspace_ide=installation)
            self.assertTrue(plan["dry_run"])
            self.assertFalse((self.root / "Example").exists())
            copied = await self.call(client, "example_copy", directory=str(self.root), name="Example", example_id=example_id, workspace_ide=installation)
            self.assertTrue(Path(copied["project_file"]).is_file())
            ui = await self.call(client, "ui_template_list", query="关闭按钮", limit=5)
            template_id = ui["templates"][0]["id"]
            details = await self.call(client, "ui_template_info", template_id=template_id)
            copied = await self.call(client, "ui_template_copy", directory=str(self.root), name="UI Assets", template_id=template_id)
            self.assertGreater(copied["file_count"], 0)
            self.assertEqual(copied["file_count"], details["file_count"])
            self.assertTrue(Path(copied["destination"]).is_dir())

    async def test_project_metadata_and_modules(self):
        async with self.client() as client:
            created = await self.call(client, "project_new", directory=str(self.root), name="Metadata", configuration="调试版", platform="x64")
            project = Path(created["project_file"])
            self.assertTrue(project.is_file())
            info = await self.call(client, "project_info", project_file=str(project))
            self.assertEqual(info["name"], "Metadata")
            self.contains(await self.call(client, "project_list", directory=str(self.root), recursive=True), "Metadata")
            configs = await self.call(client, "project_config_list")
            self.assertEqual(configs["active_platform"], "x64")
            before = project.read_bytes()
            await self.call(client, "project_config_set", platform="x86", dry_run=True)
            self.assertEqual(project.read_bytes(), before)
            await self.call(client, "project_config_set", platform="x86")
            self.assertEqual((await self.call(client, "project_config_list"))["active_platform"], "x86")
            await self.call(client, "project_config_set", platform="x64")
            await self.call(client, "project_breakpoints_add", source_path="main.xc", line=2)
            self.assertEqual((await self.call(client, "project_breakpoints_list"))["breakpoint_count"], 1)
            await self.call(client, "project_breakpoints_remove", source_path="main.xc", line=2)
            self.assertEqual((await self.call(client, "project_breakpoints_list"))["breakpoint_count"], 0)
            await self.call(client, "project_debug_watch_add", expression="functional_watch")
            await self.call(client, "project_debug_bookmark_add", source_path="main.xc", line=2)
            debug = await self.call(client, "project_debug_list")
            self.contains(debug["watches"], "functional_watch")
            self.assertEqual(len(debug["bookmarks"]), 1)
            await self.call(client, "project_debug_watch_remove", expression="functional_watch")
            await self.call(client, "project_debug_bookmark_remove", source_path="main.xc", line=2)
            debug = await self.call(client, "project_debug_list")
            self.assertEqual((debug["watches"], debug["bookmarks"]), ([], []))
            self.contains(await self.call(client, "module_search", query="module_xcgui_class", limit=5), "module_xcgui_class.h")
            deps = await self.call(client, "module_dependencies", module_file="module_xcgui_class.h")
            self.contains(deps, "module_base.h")
            await self.call(client, "module_add", module_file="module_xcgui_class.h", with_dependencies=True)
            self.contains(await self.call(client, "module_list", project_only=True), "module_xcgui_class.h")
            await self.call(client, "module_remove", module_file="module_xcgui_class.h")
            self.assertNotIn('path="module_xcgui_class.h"', project.read_text(encoding="utf-8-sig"))
            self.assertTrue((await self.call(client, "project_doctor"))["ok"])

    async def test_resources_archives_and_validation(self):
        async with self.client() as client:
            created = await self.call(client, "project_new", directory=str(self.root), name="Resources")
            folder = Path(created["project_file"]).parent
            layout = '<head/><windowUI><buttonUI name="确定" font="@验收字体"/></windowUI>'
            resources = '<resources><type_font><font name="验收字体" size="10"/></type_font></resources>'
            (folder / "main.xml").write_text(layout, encoding="utf-8")
            (folder / "resource.res").write_text(resources, encoding="utf-8")
            with ZipFile(folder / "UI_ZIP.zip", "w") as bundle:
                bundle.writestr("布局/main.xml", layout)
                bundle.writestr("资源/resource.res", resources)
            self.assertGreater((await self.call(client, "interface_list"))["layoutCount"], 0)
            self.assertTrue((await self.call(client, "interface_check"))["ok"])
            for path, extra in (("resource.res", {}), ("UI_ZIP.zip", {"member": "资源/resource.res"})):
                listed = await self.call(client, "resource_list", path=path, kind="type_font", **extra)
                self.assertEqual(listed["total"], 1)
                self.contains(await self.call(client, "resource_show", path=path, identifier=listed["items"][0]["id"], **extra), "验收字体")
            catalog = await self.call(client, "archive_list", path="UI_ZIP.zip")
            self.assertEqual(catalog["total"], 2)
            self.contains(await self.call(client, "archive_read", path="UI_ZIP.zip", member="布局/main.xml"), "确定")
            exported = self.root / "exported.xml"
            await self.call(client, "archive_export", path="UI_ZIP.zip", member="布局/main.xml", output=str(exported))
            self.assertEqual(exported.read_text(encoding="utf-8"), layout)
            refused = await client.call_tool("xcide_archive_export", {"path": "UI_ZIP.zip", "member": "布局/main.xml", "output": str(exported)})
            self.assertTrue(refused.isError)
            (folder / "main.xml").write_text("<windowUI><buttonUI></windowUI>", encoding="utf-8")
            failure = await client.call_tool("xcide_interface_check", {})
            self.assertTrue(failure.isError)
            self.assertGreater(json.loads(failure.content[0].text)["errorCount"], 0)

    async def test_session_history_and_preview(self):
        async with self.client() as client:
            a = await self.call(client, "project_new", directory=str(self.root), name="SelectionA")
            b = await self.call(client, "project_new", directory=str(self.root), name="SelectionB")
            self.assertTrue((await self.call(client, "session_history"))["entries"])
            self.assertEqual((await self.call(client, "session_undo"))["project"], a["project_file"])
            self.assertEqual((await self.call(client, "session_redo"))["project"], b["project_file"])
            recipes = await self.call(client, "preview_recipes")
            self.contains(recipes, "executable")
            preview = await self.call(client, "preview_capture", recipe="project", root_dir=str(self.root / "preview"))
            self.assertEqual(preview["status"], "ok")
            latest = await self.call(client, "preview_latest", recipe="project", root_dir=str(self.root / "preview"))
            self.assertEqual(latest["bundle_id"], preview["bundle_id"])

    async def test_runtime_run_and_private_ide_discovery(self):
        async with self.client() as client:
            await self.call(client, "project_new", directory=str(self.root), name="RunExit", configuration="调试版", platform="x64")
            built = await self.call(client, "build", diagnostics=True, timeout=90)
            self.assertTrue(built["compiler"]["compiled"])
            self.assertEqual(built["compiler"]["errorCount"], 0)
            ran = await self.call(client, "runtime_run", exe=built["exe"]["path"], output=str(self.root / "run"), timeout=15)
            self.assertEqual(ran["exit_code"], 0)
            self.assertFalse(ran["terminated"])
            preview = await self.call(client, "preview_capture", recipe="executable", root_dir=str(self.root / "preview"))
            self.assertEqual(preview["status"], "ok")
            tools = await self.call(client, "ide_tools")
            self.contains(tools, "xc_editor_get")
            folder = self.root / "ide-instances/session"
            try:
                started = await self.call(client, "ide_start", directory=str(folder), timeout=90, idle_timeout=120)
                instances = await self.call(client, "ide_list", root=str(folder.parent))
                self.contains(instances, str(started["pid"]))
                self.contains(await self.call(client, "ide_call", instance=str(folder), tool="xc_get_project"), "RunExit")
            finally:
                if (folder / "instance.json").exists():
                    stopped = await self.call(client, "ide_stop", instance=str(folder))
                    self.assertEqual(stopped["status"], "stopped")
                    self.assertFalse(stopped.get("cleanup_error"))

    async def test_native_01_status_log_and_guards(self):
        async with self.client() as client:
            status = await self.native(client, "xc_status")
            self.assertEqual(status["pid"], self.process.pid)
            self.assertEqual(status["workspaceBackend"], self.expected_backend)
            self.assertEqual(Path((await self.native(client, "xc_get_project"))["project_file"]), self.host_project)
            parse = await self.native(client, "xc_parse_status")
            self.assertIn("parsing", parse)
            if self.expected_backend == "native Rust":
                # Only the disposable, idle test process may exercise the reset.
                self.assertIsNone(self.process.poll())
                self.assertEqual(Path(self.target.info["ideExe"]).resolve(), self.executable.resolve())
                self.assertEqual(self.executable.resolve().parent, self.base.resolve())
                self.assertEqual(Path(status["pluginDir"]).resolve(), self.base.resolve() / "data/plug")
                self.assertEqual(status["ideImage"], "ts=69DB26DC,image=597000")
                self.assertTrue(status["parseCountWritable"])
                self.assertEqual(parse["count"], 0)
            reset = await self.native(client, "xc_reset_parse_count")
            self.assertEqual(reset["after"], 0)
            if self.expected_backend == "native Rust":
                self.assertTrue(reset["wrote"])
                self.assertEqual(reset["before"], 0)
                self.assertEqual(reset["ideImage"], status["ideImage"])
                self.assertEqual((await self.native(client, "xc_parse_status"))["count"], 0)
            self.assertTrue((await self.native(client, "xc_server", action="status"))["running"])
            self.assertTrue((await self.native(client, "xc_server", action="start"))["running"])
            if self.expected_backend == "native C++":
                self.assertFalse((await self.native(client, "xc_probe_cmd", cmd_id=20))["unsafe"])
            else:
                # The same read-only getHELE used by xc_get_output. The legacy
                # unsafe flag denotes a command requiring explicit confirmation.
                for pane_id in (1001, 1012, 1101):
                    probe = await self.native(client, "xc_probe_cmd", cmd_id=6, arg0=pane_id,
                                              allow_unsafe=True, confirm="I-UNDERSTAND-THE-RISK")
                    self.assertEqual((probe["cmd_id"], probe["arg0"], probe["unsafe"]), (6, pane_id, True))
                    self.assertIsInstance(probe["rc"], int)
                    self.assertRegex(probe["dump"], r"^(?:[0-9A-F]{16} ){16}$")
                    data = bytes.fromhex(probe["dump"])
                    self.assertEqual(data[:8], (6).to_bytes(4, "little") + pane_id.to_bytes(4, "little"))
                    self.assertNotEqual(int.from_bytes(data[8:16], "little"), 0)
                    self.assertEqual(data[16:], bytes(112))
            refused = await client.call_tool("xc_probe_cmd", {"cmd_id": 1})
            self.assertFalse(json.loads(refused.content[0].text)["ok"])
            self.assertTrue(refused.isError)
            marker = "[single-dll-functional] 中文输出验收"
            await self.native(client, "xc_ide_log", text=marker)
            self.contains(await self.native(client, "xc_get_output", maxChars=16000), marker)
            dialogs = await self.native(client, "xc_get_dialogs", maxChars=16000)
            self.assertTrue(dialogs["complete"])
            self.assertEqual(dialogs["count"], 0)

    async def test_native_02_editor_files_and_symbols(self):
        folder = self.host_project.parent
        main = folder / "main.xc"
        async with self.client() as client:
            original = main.read_bytes()
            self.assertEqual((await self.native(client, "xc_read_file", path=str(main)))["rawSize"], len(original))
            self.contains(await self.native(client, "xc_editor_get"), "入口函数_窗口")
            self.assertGreater((await self.native(client, "xc_list_functions", filter="入口函数"))["count"], 0)
            self.assertEqual((await self.native(client, "xc_symbol", name="入口函数_窗口"))["lineno"], 1)
            self.assertTrue((await self.native(client, "xc_goto_function", name="入口函数_窗口"))["moved"])
            encoding = folder / "encoding.xh"
            encoding.write_bytes(b"\xef\xbb\xbf" + "//旧内容\r\n".encode("utf-8"))
            await self.native(client, "xc_editor_set", path=str(encoding), text="//新内容\n//保留编码\n")
            self.assertEqual(encoding.read_bytes(), b"\xef\xbb\xbf" + "//新内容\r\n//保留编码\r\n".encode("utf-8"))
            created = await self.native(client, "xc_new_file", name="functional_new", type="xh")
            self.assertTrue(Path(created["file"]).is_file())
            single = folder / "single.xc"
            single.write_text("//单文件导入\n", encoding="utf-8")
            self.assertEqual((await self.native(client, "xc_add_file", path=str(single), open=False))["imported"], 1)
            bulk = folder / "bulk"
            bulk.mkdir(exist_ok=True)
            for index in range(2):
                (bulk / f"part{index}.xc").write_text("//批量导入\n", encoding="utf-8")
            self.assertEqual((await self.native(client, "xc_add_dir_files", dir=str(bulk), ext="xc", open=False))["imported"], 2)
            await self.native(client, "xc_open_in_ide", path=str(main))
            before_save = await self.native(client, "xc_editor_get")
            self.contains(before_save, "入口函数_窗口")
            self.assertGreater((await self.native(client, "xc_list_projects", root=str(self.fixture)))["count"], 0)
            self.assertTrue((await self.native(client, "xc_tree_probe", action="dump"))["entries"])
            await self.native(client, "xc_save_all")
            await asyncio.sleep(.5)
            self.assertEqual((await self.native(client, "xc_editor_get"))["text"], before_save["text"])
            self.assertEqual(main.read_bytes(), original)
            # Inject one character only into this private IDE, then require the
            # real dirty buffer to reach disk. Remove it again before compiling.
            user, _ = build._windows_api()
            user.GetClassNameW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
            user.GetClassNameW.restype = ctypes.c_int
            windows = build._ide_windows(self.process.pid, self.executable, self.desktop.handle)
            main_window = None
            for window in windows:
                title = ctypes.create_unicode_buffer(256)
                user.GetClassNameW(window, title, len(title))
                if title.value == "XCGUI":
                    main_window = window
                    break
            self.assertIsNotNone(main_window)
            user.PostMessageW(main_window, 0x0102, ord("Z"), 1)
            await asyncio.sleep(.2)
            dirty = await self.native(client, "xc_editor_get")
            self.assertEqual(len(dirty["text"]), len(before_save["text"]) + 1)
            user.PostMessageW(main_window, 0x0100, 0x1B, 1)  # Dismiss autocomplete
            user.PostMessageW(main_window, 0x0101, 0x1B, 0xC0000001)
            await self.native(client, "xc_save_all")
            self.assertEqual(main.read_text(encoding="utf-8-sig"), dirty["text"])
            # Saving may move the IDE caret to the end of the current line.
            # Select the known first character explicitly before removing it.
            user.PostMessageW(main_window, 0x0100, 0x24, 1)  # Home
            user.PostMessageW(main_window, 0x0101, 0x24, 0xC0000001)
            user.PostMessageW(main_window, 0x0100, 0x2E, 1)  # Delete
            user.PostMessageW(main_window, 0x0101, 0x2E, 0xC0000001)
            user.PostMessageW(main_window, 0x0100, 0x1B, 1)
            user.PostMessageW(main_window, 0x0101, 0x1B, 0xC0000001)
            await asyncio.sleep(.2)
            self.assertEqual((await self.native(client, "xc_editor_get"))["text"], before_save["text"])
            await self.native(client, "xc_save_all")
            self.assertEqual(main.read_text(encoding="utf-8-sig"), before_save["text"])
            write_json(self.root / "save-roundtrip.json", {"before": before_save["text"],
                "saved_modified_buffer": dirty["text"], "restored_disk": main.read_text(encoding="utf-8-sig")})

    async def test_native_03_modules(self):
        async with self.client() as client:
            self.contains(await self.native(client, "xc_module_info", name="module_base.h"), "基础模块")
            first = await self.native(client, "xc_module_list", limit=8, withDeps=True)
            self.assertGreater(first["count"], 0)
            before = await self.native(client, "xc_status")
            self.assertGreater(before["modCacheMisses"], 0)
            repeated = await self.native(client, "xc_module_list", limit=8, withDeps=True)
            self.assertEqual(repeated["modules"], first["modules"])
            after = await self.native(client, "xc_status")
            self.assertGreater(after["modCacheHits"], before["modCacheHits"])
            self.contains(await self.native(client, "xc_module_search", query="module_xcgui_class", limit=10), "module_xcgui_class.h")
            target = Path(projects.create_project(self.root, "NativeModules")["project_file"])
            added = await self.native(client, "xc_module_add", file="module_ease.h", project=str(target))
            self.assertTrue(added["added"])
            self.assertIn("module_ease.h", target.read_text(encoding="utf-8-sig"))
            removed = await self.native(client, "xc_module_remove", file="module_ease.h", project=str(target))
            self.assertTrue(removed["removed"])
            self.assertNotIn("module_ease.h", target.read_text(encoding="utf-8-sig"))
            created = await self.native(client, "xc_module_create", name="functional", alias="功能验收模块", dir=str(self.root), addToProject=False)
            for suffix in ("h", "cpp"):
                content = (self.root / f"module_functional.{suffix}").read_bytes()
                self.assertTrue(content.startswith(b"\xef\xbb\xbf"))
                self.assertIn(b"\r\n", content)
            self.assertFalse(created["addedToProject"])

    async def test_native_04_compile_and_menu(self):
        async with self.client() as client:
            for command, menu_id in (("xc_build", None), ("recompile", 0x174), ("compile_all", 0x172)):
                before = {str(p): p.stat().st_mtime_ns for p in self.host_project.parent.rglob("*.exe")}
                previous = (await self.native(client, "xc_get_output", maxChars=40000))["text"]
                if command == "xc_build":
                    dispatched = await self.native(client, command)
                    self.assertEqual(dispatched["status"], "dispatched")
                    self.assertIsNone(dispatched["compiled"])
                else:
                    dispatched = await self.native(client, "xc_menu_cmd", command=command)
                    self.assertEqual(dispatched["menu_id"], menu_id)
                deadline = time.monotonic() + 90
                while time.monotonic() < deadline:
                    fresh = [p for p in self.host_project.parent.rglob("*.exe")
                             if p.stat().st_mtime_ns != before.get(str(p))]
                    output = await self.native(client, "xc_get_output", maxChars=40000)
                    if fresh and output["text"] != previous and "错误(0)" in output["text"]:
                        break
                    if command == "compile_all" and output["text"] != previous and "跳过编译" in output["text"]:
                        # Compile-all visits unchanged projects too; unlike
                        # recompile, it must not force an unnecessary rebuild.
                        self.assertFalse(fresh)
                        break
                    await asyncio.sleep(.5)
                else:
                    self.fail(f"{command} did not finish with a new EXE and zero-error output in 90 seconds")
                write_json(self.root / f"{command}.json", {"dispatch": dispatched, "output": output,
                    "skipped_unchanged": "跳过编译" in output["text"],
                    "executables": [{"name": p.name, "mtime_ns": p.stat().st_mtime_ns,
                                     "sha256": hashlib.sha256(p.read_bytes()).hexdigest()} for p in fresh]})
                for path in fresh:
                    shutil.copyfile(path, self.root / f"{command}-{path.name}")
            marker = "[functional] awaiting unchanged-project compilation"
            await self.native(client, "xc_ide_log", text=marker)
            self.contains(await self.native(client, "xc_get_output"), marker)
            menu = await self.native(client, "xc_menu_cmd", command="compile")
            self.assertEqual(menu["key"], "F7")
            for _ in range(40):
                await asyncio.sleep(.25)
                output = await self.native(client, "xc_get_output", maxChars=40000)
                if marker not in output["text"] and "跳过编译" in output["text"]:
                    break
            else:
                self.fail("Unchanged project compile did not report skipping unchanged code")
            await self.native(client, "xc_save_all")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--backend", choices=("Cpp", "Rust"), type=str.capitalize,
                        default=os.environ.get("XC_MCP_BACKEND") or "Cpp")
    parser.add_argument("--dll", type=Path)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--case", action="append", help="Run named cases only while diagnosing a failure")
    args = parser.parse_args()
    if args.backend not in ("Cpp", "Rust"):
        parser.error("XC_MCP_BACKEND must be cpp or rust")
    rust = args.backend == "Rust"
    FunctionalTests.expected_backend = "native Rust" if rust else "native C++"
    default_dir = "rust-dll" if rust else "single-dll"
    plugin = (args.dll or ROOT / "out" / default_dir / "plug_xcmcp.dll").resolve()
    stamp = datetime.now().strftime("%Y%m%d-%H%M%S")
    output = (args.output or ROOT / "out/functional" / stamp).resolve()
    output.mkdir(parents=True, exist_ok=False)
    (output / "calls").mkdir()
    FunctionalTests.report_root = output
    os.environ["XCIDE_SINGLE_DLL"] = str(plugin)
    report = {"status": "running", "dll": str(plugin), "sha256": hashlib.sha256(plugin.read_bytes()).hexdigest(),
              "started_at": datetime.now().astimezone().isoformat(), "evidence": str(output)}
    report["backend"] = FunctionalTests.expected_backend
    write_json(output / "report.json", report)
    suite = unittest.TestSuite(FunctionalTests(name) for name in args.case) if args.case else unittest.TestLoader().loadTestsFromTestCase(FunctionalTests)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    unsuccessful = {t._testMethodName for t, _ in result.errors + result.failures if hasattr(t, "_testMethodName")}
    passed = sorted({r["tool"] for r in FunctionalTests.records if r["success"] and not r["dry_run"] and r["case"] not in unsuccessful})
    catalog = FunctionalTests.catalog
    # Targeted diagnosis runs deliberately have incomplete discovery/coverage.
    missing = sorted(set(catalog) - set(passed))
    if not catalog and not args.case:
        missing = ["tools/list unavailable"]
    scenarios_passed = result.wasSuccessful() and not result.skipped
    status = "failed"
    if scenarios_passed:
        if args.case:
            status = "diagnostic"
        elif len(catalog) == 92 and set(passed) == set(catalog):
            status = "passed"
        elif len(catalog) == 92 and missing:
            status = "incomplete"
    report.update(status=status,
                  tests_run=result.testsRun, errors=len(result.errors), failures=len(result.failures), skipped=len(result.skipped),
                  calls=len(FunctionalTests.records), tools_discovered=len(catalog), tools_passed=len(passed),
                  passed_tools=passed, missing_tools=missing,
                  problems=[{"case": str(t), "traceback": detail} for t, detail in result.errors + result.failures],
                  completed_at=datetime.now().astimezone().isoformat(),
                  scope="覆盖每个工具的主要正常路径和重点失败路径，不穷举全部参数组合",
                  boundaries=["保存已验证编辑缓冲修改落盘及恢复；编译和重新编译核验新 EXE 与零错误输出，未修改工程的编译全部核验跳过结果",
                              "断点、监视和书签验证工程元数据，不代表连接实时调试器",
                              "本报告验证真实 IDE 无弹窗；真实 Win32/XCGUI 弹窗正文、隔离及超时由 test/test_dialogs.py 专项验证",
                              "xc_tree_probe 验证文件系统视图；未执行未验证的任意 ABI 探测"])
    if rust:
        report["boundaries"].append("xc_probe_cmd 仅实测只读窗格查询（6）及命令 1 拒绝，未分发插件事件 20/21。xc_reset_parse_count 在空闲临时副本中写入零并回读，未重置活跃任务。")
    if args.case:
        report["scope"] = "定向诊断，不能用于发行验收"
        report["boundaries"] = ["只运行了指定场景 " + ", ".join(args.case)]
    write_json(output / "report.json", report)
    lines = ["# 单 DLL 全功能实测", "", f"结果：{report['status']}；成功调用 {len(passed)} 项，发现 {len(catalog)} 项；场景 {result.testsRun}；调用 {report['calls']}。",
             "", f"DLL SHA-256：`{report['sha256']}`", "", "| 工具 | 结果 | 调用证据 |", "| --- | --- | --- |"]
    for name in sorted(catalog):
        evidence = [f"{index:04d}-{name}.json" for index, record in enumerate(FunctionalTests.records, 1)
                    if record["tool"] == name and record["success"] and not record["dry_run"]
                    and record["case"] not in unsuccessful]
        link = f"[JSON](calls/{evidence[0]})" if evidence else ""
        lines.append(f"| `{name}` | {'通过' if name in passed else '未通过'} | {link} |")
    lines.extend(["", "## 验证边界", "", *["- " + value for value in report["boundaries"]], "", "编译产物、诊断、运行日志和截图保留在 cases；每次请求与响应保留在 calls。", ""])
    (output / "实测报告.md").write_text("\n".join(lines), encoding="utf-8")
    print(json.dumps({k: report[k] for k in ("status", "evidence", "tests_run", "errors", "failures", "calls", "tools_discovered", "tools_passed", "missing_tools")}, ensure_ascii=False, indent=2))
    return 0 if status in ("passed", "diagnostic") else 1


if __name__ == "__main__":
    sys.exit(main())
