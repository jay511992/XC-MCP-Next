#!/usr/bin/env python3
"""Read-only structural validation of the checked-in C++ migration baseline."""
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

def require(condition, message):
    if not condition:
        raise SystemExit("FAIL: " + message)

def main():
    manifest = json.loads((ROOT / "doc/rust-migration/manifest.json").read_text(encoding="utf-8"))
    source = (ROOT / "src/tools.cpp").read_text(encoding="utf-8")
    legacy = {}
    for name, raw_description, raw_schema in re.findall(
        r'\{"(xc_[^"]+)",\s*"((?:[^"\\]|\\.)*)",\s*("(?:[^"\\]|\\.)*")\}', source
    ):
        description = json.loads('"' + raw_description + '"') or None
        schema = json.loads(json.loads(raw_schema))
        legacy[name] = {"description": description, "inputSchema": schema}
    catalog = (ROOT / "src/workspace_catalog.hpp").read_text(encoding="utf-8")
    workspace = [json.loads(raw) for raw in re.findall(r'R"XCMCP\((\{.*?\})\)XCMCP', catalog)]
    current = {item["name"]: item for item in manifest["tools"]}
    require(len(legacy) == 30, f"C++ live definitions: expected 30, found {len(legacy)}")
    require(len(workspace) == 62, f"C++ workspace catalogue: expected 62, found {len(workspace)}")
    require(len(current) == 92 and len(manifest["tools"]) == 92, "manifest tool names must be unique and total 92")
    require(set(current) == set(legacy) | {item["name"] for item in workspace}, "manifest tool names differ from current C++")
    require(manifest["counts"] == {"total": 92, "xc": 30, "xcide": 62}, "manifest counts differ")
    for row in workspace:
        recorded = current[row["name"]]
        require(recorded["inputSchema"] == row["inputSchema"], f"schema drift: {row['name']}")
        require(recorded.get("description") == row.get("description"), f"description drift: {row['name']}")
    for name, definition in legacy.items():
        require(current[name]["inputSchema"] == definition["inputSchema"], f"schema drift: {name}")
        require(current[name].get("description") == definition["description"], f"description drift: {name}")
    for row in manifest["tools"]:
        require(isinstance(row.get("inputSchema"), dict), f"missing object schema: {row['name']}")
        require(row["inputSchema"].get("type", "object") == "object", f"non-object schema: {row['name']}")
    readme = (ROOT / "README.md").read_text(encoding="utf-8")
    require("**92 个工具**" in readme and "### 实时 IDE 工具：30 个" in readme and "### 工作区工具：62 个" in readme,
            "README count claims changed")
    cases = [json.loads(line) for line in (ROOT / "test/rust-migration/golden/cases.jsonl").read_text(encoding="utf-8-sig").splitlines() if line.strip()]
    require(len(cases) >= 1, "golden fixture set is empty")
    for case in cases:
        req, resp = case["request"], case["response"]
        require(req.get("jsonrpc") == "2.0" and req.get("id") == resp.get("id"), f"invalid JSON-RPC pair: {case['fixture']}")
        require(isinstance(case.get("requires_running_ide"), bool), f"IDE requirement missing: {case['fixture']}")
    print(f"PASS: {len(current)} unique tools ({len(legacy)} xc_ + {len(workspace)} xcide_), schemas/count claims and {len(cases)} golden pairs")
    print("Read-only: no IDE call, compilation, or workspace write performed.")

if __name__ == "__main__":
    main()
