# Rust migration matrix

Use this matrix with `doc/RUST_ARCHITECTURE.md`. “Owner” names the Rust boundary that owns behavior and source-of-truth files. Existing C++ files remain the baseline until a row is migrated and accepted; this matrix does not authorize changing C++ behavior during the port.

## Crate and source ownership

The seven canonical crates are exactly those listed here; names and paths are also defined in `doc/RUST_ARCHITECTURE.md`. Build/release stays in the existing `dll/` scripts and is not a Cargo crate.

| Canonical Rust owner / exact path | Sole responsibility | Current C++ evidence / owner remains |
|---|---|---|
| `xcmcp-core` — `rust/crates/xcmcp-core/` | shared errors, cancellation/deadline context, tool/session traits, portable domain types and the raw live catalog (`src/live_catalog.json`) shared by both tool crates; no platform calls | common starter contracts; `src/json.hpp` and `src/workspace_internal.hpp` are C++ evidence only |
| `xcmcp-plugin` — `rust/crates/xcmcp-plugin/` | cdylib, four host ABI exports, lifecycle state and composition root; only this crate defines export symbols | `src/plugin.cpp` lifecycle; `src/plug_abi.h`/`.cpp` ABI definition/evidence |
| `xcmcp-mcp` — `rust/crates/xcmcp-mcp/` | MCP and JSON-RPC envelopes, methods, notifications and batches; separate from HTTP | `src/mcp.cpp`/`.hpp`, JSON value/parser in `src/json.cpp`/`.hpp` |
| `xcmcp-transport` — `rust/crates/xcmcp-transport/` | HTTP parser/server, health/instance identity publication, port selection and request guards; invokes an injected MCP handler | `src/http.cpp`/`.hpp`, `src/instance.cpp`/`.hpp`; `bridge/instances.py` is a compatibility consumer |
| `xcmcp-host-win` — `rust/crates/xcmcp-host-win/` | sole owner of unsafe `funSet`, XCGUI and Win32 host adapters, UI-thread dispatch, and dialog/log pane adapters; presents safe interfaces to tool crates | `src/plug_abi.cpp`/`.h`, `src/xcgui_min.h`, UI dispatch in `src/tools.cpp`, `src/dialogs.cpp`/`.hpp`, `src/mcp_log.cpp`/`.hpp`; ABI evidence in `doc/abi.md` |
| `xcmcp-ide-tools` — `rust/crates/xcmcp-ide-tools/` | all 30 live `xc_*` handlers, schemas and registry; calls host only through safe `xcmcp-host-win` interfaces | catalog/dispatch in `src/tools.cpp`/`.hpp` and dialogs in `src/dialogs.cpp`; current schema owner remains C++ `tools.cpp` |
| `xcmcp-workspace` — `rust/crates/xcmcp-workspace/` | workspace domain/session model and all 62 `xcide_*` handlers, including file/XML/process behavior | `src/workspace.cpp`/`.hpp`, `src/workspace_*.cpp`, `src/workspace_internal.hpp`, `src/workspace_catalog.hpp` |

Dependency direction is `xcmcp-plugin -> {xcmcp-mcp, xcmcp-transport, xcmcp-host-win, xcmcp-ide-tools, xcmcp-workspace, xcmcp-core}`, `xcmcp-mcp -> xcmcp-core`, `xcmcp-transport -> xcmcp-core`, `xcmcp-host-win -> xcmcp-core`, `xcmcp-ide-tools -> {xcmcp-host-win, xcmcp-core}`, and `xcmcp-workspace -> {xcmcp-host-win, xcmcp-core}`. `xcmcp-mcp` consumes the `ToolRegistry` interface; HTTP transport receives the MCP request handler from plugin composition. Protocol does not depend on HTTP, and tool crates do not own unsafe adapter code. The plugin defines exports/lifecycle only; `xcmcp-host-win` defines XCGUI/funSet/UI adapters only. Do not make an `xcmcp-build` crate: `dll/build.ps1`, `dll/package.ps1`, `dll/verify-native.ps1`, and `dll/verify.py` remain build/release owners until a staged migration replaces them.

## Exact tool ownership (92)

`tools/list` exposes 92 schemas. The table assigns behavior owners. Compare the live schemas with `src/tools.cpp` and the workspace schemas with `src/workspace_catalog.hpp`. The plugin routes supported live calls through the host and runtime adapters, and workspace calls through the session layer and `NativeWorkspaceHost`.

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

The live IDE rows total 30 and the workspace rows total 62. The README groups some tools differently. Use the source catalogs above for inventory and the [implementation status](rust-migration/IMPLEMENTATION_STATUS.md) for the scope of the private IDE run.

## Migration order and completion evidence

These are the architecture's acceptance requirements. Current results are recorded separately below.

