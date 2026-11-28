"""Opt-in real IDE regression: XCIDE_XCBUILD_LIVE=1 python -B test/test_xcbuild_background.py."""

import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import threading
import time
import unittest
from unittest import mock
import uuid

ROOT = Path(__file__).resolve().parents[1]
sys.dont_write_bytecode = True
sys.path.insert(0, str(ROOT / "xcbuild"))
import xcbuild


class DesktopObserver:
    def __init__(self):
        self.api = xcbuild.WindowsProcessApi()
        self.callback = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
        definitions = (
            (self.api.u.OpenInputDesktop, [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD], wintypes.HANDLE),
            (self.api.u.GetUserObjectInformationW,
             [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD,
              ctypes.POINTER(wintypes.DWORD)], wintypes.BOOL),
            (self.api.u.EnumDesktopWindows, [wintypes.HANDLE, self.callback, wintypes.LPARAM], wintypes.BOOL),
            (self.api.u.GetForegroundWindow, [], wintypes.HWND),
        )
        for function, arguments, result in definitions:
            function.argtypes, function.restype = arguments, result
        self.samples = []
        self.errors = []
        self.stop = threading.Event()
        self.thread = threading.Thread(target=self.observe, name="xcbuild-observer")
        self.thread.start()

    def name(self, handle):
        name, size = ctypes.create_unicode_buffer(256), wintypes.DWORD()
        if not self.api.u.GetUserObjectInformationW(handle, 2, name, ctypes.sizeof(name), ctypes.byref(size)):
            raise self.api._error()
        return name.value

    def windows(self, desktop):
        windows = {}

        def collect(hwnd, parameter):
            windows[int(hwnd)] = self.owner(hwnd)
            return True

        ctypes.set_last_error(0)
        if not self.api.u.EnumDesktopWindows(desktop, self.callback(collect), 0) and ctypes.get_last_error():
            raise self.api._error()
        return windows

    def owner(self, hwnd):
        if not hwnd:
            return 0
        try:
            return self.api.window_pid(hwnd)
        except OSError as exc:
            if exc.winerror == 1400:
                return 0
            raise

    def observe(self):
        try:
            while not self.stop.is_set():
                desktop = self.api.u.OpenInputDesktop(0, False, 0x41)
                if not desktop:
                    raise self.api._error()
                try:
                    self.samples.append({"desktop": self.name(desktop),
                                         "windows": self.windows(desktop),
                                         "foreground": self.owner(self.api.u.GetForegroundWindow())})
                finally:
                    self.api.close_desktop(desktop)
                self.stop.wait(.05)
        except BaseException as exc:
            self.errors.append(str(exc))

    def finish(self):
        self.stop.set()
        self.thread.join(5)
        if self.thread.is_alive():
            raise RuntimeError("desktop observer did not exit")


@unittest.skipUnless(os.name == "nt" and os.environ.get("XCIDE_XCBUILD_LIVE") == "1",
                     "set XCIDE_XCBUILD_LIVE=1 for real isolated IDE builds")
class BackgroundBuildTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.report_root = ROOT / "out/xcbuild-background" / (time.strftime("%Y%m%d-%H%M%S-") + uuid.uuid4().hex[:8])
        cls.report_root.mkdir(parents=True)
        cls.installation = Path(xcbuild.IDE_ROOT)
        cls.plugin = Path(os.environ.get("XCIDE_SINGLE_DLL", ROOT / "out/single-dll/plug_xcmcp.dll"))
        if not cls.plugin.is_file():
            raise RuntimeError("native plug_xcmcp.dll is required")
        print("Evidence: " + str(cls.report_root), flush=True)

    def setUp(self):
        from cli_anything.xcide.core import build, project
        self.directory = self.report_root / self._testMethodName
        self.directory.mkdir()
        created = project.create_project(self.directory, "后台 编译测试", ide_root=self.installation,
                                         configuration="调试版", platform="x64")
        self.project = Path(created["project_file"])
        self.base, self.executable, data = build._isolated_ide(self.installation, self.project)
        self.addCleanup(build._remove_isolated_ide, self.base)
        shutil.copyfile(self.plugin, data / "plug/plug_xcmcp.dll")
        self.registry = self.directory / "registry"
        self.process = xcbuild.IdeProcess(str(self.executable), str(self.base), instance="", url="",
                                          instance_dir=str(self.registry))
        self.addCleanup(self.process.cleanup)
        self.observer = DesktopObserver()
        self.addCleanup(self.observer.finish)
        self.records = []
        self.identities = []
        self.results = []
        self.addCleanup(self.save_report)

    def save_report(self):
        self.observer.finish()
        pids = {item["pid"] for item in self.identities}
        report = {"cases": self.records, "builds": self.results, "identities": self.identities,
                  "plugin_sha256": hashlib.sha256(self.plugin.read_bytes()).hexdigest(),
                  "sample_count": len(self.observer.samples), "observer_errors": self.observer.errors,
                  "input_desktops": sorted({sample["desktop"] for sample in self.observer.samples}),
                  "foreground_violations": [sample for sample in self.observer.samples if sample["foreground"] in pids],
                  "input_window_violations": [sample for sample in self.observer.samples
                                              if pids.intersection(sample["windows"].values())]}
        (self.directory / "report.json").write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
        self.assertFalse(report["observer_errors"], report)
        self.assertGreater(report["sample_count"], 0)
        self.assertFalse(report["foreground_violations"], report)
        self.assertFalse(report["input_window_violations"], report)

    def inspect_child(self):
        process = self.process
        info = process.target.health()
        self.identities.append(info)
        windows = process.api.on_desktop(process._desktop, lambda: self.observer.windows(process._desktop))
        self.assertEqual(windows.get(info["hwnd"]), info["pid"])
        self.assertEqual(self.observer.name(process._desktop), process._desktop_name)
        self.assertTrue(process._desktop_name.startswith("xcbuild-"))
        self.records.append({"desktop": process._desktop_name, "hwnd": info["hwnd"], "pid": info["pid"]})

    def compile(self):
        result = xcbuild.build(str(self.project), process=self.process, timeout=90)
        self.results.append(result)
        self.inspect_child()
        return result

    def assert_new_executable(self, started):
        files = list(self.project.parent.glob("Debug64/*.exe"))
        self.assertEqual(len(files), 1, files)
        self.assertGreaterEqual(files[0].stat().st_mtime, started - 2)
        data = files[0].read_bytes()
        self.assertEqual(data[:2], b"MZ")
        pe_offset = int.from_bytes(data[60:64], "little")
        self.assertEqual(data[pe_offset:pe_offset + 6], b"PE\0\0\x64\x86")

    def test_success_and_repeat_close_previous_private_desktop(self):
        for attempt in range(2):
            started = time.time()
            previous = self.process.popen
            result = self.compile()
            self.assertTrue(result["ok"], result)
            self.assertTrue(result["compiled"], result)
            self.assertFalse(result["skipped"], result)
            self.assertEqual(result["errorCount"], 0)
            self.assert_new_executable(started)
            if previous is not None:
                self.assertIsNone(previous._handle)
        self.assertNotEqual(self.records[0]["desktop"], self.records[1]["desktop"])
        child = self.process.popen
        self.process.cleanup()
        self.assertIsNone(child._handle)
        self.assertIsNone(self.process._desktop)
        self.assertFalse(xcbuild.instances.discover(str(self.registry)))

    def test_compile_error_reports_diagnostics_and_closes(self):
        source = self.project.parent / "main.xc"
        original = source.read_bytes()
        source.write_bytes(original + "\r\nxcbuild_invalid_source_undefined_token\r\n".encode("utf-8"))
        result = self.compile()
        self.assertFalse(result["ok"], result)
        self.assertGreater(result["errorCount"], 0)
        self.assertTrue(result["errors"], result)
        self.process.cleanup()
        self.assertIsNone(self.process._desktop)
        self.assertFalse(xcbuild.instances.discover(str(self.registry)))

    def test_cli_build_json_and_cleanup(self):
        environment = dict(os.environ, XC_IDE_ROOT=str(self.base), XC_MCP_INSTANCE_DIR=str(self.registry))
        for key in ("XC_MCP_INSTANCE", "XC_MCP_URL", "XC_MCP_PROJECT"):
            environment.pop(key, None)
        started = time.time()
        completed = subprocess.run([sys.executable, "-I", "-B", str(ROOT / "xcbuild/xcbuild.py"),
                                    "build", "--project", str(self.project), "--json"],
                                   env=environment, capture_output=True, text=True, encoding="utf-8", timeout=150)
        (self.directory / "cli.stdout.json").write_text(completed.stdout, encoding="utf-8")
        (self.directory / "cli.stderr.txt").write_text(completed.stderr, encoding="utf-8")
        self.assertEqual(completed.returncode, 0, completed.stderr)
        result = json.loads(completed.stdout)
        self.results.append(result)
        self.identities.append({"pid": result["pid"]})
        self.assertTrue(result["ok"], result)
        self.assertTrue(result["compiled"], result)
        self.assert_new_executable(started)
        self.assertFalse(xcbuild.instances.discover(str(self.registry)))

    def test_startup_timeout_can_close_owned_background_ide(self):
        client = xcbuild.IdeClient()
        with mock.patch.object(xcbuild, "HEALTH_TIMEOUT", 0):
            with self.assertRaisesRegex(RuntimeError, "未在 0s"):
                self.process.restart(str(self.project), client, settle=0)
        deadline = time.monotonic() + 40
        while time.monotonic() < deadline:
            targets = self.process._owned_targets()
            if targets and targets[0].info["hwnd"]:
                self.process.target = targets[0]
                break
            time.sleep(.2)
        self.assertIsNotNone(self.process.target)
        self.inspect_child()
        self.process.cleanup()
        self.assertIsNone(self.process._desktop)
        self.assertFalse(xcbuild.instances.discover(str(self.registry)))


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")
    unittest.main(verbosity=2)
