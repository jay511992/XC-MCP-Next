"""Measure real-loader exit retry behavior on a disposable private IDE desktop.

Build xcmcp-plugin with ide-acceptance into rust/target/exit-acceptance first.
The test fault is armed only beside the copied private plugin. It returns FALSE
once, after successful runtime cleanup; no second exit is called by this test.
"""

import argparse
import ctypes as C
from ctypes import wintypes as W
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import json
import os
from pathlib import Path
import shutil
import struct
import tempfile
import time
from unittest.mock import patch

from private_ide import (
    ROOT,
    DebugProcess,
    PrivateDesktop,
    build,
    instances,
    observe_plugin,
    projects,
)


TARGET = ROOT / "rust/target/exit-acceptance"
DLL = TARGET / "x86_64-pc-windows-msvc/release/plug_xcmcp.dll"
FLAG_TEXT = "xcmcp-ide-acceptance: fail first exit after cleanup\n"


def image_identity(executable):
    with executable.open("rb") as image:
        image.seek(0x3C)
        image.seek(struct.unpack("<I", image.read(4))[0])
        if image.read(4) != b"PE\0\0":
            raise RuntimeError("Isolated IDE is not a PE image")
        coff = image.read(20)
        optional = image.read(60)
    return dict(
        timestamp=f"0x{struct.unpack_from('<I', coff, 4)[0]:08X}",
        size_of_image=f"0x{struct.unpack_from('<I', optional, 56)[0]:X}",
    )


