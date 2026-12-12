# Live IDE tools

`xcmcp-ide-tools` owns the 30 `xc_*` names and their MCP schemas. The canonical raw JSON inventory is shared from `xcmcp-core/src/live_catalog.json` and checked against `tests/fixtures/live_tool_inventory.json` and the C++ migration manifest, including descriptions and exact schema values.

## Compose host and runtime operations

Use `LiveTools::new()` for the offline catalog/filesystem subset,
`LiveTools::with_host(host)` for host operations without process controls, or
`LiveTools::with_host_and_runtime(host, runtime)` for the complete live-tool
composition. The plugin uses the third constructor. XCGUI and `funSet` work
cross the typed `HostContext` boundary; runtime status and HTTP lifecycle cross
`LiveRuntime`. Raw callable pointers never enter this crate.

The installed plugin dispatcher marshals calls to the IDE UI thread. Cancellation
and deadlines still propagate. If a mutating call starts before cancellation,
the result stays `OutcomeUnknown`; read back host/project state before retrying.

## Paths and file behavior

Project-scoped paths require a current project snapshot unless
`allowOutsideProject=true` is supplied. Module roots use a valid explicit
`XC_IDE_ROOT` override first, then `xcmcp_host_win::host_paths()` from the actual
process executable and loaded plugin module; module scanning no longer depends
on that environment variable. New source files receive the C++ BOM/CRLF
defaults. An existing empty source file keeps no BOM or CRLF. Function scans
read in 64 KiB chunks and check cancellation during input and matching.

Filesystem handlers provide bounded UTF-8 reads, BOM/CRLF-preserving atomic
writes, project discovery, source function scanning, tree listing, new-file
creation, and module XML edits. `xc_tree_probe` remains the filesystem-view
fallback: direct XTree traversal is excluded because the documented first-child
path has a reproducible access violation.

## Implemented live responses and remaining evidence

| Tool | Current behavior |
|---|---|
| `xc_status` | Composes typed host diagnostics with actual transport state and bounded transcript counters. Numeric `funSet`/`hMainFrame` and current-editor `hEle` values exist only to preserve diagnostic JSON; they are not callable handles. |
| `xc_parse_status`, `xc_reset_parse_count` | Read/reset `0x4B83EC` only when the current x64 image matches `ts=69DB26DC,image=597000` and its live memory page passes bounds/allocation/protection checks. A refused reset returns the C++ `{ok:false,wrote:false,error,ideImage,note}` shape; write/readback uncertainty is `OutcomeUnknown`. The reset has not been invoked against the user's IDE. |
| `xc_server` | Uses its owned transport generation. Stop only requests listener shutdown from the request worker; it never joins itself. Restart retains old worker ownership for the plugin lifecycle owner to join at shutdown. |
| `xc_build` | Posts F7 and preserves numeric `hMainFrame`/`hwnd` diagnostics plus the C++ response fields. `ok` means the message was dispatched, not that compilation succeeded. |
| `xc_symbol` without `name` | Returns the C++ hint, current file, and numeric `hEle` diagnostic identity when an editor is open. |
| `xc_goto_function` | Performs the type-3 symbol lookup, active-editor lookup, and `XEdit_SetCurPosEx` call from the C++ path. The checked-in C++ functional fixture expects `moved=true`; Rust still needs the same real-IDE acceptance pass. |
| `xc_get_dialogs` | Reads same-process popups through the host's registered UI dispatcher. Native `#32770` controls and measured XCGUI control APIs are bounded; XMsg's private body is read only when the exact XCGUI PE identity, instruction bytes, object registry identity, and string bounds match. Rust has an isolated native-dialog message-loop test; its XCGUI body and full IDE behavior still need controlled IDE acceptance. |
| `xc_probe_cmd` | Applies the C++ range and confirmation preflight but never invokes `funSet`: the `task_plug`/`task_plug_string` payload, results, and side effects are not established. Identify those branches in the exact IDE build before any isolated call is considered. |

Rust does not create the visible `src/mcp_log.cpp` pane. Transport records
accepted HTTP requests in a bounded in-memory summary: at most 4,096 pending
rows, with `mcpLogExchanges` counting accepted exchanges and
`mcpLogDropped` counting rows evicted on overflow. `mcpLogPane` and
`mcpLogVisible` are false, `mcpLogRows` and `mcpLogLines` are zero, and
`mcpLogPending` is the current retained-row count.

`xc_get_output` remains read-only and reports `cleared:false`. The XCGUI
`XEdit_SetText` path is excluded because it is proven destructive; `xc_editor_set`
writes the file while preserving BOM/CRLF instead. `xc_save_all`, `xc_menu_cmd`,
and import/open operations report dispatch or import acceptance, not completed
save/build work.

## Verification

From `rust/`, run:

```powershell
cargo fmt --all -- --check
cargo test -p xcmcp-ide-tools --offline
cargo clippy -p xcmcp-ide-tools --all-targets --offline -- -D warnings
```

Catalog tests compare all 30 names, descriptions, and schemas to the C++
inventory. Focused handler tests cover live result fields, error/cancel
semantics, and no-name symbol response; host-win also reads an isolated native
dialog on a real Windows message loop. The Rust XCGUI dialog path, live IDE
tool behavior, and unload behavior still require controlled IDE acceptance.
