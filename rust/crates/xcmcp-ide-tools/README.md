# Live IDE tools

`xcmcp-ide-tools` owns the 30 `xc_*` names and their MCP schemas. The canonical raw JSON inventory is shared from `xcmcp-core/src/live_catalog.json` and checked against `tests/fixtures/live_tool_inventory.json` and the C++ migration manifest, including descriptions and exact schema values.

## Runtime boundary

Create `LiveTools::new()` for catalog and offline filesystem use, or compose
`LiveTools::with_host(Arc<dyn xcmcp_host_win::HostContext>)` in the plugin
runtime. Every IDE/XCGUI operation then goes through the host's `ToolContext`
and `UiDispatcher`; this crate never receives a raw XCGUI pointer.

Filesystem handlers implement bounded UTF-8 reads, BOM/CRLF-preserving atomic
writes, project discovery, source function scanning, tree listing, new-file
creation, and module XML edits. Project-scoped paths require a host project
snapshot unless `allowOutsideProject=true` is explicitly supplied. New source
files receive the C++ BOM/CRLF defaults; an existing empty source file keeps no
BOM or CRLF, just like any other existing file. Function scans read in 64 KiB
chunks, checking the tool context before and after each read, and use a linear-
time filter matcher with bounded cancellation checks. A project snapshot error
falls back to `XC_IDE_ROOT` module roots only when the host reports
`HostUnavailable`; cancellation and deadlines propagate to the caller.

The current plugin composition has no `UiDispatcher`. As a result, every
otherwise-supported IDE call (project/editor/output snapshots, symbol and
module lookup, logging, imports, save, and menu commands) returns
`HostUnavailable` at runtime until the real IDE-thread dispatcher is
composed. The filesystem portions run only after their required paths are
available; `xc_new_file`, for example, needs the active project directory
before it can create the file.

Several C++ results also require capabilities the typed boundary does not
publish. These calls stay unavailable rather than returning partial fields,
offline data, or fabricated success:

| Tool(s) | Missing safe capability and effect |
|---|---|
| `xc_status` | A composed process/transport snapshot, plugin/IDE handle values, and MCP-log counters are not available from `HostContext`; the complete C++ status object cannot be produced. |
| `xc_parse_status`, `xc_reset_parse_count` | There is no image-identity-guarded API for the parse-count RVA. Reading status and writing zero are both unavailable. |
| `xc_server` | Server lifecycle belongs to transport/runtime composition, not this host API; start, stop, and status are not performed here. |
| `xc_get_dialogs` | The validated XCGUI export/signature set and bounded dialog-reader lifecycle are not available; dialog discovery remains unavailable. |
| `xc_probe_cmd` | The host API deliberately has no arbitrary `funSet` operation or payload dump. The handler still enforces the C++ `cmd_id` range `1..21`, the verified-only default (`20`/`21`), and the exact `allow_unsafe=true` plus `confirm=I-UNDERSTAND-THE-RISK` gate; an authorized probe still returns `HostUnavailable`. |
| `xc_build` | The C++ response includes raw `hMainFrame` and `hwnd` fields, which the safe API cannot expose. No build result is returned with missing fields. |
| `xc_symbol` | Named lookups are wired through `HostContext::symbol` and return all six numeric and three string fields for both lookup forms. The C++ no-name response includes opaque `hEle`, which the safe API cannot represent, so no-name requests remain unavailable. |
| `xc_goto_function` | Symbol lookup alone cannot move the caret; no measured caret-movement API exists, so the handler cannot claim navigation. |
| `xc_read_file`, `xc_editor_set` | Known project and module-library roots can be used for path validation, but the plugin-directory root is not exposed. To access outside those known roots, pass `allowOutsideProject=true`; this matches the explicit C++ opt-out but is narrower than C++'s default allowed-root set. |
| `xc_module_list`, `xc_module_search`, `xc_module_create` (`location=main`/`dev`) | The host API does not expose the IDE installation root. This implementation can discover `data/XC-Module*` only from `XC_IDE_ROOT`; when it is unset or has no `data` directory, library scanning/creation returns `HostUnavailable` instead of an empty result or guessed path. |

Output clearing remains read-only and reports `cleared:false`, matching the
established safety rule that `XEdit_SetText` is destructive. Once composed,
`xc_save_all`, `xc_menu_cmd` and import/open operations report dispatch or
import acceptance only, not save/build completion. A timeout or cancellation
racing a mutating host call keeps the host adapter's `OutcomeUnknown` retry
safety; callers should read back project/output state before retrying.

## Verification

From `rust/`, run:

```powershell
cargo fmt --all -- --check
cargo test -p xcmcp-ide-tools --offline
cargo clippy -p xcmcp-ide-tools --all-targets --offline -- -D warnings
```

The tests compare all 30 names, descriptions and schemas to the checked-in C++
inventory and replay deterministic MCP/error-envelope fixtures without
launching the IDE. They do not establish behavior inside a real IDE; that
requires composing a dispatcher and loading the produced plugin.