def verify(dll, report):
    with ExitStack() as stack:
        temporary = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix="xcmcp-exit-")))
        project = Path(
            projects.create_project(
                temporary, "FirstExit", configuration="调试版", platform="x64"
            )["project_file"]
        )
        base, executable, data = build._isolated_ide(projects.resolve_ide_root(None), project)
        stack.callback(build._remove_isolated_ide, base)
        report["host_image"] = image_identity(executable)
        plugin = data / "plug/plug_xcmcp.dll"
        shutil.copyfile(dll, plugin)
        flag = plugin.with_suffix(".fail-first-exit")
        flag.write_text(FLAG_TEXT, encoding="utf-8", newline="")
        events_file = plugin.with_suffix(".events")
        desktop = PrivateDesktop()
        stack.callback(desktop.close)
        registry = temporary / "registry"
        with patch.dict(
            os.environ,
            LOCALAPPDATA=str(base / "user"),
            XC_MCP_PORT="0",
            XC_MCP_INSTANCE_DIR=str(registry),
            XC_IDE_ROOT=str(base),
        ):
            process = DebugProcess(executable, [], base, temporary, desktop.name)
        def close_process():
            process.close()
            report["cleanup_forced_termination"] = process.terminated
            report["cleanup_error"] = process.cleanup_error

        stack.callback(close_process)
        report.update(pid=process.pid, desktop=desktop.name, debug_events=[])
        observe_plugin(process, plugin, report)
        observe = process.api.WaitForDebugEventEx
        started = time.monotonic()

        def record(pointer, timeout):
            before = (report.get("load_thread"), report.get("unload_thread"))
            ready = observe(pointer, timeout)
            if ready:
                event = pointer._obj
                after = (report.get("load_thread"), report.get("unload_thread"))
                if before != after or event.code == 5:
                    report["debug_events"].append(
                        dict(
                            seconds=round(time.monotonic() - started, 4),
                            event=(
                                "process.exit"
                                if event.code == 5
                                else "plugin.load" if event.code == 6 else "plugin.unload"
                            ),
                            thread=event.tid,
                        )
                    )
            return ready

        process.api.WaitForDebugEventEx = record
        pool = stack.enter_context(ThreadPoolExecutor(1))
        user, _ = build._windows_api()
        user.IsWindow.argtypes = [W.HWND]
        user.IsWindow.restype = W.BOOL
        window = None

        def wait(task, timeout):
            future = pool.submit(task)
            deadline = time.monotonic() + timeout
            while not future.done():
                if process.exit_code is not None or time.monotonic() > deadline:
                    raise RuntimeError("Private IDE exited or request deadline expired")
                process.poll(15)
            return future.result()

        try:
            target = None
            deadline = time.monotonic() + 40
            while process.exit_code is None and time.monotonic() < deadline:
                process.poll(20)
                if events_file.exists() and "init.failed" in events_file.read_text(encoding="utf-8"):
                    break
                if registry.exists() and any(registry.glob("*.json")):
                    found = wait(
                        lambda: instances.discover(
                            str(registry), pid=process.pid, project=str(project), timeout=2
                        ),
                        4,
                    )
                    if found:
                        target = found[0]
                        break
            if target is None:
                raise RuntimeError("Private IDE did not publish a healthy instance")
            health = wait(lambda: target.health(timeout=3), 5)
            window = int(health["hwnd"])
            deadline = time.monotonic() + 5
            while True:
                owner = W.DWORD()
                thread = user.GetWindowThreadProcessId(window, C.byref(owner))
                visible = build._ide_windows(process.pid, executable, desktop.handle)
                live = bool(user.IsWindow(window))
                report["window_identity"] = dict(
                    hwnd=window, thread=thread, pid=owner.value,
                    visible_windows=visible, live=live,
                )
                if thread and owner.value == process.pid and window in visible and live:
                    break
                if process.exit_code is not None or time.monotonic() >= deadline:
                    raise RuntimeError(
                        f'Private IDE main-window identity was not confirmed: {report["window_identity"]}'
                    )
                process.poll(20)
            report["ui_thread"] = thread
            report["ready"] = True
            if not user.PostMessageW(window, 0x0010, 0, 0):
                raise C.WinError(C.get_last_error())
            report["close_requested"] = True
            closed_at = time.monotonic()
            deadline = closed_at + 20
            while process.exit_code is None and time.monotonic() < deadline:
                process.poll(25)
            report["close_wait_seconds"] = round(time.monotonic() - closed_at, 4)
        finally:
            # Record normal observation before ExitStack's bounded owned-job
            # cleanup; termination during cleanup must not count as host exit.
            report["exit_code"] = process.exit_code
            report["normal_exit_observed"] = process.exit_code in (0, 1)
            report["events"] = (
                events_file.read_text(encoding="utf-8").splitlines()
                if events_file.exists()
                else []
            )
            report["exceptions"] = [e for e in process.exceptions if not e["first_chance"]]
            report["fault_flag_consumed"] = not flag.exists()

        rows = [line.split() for line in report["events"]]
        if any(len(row) != 3 for row in rows):
            raise AssertionError("Unexpected lifecycle event format")
        sequence = [row[2] for row in rows]
        report["exit_entries"] = sequence.count("exit.enter")
        report["failed_exit_returns"] = sequence.count("exit.retained")
        report["successful_exit_returns"] = sequence.count("exit.ok")
        report["host_retry_observed"] = report["exit_entries"] > 1
        report["dll_unload_observed_before_process_exit"] = "unload_thread" in report
        report["measured_scope"] = (
            "One normal application close on this isolated installed IDE build, "
            "with FALSE injected only after runtime cleanup completed. The test "
            "never directly calls an exit export or requests a retry. Failed-exit "
            "module retention is expected to remain until process termination."
        )
        assert report["normal_exit_observed"] and not report["exceptions"], report
        assert report["load_thread"] == report["ui_thread"]
        assert all(int(pid) == process.pid and int(tid) == report["ui_thread"] for pid, tid, _ in rows)
        assert sequence[:2] == ["init.enter", "init.ok"], sequence
        assert sequence.count("exit.injected_failure_after_cleanup") == 1, sequence
        assert report["failed_exit_returns"] == 1 and report["fault_flag_consumed"], report
        first = sequence.index("exit.enter")
        assert sequence[first:first + 3] == [
            "exit.enter", "exit.injected_failure_after_cleanup", "exit.retained"
        ], sequence
        if report["host_retry_observed"]:
            assert report["successful_exit_returns"] >= 1, sequence


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dll", type=Path, default=DLL)
    arguments = parser.parse_args()
    if not arguments.dll.is_file() or not __debug__:
        raise SystemExit("Build the ide-acceptance DLL first; run Python with assertions enabled.")
    TARGET.mkdir(parents=True, exist_ok=True)
    report = dict(dll=str(arguments.dll.resolve()), passed=False)
    try:
        verify(arguments.dll.resolve(), report)
        report["passed"] = True
    except BaseException as error:
        report["failure"] = str(error)
        raise
    finally:
        output = json.dumps(report, ensure_ascii=False, indent=2)
        (TARGET / "result.json").write_text(output, encoding="utf-8")
        print(output)


if __name__ == "__main__":
    main()
