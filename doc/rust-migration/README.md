# C++ → Rust migration baseline

`manifest.json` records the C++ 1.4.0 tool catalogue parsed from `src/tools.cpp` and `src/workspace_catalog.hpp`: exact published `inputSchema` JSON values, descriptions, group, error envelope, source pointer, and IDE/disk preconditions. `verification_mapping` indexes tests and docs that literally name tools; it is a navigation aid, not a claim that each named tool has an independent test.

The 92 advertised tools match README.md: 30 `xc_*` and 62 `xcide_*`. The manifest retains a known difference between published live-tool schemas and handler behavior: live schemas are not complete runtime validators. See `known_inconsistencies` and `source_behavior` before porting validation. Workspace schemas are enforced by the C++ runtime before handler dispatch.

`test/rust-migration/golden/cases.jsonl` contains deterministic JSON-RPC request/response pairs. The protocol-level missing-name case does not invoke the plugin/IDE. The live-tool handler error has a deterministic body but replay through the production HTTP endpoint still requires the running IDE hosting that DLL. No project/resource-specific success result is asserted as a machine-independent golden.

Run the read-only structural checker from repository root:

```powershell
python -I -B test/rust-migration/validate.py
```

It compares counts/names/schema against the current source, the README's 92/30/62 claims, and parses the golden fixtures. It does not build or call the IDE.

## Existing acceptance paths indexed

The manifest maps README and `doc/WORKSPACE.md`, `doc/FUNCTIONAL_VERIFICATION.md`, `doc/SINGLE_DLL.md`, `doc/MULTI_INSTANCE_VERIFICATION.md`, and `doc/DIALOGS.md` to named tools. Test mapping covers direct tool mentions in `test/test_single_dll_functional.py`, its shared cases, native transport, workspace/process regressions, multi-IDE live tests, and dialog tests where present. The historically reported full functional run (92/92, 18 scenarios, 190 calls) belongs to the audited 2026-11-29 DLL, not this source snapshot or a future Rust candidate.

## Known contract caveats

- C++ live-tool `inputSchema` is sparse: for example `xc_tree_probe.action` is a free string, `xc_module_add` publishes `{}`, and `xc_editor_set.bom` publishes string but handler also accepts boolean. `xc_probe_cmd` exposes a hazardous operation whose safety/confirmation checks are in the handler, not a complete schema. Preserve handler-observed behavior, not schema-only assumptions.
- Most `xcide_*` operations need an installed local IDE root (`炫彩IDE.exe`) and disk catalogs/projects as applicable, but do not need an IDE process. Session status/history can run without an installation; undo/redo need the target project on disk. Build/runtime/IDE management tools launch or invoke private IDE processes.
- Prior verification reports are dated, binary-specific evidence. Re-run relevant acceptance against the Rust candidate before claiming parity.
