# Rust migration matrix

Use this matrix with `doc/RUST_ARCHITECTURE.md`. “Owner” names the Rust boundary that owns behavior and source-of-truth files. Existing C++ files remain the baseline until a row is migrated and accepted; this matrix does not authorize changing C++ behavior during the port.

## Crate and source ownership

| Rust owner / path | Responsibility | Current C++ evidence / migration owner |
|---|---|---|
| `rust/crates/xcmcp-core` | stable errors, cancellation/deadline context, tool/session traits, portable domain values | `src/json.hpp`, common contracts in `src/workspace_internal.hpp`; core owns no Windows calls |
| `rust/crates/xcmcp-plugin` | `cdylib`, four host exports, lifecycle state, composition root | `src/plugin.cpp`, `src/plug_abi.h`, `src/plug_abi.cpp`; sole owner of ABI entry symbols |
| `rust/crates/xcmcp-transport` (next crate) | HTTP parser/server, instance publication, endpoint guards and health DTO | `src/http.cpp/.hpp`, `src/instance.cpp/.hpp`; `bridge/instances.py` is an independent compatibility consumer |
| `rust/crates/xcmcp-mcp` (next crate) | JSON-RPC envelope, MCP initialize/notifications/batch, tool catalog protocol | `src/mcp.cpp/.hpp`, `src/json.cpp/.hpp`; schemas currently originate in `src/tools.cpp` and `src/workspace_catalog.hpp` |
| `rust/crates/xcmcp-host-win` (next crate) | IDE funSet adapter, XCGUI calls, UI dispatch, dialog/log pane adapters | `src/plug_abi.*`, `src/xcgui_min.h`, `src/dialogs.*`, `src/mcp_log.*`, UI dispatcher in `src/tools.cpp`; ABI evidence in `doc/abi.md` |
| `rust/crates/xcmcp-ide-tools` (next crate) | all 30 `xc_*` tools, exact schemas and outputs | `src/tools.cpp` plus `src/dialogs.cpp`; dialogs tool is `xc_get_dialogs` |
| `rust/crates/xcmcp-workspace` (next crate) | all 62 `xcide_*` tools, project/session semantics, filesystem/XML and processes | `src/workspace.cpp`, `src/workspace_*.cpp`, `src/workspace_internal.hpp`, `src/workspace_catalog.hpp` |
| `rust/crates/xcmcp-build` (future build integration) | build/link/package selection and Rust binary audit | `dll/build.ps1`, `dll/package.ps1`, `dll/verify-native.ps1`, `dll/verify.py`; `dll/build.ps1` remains current entrypoint until migrated |

The two future protocol/host crates are separate because MCP/JSON-RPC is portable while IDE/XCGUI is process- and thread-affine. They can be introduced when implementation requires them; until then their boundaries belong to `xcmcp-plugin` and `xcmcp-core`. Never put tool implementations in the transport crate.

## Exact tool ownership (92)

The tool catalog stays discoverable at runtime through `tools/list`. This table assigns behavior owners; the authoritative parameter schemas remain the existing source catalog until each family is ported. Names are not to be inferred from file ownership.