| Order | Canonical owner/path and dependency slice | Gate before dependent work / cutover |
|---:|---|---|
| 0 | Contract and existing skeleton: `doc/RUST_ARCHITECTURE.md`, this matrix, `rust/crates/xcmcp-core/`, `rust/crates/xcmcp-plugin/` | `cargo metadata`; `cargo check`; no C++ behavior changes. Skeleton compile is not a product gate. |
| 1 | Core and tool catalogs: `xcmcp-core`; catalog adapters in `xcmcp-ide-tools` and `xcmcp-workspace` | Compare exact 30 + 62 tool names and schemas with C++ catalogs. |
| 2 | MCP protocol: `rust/crates/xcmcp-mcp/` | Exercise initialize, ping, list/call, protocol errors, notification omission and batch semantics; confirm notification-only requests map to an empty body for transport to answer 202. |
| 3 | HTTP and instance transport: `rust/crates/xcmcp-transport/` | Loopback/port/health/Host/Origin/instance/project guards and two-IDE identity/discovery checks match current behavior. |
| 4 | Unsafe host/UI adapter: `rust/crates/xcmcp-host-win/` | Only measured ABI branches; real XCGUI/MSVC link; UI-thread affinity, queued cancellation and bounded unload show no host call after shutdown. |
| 5 | Workspace domain, sessions and tools: `rust/crates/xcmcp-workspace/` | Session isolation/history/undo/redo, paths, encoding, dry-run, writes and process cleanup pass applicable C++ baseline regressions. |
| 6 | Live IDE tools: `rust/crates/xcmcp-ide-tools/` | All 30 schemas/results and required UI routing match baseline; no unverified ABI calls. |
| 7 | Plugin exports, lifecycle, composition and build selection: `rust/crates/xcmcp-plugin/` plus `dll/build.ps1`/package/audit scripts | x64 IDE loads all four exports; init/exit/re-init is clean, there is one listener, and package/binary audit selects the intended DLL. |
| 8 | Rust cutover only after all preceding gates: composition/build selector defaults to Rust | Run relevant native acceptance for 92/92 tools, schemas, MCP/HTTP, sessions, host lifetime and package; retain C++ rollback selection for the agreed window. |
| 9 | Retire C++ implementation only after accepted Rust-only release | Rollback window closed, no selector consumer, release evidence retained. |

For each slice C++ remains the executable baseline; compare externally visible behavior, not implementation shape. Start a consumer only after the owning crate's interface is stable in `xcmcp-core` or its designated owning crate.

## File ownership and consumers

| Files | Owner during migration | Consumer / compatibility rule |
|---|---|---|
| `doc/RUST_ARCHITECTURE.md`, `doc/RUST_MIGRATION_MATRIX.md` | architecture-contract producer; change only through a coordinated contract update | every Rust consumer |
| `rust/Cargo.toml`, `rust/crates/xcmcp-core/**` | core contract owner | all Rust crates; API changes coordinated before consumers adapt |
| `rust/crates/xcmcp-plugin/**` | ABI export symbols, lifecycle and composition owner | IDE loader and Rust composition root; no unsafe host adapter implementation |
| `rust/crates/xcmcp-mcp/**` | MCP/JSON-RPC owner, independent of HTTP | `ToolRegistry` and transport composition |
| `rust/crates/xcmcp-transport/**` | HTTP/health/instance owner | MCP request handler and `bridge/instances.py` compatibility behavior |
| `rust/crates/xcmcp-host-win/**` | unsafe XCGUI/funSet/Win32 and UI-thread adapter owner | `xcmcp-plugin`, `xcmcp-ide-tools`, `xcmcp-workspace` via safe interfaces |
| `rust/crates/xcmcp-ide-tools/**` | 30 live tool behavior owner | MCP registry and safe host adapters |
| `rust/crates/xcmcp-workspace/**` | workspace domain/session and 62 tool behavior owner | MCP registry and shared core/host interfaces |
| `src/plugin.cpp`, `src/plug_abi.*` | existing C++ baseline owner, unchanged during Rust migration | C++ baseline and ABI evidence |
| `src/http.*`, `src/instance.*`, `src/mcp.*`, `src/json.*` | existing C++ baseline owners, unchanged during Rust migration | baseline tests and HTTP clients |
| `src/tools.cpp`, `src/dialogs.*`, `src/mcp_log.*`, `src/xcgui_min.h` | existing C++ baseline owners; `src/tools.cpp` also owns current 30-tool schemas | IDE host, 30 tool consumers and tests |
| `src/workspace.cpp`, `src/workspace_*.cpp`, `src/workspace_catalog.hpp` | existing C++ baseline owners; catalog owns current 62 workspace schemas | workspace clients and tests |
| `dll/build.ps1`, `dll/package.ps1`, `dll/verify-native.ps1`, `dll/verify.py` | build/release owner for the C++ default and the separate Rust candidate | local build and package pipeline |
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

## Evidence and remaining release requirements

**C++ remains the production default.** The [default Rust release](rust-migration/IMPLEMENTATION_STATUS.md#packaged-release-on-a-private-desktop) passed 18 scenarios with 199 calls in an isolated IDE. All 92 tools had a successful non-dry-run call. The same DLL passed seven single-DLL checks and the binary audit and was packaged separately. The [private dialog checks](rust-migration/IMPLEMENTATION_STATUS.md#what-the-private-ide-run-verified) verified text, Unicode truncation and closure for visible Win32 and XCGUI dialogs. Rust 1.75.0 passed the all-features workspace tests and built the x64 release DLL. `xc_probe_cmd` supports [three read-only pane queries](rust-migration/PROBE_EVIDENCE.md#read-only-pane-query-in-rust). Types 20 and 21 remain blocked. The reset ran only on an idle private IDE with a zero counter.

With the opt-in `ide-acceptance` feature, load, UI work and normal unload ran on the same thread, and event-11 callback entries and returns balanced. The default Rust release now opens the [output pane](rust-migration/LOG_PANE_DESIGN.md) at startup. The private IDE capture shows the selected tab and live request summaries.

`2ea7ed1` includes the `ModuleLease` fix (`b6cb6d9`). After the subsequent `complete_init` fix, the [integrated DLL harness](rust-migration/IMPLEMENTATION_STATUS.md#integrated-dll-lifecycle) passed all scenarios, including immediate loader release after a failed exit and an owner-thread retry. The separate [failed-return test](rust-migration/HOST_EXIT_EVIDENCE.md#measured-normal-and-failed-exits) recorded a single exit call with no IDE retry after an injected failure following cleanup.

The measured ABI is for IDE 3.3.9 x64 and does not authorize calls beyond its documented verified branches. The current DLL explicitly disables token authentication despite retained token metadata.
