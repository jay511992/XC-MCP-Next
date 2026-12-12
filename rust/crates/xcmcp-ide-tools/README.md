# Live IDE tools

`xcmcp-ide-tools` owns the 30 `xc_*` names and their MCP schemas. The published inventory in `src/catalog.json` is checked against `tests/fixtures/live_tool_inventory.json` and the C++ migration manifest, including descriptions and exact schema values.

## Current boundary

Catalog discovery and deterministic argument refusals work offline. A valid request that needs the IDE, its panes, the running service, or its project returns an explicit host-unavailable tool error; it does not claim the request succeeded. This is an intentional intermediate boundary until the audited host API is integrated.

The current `xcmcp-host-win` candidate exposes only `HostContext::{dispatch_ui(operation, ToolContext), pane_handle(pane_id, ToolContext), log(message), main_window(ToolContext)}`. This crate does not depend on that worktree or invent missing adapter methods.

## Host capabilities needed before activation

The rows below are required safe capabilities, not proposed method names or signatures. The host crate owner should publish the stable typed operations and their result/error contracts before this crate consumes them. `pane_handle` alone is insufficient: `xcmcp-ide-tools` must not call XCGUI or `funSet` itself. Service lifecycle belongs to the runtime/transport boundary; filesystem and module-root policy must be owned by the interface that validates and performs those operations.

| Tools | Safe host/runtime operations needed |
|---|---|
| `xc_status`, `xc_get_project`, `xc_parse_status`, `xc_reset_parse_count`, `xc_server`, `xc_ide_log` | Live process/project snapshot; parse counter read and guarded reset; MCP service status/control; UI log append. `xc_server` needs the transport/service control boundary, not an IDE ABI call. |
| `xc_save_all`, `xc_build`, `xc_menu_cmd`, `xc_get_output`, `xc_get_dialogs`, `xc_editor_get`, `xc_editor_set`, `xc_read_file` | UI-thread save and compile/menu dispatch; bounded output-pane snapshot; read-only current-dialog snapshot with deadline and truncation diagnostics; editor path/buffer snapshot; project-scoped file read/write with encoding preservation and explicit outside-project policy. `xc_editor_set` writes disk and must not be presented as an in-memory editor update. |
| `xc_new_file`, `xc_add_file`, `xc_add_dir_files`, `xc_list_projects`, `xc_open_in_ide`, `xc_tree_probe` | Current project root; bounded project discovery and directory enumeration; path-safe file creation/read/import/open; file-system tree view. Do not use the crash-prone XTree traversal path recorded in `doc/abi.md`. |
| `xc_symbol`, `xc_goto_function`, `xc_list_functions` | Audited symbol lookup (type 3/4), current-editor location and cursor movement; project file reads for function scanning. |
| `xc_module_info`, `xc_module_list`, `xc_module_search`, `xc_module_add`, `xc_module_remove`, `xc_module_create` | Audited module-info lookup (type 17); bounded module-root/catalog snapshots; safe `.xcproj` module read/update; constrained module file creation and optional project import. |
| `xc_probe_cmd` | An explicitly bounded probe operation that preserves the verified-only default (`cmd_id` 20/21), requires the exact second confirmation for unverified IDs, stays on the IDE UI thread, and reports timeout/outcome-unknown correctly. |

Host-backed operations must preserve UI-thread affinity, cancellation/deadline semantics, stale-host detection, operation-specific retry safety, and output limits. Save/build commands report dispatch, not compilation success. Dialogs remain read-only. Before wiring these groups, the host owner must publish safe result types and operation-specific timeout/truncation behavior; a generic operation string alone is not evidence that a particular adapter operation exists.

## Offline verification

From `rust/`, run:

```powershell
cargo test -p xcmcp-ide-tools --offline
```

The tests compare all 30 names, descriptions and schema values to the checked-in C++ inventory and replay deterministic JSON-RPC/error-envelope fixtures without launching the IDE. They do not establish IDE behavior or Rust/C++ host parity.