| Family owner | Names | Count |
|---|---|---:|
| `xcmcp-ide-tools::status` | `xc_status`, `xc_get_project`, `xc_parse_status`, `xc_reset_parse_count`, `xc_server`, `xc_ide_log` | 6 |
| `xcmcp-ide-tools::editor` | `xc_save_all`, `xc_build`, `xc_menu_cmd`, `xc_get_output`, `xc_get_dialogs`, `xc_editor_get`, `xc_editor_set`, `xc_read_file` | 8 |
| `xcmcp-ide-tools::files` | `xc_new_file`, `xc_add_file`, `xc_add_dir_files`, `xc_list_projects`, `xc_open_in_ide`, `xc_tree_probe` | 6 |
| `xcmcp-ide-tools::symbols` | `xc_symbol`, `xc_goto_function`, `xc_list_functions` | 3 |
| `xcmcp-ide-tools::modules` | `xc_module_info`, `xc_module_list`, `xc_module_search`, `xc_module_add`, `xc_module_remove`, `xc_module_create`, `xc_probe_cmd` | 7 |
| `xcmcp-workspace::project/session` | `xcide_status`, `xcide_project_new`, `xcide_project_info`, `xcide_project_list`, `xcide_project_template_list`, `xcide_project_doctor`, `xcide_project_open`, `xcide_project_config_list`, `xcide_project_config_set`, `xcide_project_sources_list`, `xcide_project_sources_add`, `xcide_project_sources_remove`, `xcide_project_breakpoints_list`, `xcide_project_breakpoints_add`, `xcide_project_breakpoints_remove`, `xcide_project_debug_list`, `xcide_project_debug_watch_add`, `xcide_project_debug_watch_remove`, `xcide_project_debug_bookmark_add`, `xcide_project_debug_bookmark_remove`, `xcide_session_status`, `xcide_session_history`, `xcide_session_undo`, `xcide_session_redo` | 24 |
| `xcmcp-workspace::editor` | `xcide_editor_read`, `xcide_editor_write` | 2 |
| `xcmcp-workspace::library` | `xcide_module_list`, `xcide_module_search`, `xcide_module_dependencies`, `xcide_module_add`, `xcide_module_remove`, `xcide_reference_sources`, `xcide_reference_search`, `xcide_reference_show`, `xcide_example_list`, `xcide_example_info`, `xcide_example_copy`, `xcide_ui_template_list`, `xcide_ui_template_info`, `xcide_ui_template_copy`, `xcide_theme_list`, `xcide_theme_info` | 16 |
| `xcmcp-workspace::assets` | `xcide_interface_list`, `xcide_interface_check`, `xcide_interface_nodes`, `xcide_interface_node`, `xcide_resource_list`, `xcide_resource_show`, `xcide_archive_list`, `xcide_archive_read`, `xcide_archive_export` | 9 |
| `xcmcp-workspace::process` | `xcide_build`, `xcide_runtime_run`, `xcide_runtime_test`, `xcide_preview_recipes`, `xcide_preview_capture`, `xcide_preview_latest`, `xcide_ide_tools`, `xcide_ide_start`, `xcide_ide_list`, `xcide_ide_call`, `xcide_ide_stop` | 11 |

Counts by source family: real-time IDE rows total 30; workspace rows total 62. The README's grouping differs from implementation dispatch, so use the named catalog in `src/workspace_catalog.hpp` as final inventory and do not use this table's count alone as a release test.

## Migration order and completion evidence

| Order | Slice | Required evidence before next slice |
|---:|---|---|
| 0 | Lock the contract and add workspace skeleton (this change) | `cargo metadata`; `cargo check`; no C++ behavior changes |
| 1 | Core errors, JSON boundary and tool schemas; no host calls | Compare generated `tools/list` names, schema JSON, and count with C++ baseline |
| 2 | MCP/JSON-RPC handler | Test initialize, ping, list/call, invalid input, batch and notification HTTP-body semantics |
| 3 | HTTP/health/instance transport, still not production-selected | Local loopback tests, exact health fields, port selection, identity/project guards, two-instance tests |
| 4 | Session store and filesystem/project model | Existing session/project/editor regressions; path, encoding, atomic write and dry-run parity |
| 5 | Workspace read-only/catalog tools, then workspace mutations/process tools | Family-specific parity; mutating-call result/readback and process cleanup tests |
| 6 | IDE adapter and real-time read-only tools, then IDE mutations | UI-thread tests, cancellation and unload tests; never invoke unverified ABI branches |
| 7 | C ABI entry/lifecycle composition and dual-stack selector | Load/unload/re-init against real IDE; no duplicate listeners/symbol owners |
| 8 | Switch default to Rust only after all 92-tool, HTTP, ABI, lifecycle and package gates pass | Full selected native acceptance and binary audit; retain C++ rollback selector through window |
| 9 | Remove C++ path after accepted Rust-only release | No active selector consumer; release evidence and rollback window closed |

Do not parallelize a slice until its owner has stabilized the interface in `xcmcp-core`. At each step C++ remains executable baseline; compare behavior, not implementation shape.

## File ownership and consumers

