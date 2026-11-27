"""Test the actual all-in-one DLL through HTTP MCP in an isolated Windows IDE."""

import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import sys
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dll", type=Path, default=ROOT / "out/single-dll/plug_xcmcp.dll")
    parser.add_argument("--ide-root", default=os.environ.get("XC_IDE_ROOT", r"I:\xcide"))
    parser.add_argument("--report", type=Path, default=ROOT / "out/single-dll-verification.json")
    parser.add_argument("--functional-report", type=Path, help="Matching 92-tool report to include in the installer")
    args = parser.parse_args()
    plugin = args.dll.resolve()
    if not plugin.is_file():
        parser.error("Build the single DLL with dll/build.ps1 first")
    os.environ["XCIDE_SINGLE_DLL"] = str(plugin)
    os.environ["XC_IDE_ROOT"] = str(Path(args.ide_root).resolve())
    os.environ["XCIDE_WORKSPACE_ADAPTER"] = str(ROOT / "bridge/workspace_cli_mcp.py")
    report = {"dll": str(plugin), "sha256": hashlib.sha256(plugin.read_bytes()).hexdigest(),
              "size": plugin.stat().st_size, "status": "running"}
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    started = time.monotonic()
    try:
        test_module = load("single_dll_acceptance", ROOT / "test/test_single_dll.py")
        suite = unittest.TestLoader().loadTestsFromTestCase(test_module.SingleDLLTests)
        result = unittest.TextTestRunner(verbosity=2).run(suite)
        report.update(status="passed" if result.wasSuccessful() and not result.skipped else "failed",
                      tests_run=result.testsRun, failures=len(result.failures), errors=len(result.errors),
                      skipped=len(result.skipped), workspace_tools=62, native_tools=30,
                      runtime="native C++; no interpreter on IDE PATH",
                      test_ide="isolated private desktop")
    except Exception as exc:
        report.update(status="failed", error=str(exc))
        raise
    finally:
        report["elapsed_seconds"] = round(time.monotonic() - started, 3)
        args.report.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    if report["status"] == "passed":
        import subprocess
        if args.functional_report:
            subprocess.run(["pwsh", "-NoProfile", "-File", str(ROOT / "dll/package.ps1"), "-Dll", str(plugin), "-FunctionalReport", str(args.functional_report)], check=True)
        archive = ROOT / "out/xc-mcp-next-single-dll-win-x64.zip"
        report["package"] = str(archive)
    print(json.dumps(report, ensure_ascii=False, indent=2))
    return 0 if report["status"] == "passed" else 1


if __name__ == "__main__":
    sys.exit(main())
