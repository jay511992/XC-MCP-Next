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
    parser.add_argument("--backend", choices=("Cpp", "Rust"), type=str.capitalize,
                        default=os.environ.get("XC_MCP_BACKEND") or "Cpp")
    parser.add_argument("--dll", type=Path)
    parser.add_argument("--ide-root", default=os.environ.get("XC_IDE_ROOT", r"I:\xcide"))
    parser.add_argument("--report", type=Path)
    parser.add_argument("--functional-report", type=Path, help="Matching 92-tool report to include in the installer")
    args = parser.parse_args()
    if args.backend not in ("Cpp", "Rust"):
        parser.error("XC_MCP_BACKEND must be cpp or rust")
    rust = args.backend == "Rust"
    if args.report is None:
        args.report = ROOT / "out" / ("rust-single-dll-verification.json" if rust else "single-dll-verification.json")
    backend = "native Rust" if rust else "native C++"
    default_dir = "rust-dll" if rust else "single-dll"
    plugin = (args.dll or ROOT / "out" / default_dir / "plug_xcmcp.dll").resolve()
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
        test_module.SingleDLLTests.expected_backend = backend
        suite = unittest.TestLoader().loadTestsFromTestCase(test_module.SingleDLLTests)
        result = unittest.TextTestRunner(verbosity=2).run(suite)
        report.update(status="passed" if result.wasSuccessful() and not result.skipped else "failed",
                      tests_run=result.testsRun, failures=len(result.failures), errors=len(result.errors),
                      skipped=len(result.skipped), workspace_tools=62, native_tools=30,
                      runtime=f"{backend}; no interpreter on IDE PATH",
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
            subprocess.run(["pwsh", "-NoProfile", "-File", str(ROOT / "dll/package.ps1"), "-Backend", args.backend, "-Dll", str(plugin), "-FunctionalReport", str(args.functional_report)], check=True)
            name = "xc-mcp-next-single-dll-rust-win-x64.zip" if rust else "xc-mcp-next-single-dll-win-x64.zip"
            report["package"] = str(ROOT / "out" / name)
            args.report.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report, ensure_ascii=False, indent=2))
    return 0 if report["status"] == "passed" else 1


if __name__ == "__main__":
    sys.exit(main())