| Files | Owner during migration | Consumer / compatibility rule |
|---|---|---|
| `doc/RUST_ARCHITECTURE.md`, `doc/RUST_MIGRATION_MATRIX.md` | architecture-contract producer; change only through a coordinated contract update | every Rust consumer |
| `rust/Cargo.toml`, `rust/crates/xcmcp-core/**` | core contract owner | all Rust crates; API changes coordinated before consumers adapt |
| `rust/crates/xcmcp-plugin/**` | plugin ABI/lifecycle owner | IDE loader and Rust composition root |
| `src/plugin.cpp`, `src/plug_abi.*` | existing C++ baseline owner, unchanged during Rust migration | C++ baseline and ABI evidence |
| `src/http.*`, `src/instance.*`, `src/mcp.*`, `src/json.*` | existing C++ baseline owners, unchanged during Rust migration | baseline tests and HTTP clients |
| `src/tools.cpp`, `src/dialogs.*`, `src/mcp_log.*`, `src/xcgui_min.h` | existing C++ baseline owners; `src/tools.cpp` also owns current 30-tool schemas | IDE host, 30 tool consumers and tests |
| `src/workspace.cpp`, `src/workspace_*.cpp`, `src/workspace_catalog.hpp` | existing C++ baseline owners; catalog owns current 62 workspace schemas | workspace clients and tests |
| `dll/build.ps1`, `dll/package.ps1`, `dll/verify-native.ps1`, `dll/verify.py` | build/release owner; unchanged until an explicitly staged Rust build integration | local build and package pipeline |
| `bridge/**`, `xcbuild/**`, `wait_ready.py`, `mcp.json` | client/tooling owners; not part of DLL rewrite | external consumers; preserve current health/MCP and instance behavior |
| `test/**`, `doc/abi.md` | current verification/evidence owner; do not rewrite historical observations as Rust facts | parity and release gates |

Concrete source inventory behind the grouped rows above:

| Files | Behavior owner |
|---|---|
| `src/plugin.cpp` | `xcmcp-plugin` lifecycle and composition |
| `src/plug_abi.cpp`, `src/plug_abi.h`, `src/xcgui_min.h` | `xcmcp-host-win` audited host boundary |
| `src/http.cpp`, `src/http.hpp`, `src/instance.cpp`, `src/instance.hpp` | `xcmcp-transport` |
| `src/mcp.cpp`, `src/mcp.hpp`, `src/json.cpp`, `src/json.hpp` | `xcmcp-mcp` protocol/JSON boundary |
| `src/tools.cpp`, `src/tools.hpp`, `src/dialogs.cpp`, `src/dialogs.hpp`, `src/mcp_log.cpp`, `src/mcp_log.hpp` | `xcmcp-ide-tools` plus `xcmcp-host-win` dispatch/pane adapters; `tools.cpp` owns the live tool catalog |
| `src/workspace.cpp`, `src/workspace.hpp`, `src/workspace_internal.hpp`, `src/workspace_catalog.hpp`, `src/workspace_assets.cpp`, `src/workspace_files.cpp`, `src/workspace_library.cpp`, `src/workspace_process.cpp`, `src/workspace_project.cpp` | `xcmcp-workspace`; catalog/schema source is `workspace_catalog.hpp` |
| `dll/build.ps1`, `dll/package.ps1`, `dll/verify-native.ps1`, `dll/verify.py`, `dll/mcp-http.example.json` | build/release owner; migration integration must preserve these inputs until replaced explicitly |
| `bridge/instances.py`, `bridge/stdio_bridge.py`, `bridge/live_tools.py`, `bridge/workspace_cli_mcp.py`, `bridge/requirements-workspace.txt` | bridge/client owner; compatibility consumers, not plugin implementation |
| `test/*.py`, `test/*.cpp`, `test/*.hpp`, `test/*.h` | verification owner; preserve fixtures/expected behavior and extend only for the Rust parity slice |

The test directory is intentionally owned as a suite rather than split into private copies: Python tests exercise bridge, discovery, HTTP, MCP, workspace and native end-to-end behavior; C++ test hosts exercise lifecycle, dialogs, transport and workspace/process regression seams. Keep existing tests as C++ baseline evidence and add Rust-side assertions alongside the applicable Rust behavior; do not silently retarget or delete them during migration.

## Risks and unverified claims

The local Rust workspace check proves only that the crate graph and placeholder compile. No Rust ABI entrypoint, XCGUI link, `plug_xcmcp.dll`, MSVC mixed-runtime compatibility, host load/unload, tool parity, HTTP parity, or performance has been built or tested. The measured ABI is for IDE 3.3.9 x64 and does not authorize calls beyond its documented verified branches. The current DLL explicitly disables token authentication despite retained token metadata. Tool inventory should be programmatically reconciled against `workspace_catalog.hpp` before a Rust tool registry is treated as complete; the human-readable README contains category/grouping differences.
