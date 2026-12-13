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
`allowOutsideProject=true` is supplied. Installed module paths come first from
`xcmcp_host_win::host_paths()`; a valid `XC_IDE_ROOT` is the fallback when the
installed path is unavailable. The plugin directory is also an allowed scoped
root, matching the C++ file-read and editor-write rules. Module scanning does
not require `XC_IDE_ROOT`. New source files receive the C++ BOM/CRLF defaults.
An existing empty source file keeps no BOM or CRLF. Function scans read in 64
KiB chunks and check cancellation during input and matching.

Filesystem handlers provide bounded UTF-8 reads, BOM/CRLF-preserving atomic
writes, project discovery, source function scanning, tree listing, new-file
creation, and module XML edits. `xc_tree_probe` remains the filesystem-view
fallback: direct XTree traversal is excluded because the documented first-child
path has a reproducible access violation.

## Implemented live responses and acceptance scope

The plugin registers 30 live and 62 workspace schemas, checked against the C++
catalogs. The [private IDE run](../../../doc/rust-migration/IMPLEMENTATION_STATUS.md)
recorded 198 calls in 18 scenarios. Each of the 92 tools had at least one
successful non-dry-run call, including a nested IDE build and program execution.

| Tool | Current behavior |
|---|---|
| `xc_status` | Reports the combined registry size (92 in the plugin, 30 for live tools alone), module cache hits and misses, typed host diagnostics, transport state and transcript counters. Numeric `funSet`/`hMainFrame` and current-editor `hEle` values exist only to preserve diagnostic JSON; they are not callable handles. The transcript pane is opt-in and remains disabled in the default build. |
| `xc_parse_status`, `xc_reset_parse_count` | Read/reset `0x4B83EC` only when the current x64 image matches `ts=69DB26DC,image=597000` and its live memory page passes bounds/allocation/protection checks. A refused reset returns the C++ `{ok:false,wrote:false,error,ideImage,note}` shape; write/readback uncertainty is `OutcomeUnknown`. The private IDE test wrote zero to an idle zero counter and confirmed it by readback. The nonzero case used owned memory. |
| `xc_server` | Uses its owned transport generation. Stop only requests listener shutdown from the request worker; it never joins itself. Restart joins the old accept thread before rebinding (including explicit ports); completed retired workers are reaped during normal status/start progress, with final unload joining any remaining workers. |
| `xc_build` | Posts F7 and preserves numeric `hMainFrame`/`hwnd` diagnostics plus the C++ response fields. `ok` means the message was dispatched, not that compilation succeeded. |
| `xc_symbol` without `name` | Returns the C++ hint, current file, and numeric `hEle` diagnostic identity when an editor is open. |
| `xc_goto_function` | Performs the type-3 symbol lookup, active-editor lookup and `XEdit_SetCurPosEx` call. Check `moved` to distinguish caret movement from a successful lookup. The C++ functional fixture expects `moved=true`. |
| `xc_get_dialogs` | Reads same-process popups through the host's registered UI dispatcher. Native `#32770` controls and measured XCGUI control APIs are bounded; XMsg's private body is read only when the exact XCGUI PE identity, instruction bytes, object registry identity, and string bounds match. The private IDE `--dialogs` run verified full and truncated text, repeated reads and an empty list after closing each popup. |
| `xc_probe_cmd` | Only `cmd_id=6` with `arg0` 1001, 1012 or 1101 is supported. The read-only pane query requires `allow_unsafe=true` and `confirm="I-UNDERSTAND-THE-RISK"`. Static inspection of the IDE build confirms types 20/21 enqueue plugin callbacks 13/14; type 21 dereferences the C++ tool's null UTF-16 payload when the queue is active, and type 20 also forwards null. These calls can crash the IDE or invoke installed-plugin handlers; do not run either type. Other command IDs are rejected. |

The transcript pane has an opt-in `log-pane` configuration; the default build
does not register its event-11 handler or create the pane. The
`ide-acceptance` configuration was visually inspected in a disposable private
IDE: the selected `MCP 输出` tab and request metadata were visible without
overlapping the editor or neighboring UI. The run observed balanced event-11
callback counts on the normal exit path. See
[`LOG_PANE_DESIGN.md`](../../../doc/rust-migration/LOG_PANE_DESIGN.md).

When the pane is disabled, its pane/queue fields remain false or zero; when
enabled, they report actual pane/queue state. `mcpLogExchanges` counts HTTP
responses handed to the response writer, including framing-error responses,
not responses confirmed received by a peer.

`xc_get_output` reads the complete pane before applying `tailLines` and
`maxChars`, matching C++ tail behavior. Host reads are capped at 32 Mi UTF-16
units; `maxChars <= 0` means no response-character cap, and truncation avoids
splitting a UTF-8 character.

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
dialog on a real Windows message loop. After the `complete_init` race fix,
the private IDE run passed with load, UI work and normal unload on the same
thread. The [integrated DLL harness](../../../doc/rust-migration/IMPLEMENTATION_STATUS.md#integrated-dll-lifecycle)
explicitly retried cleanup on the owner thread. The private IDE did not retry
when the acceptance DLL returned failure after cleanup.
