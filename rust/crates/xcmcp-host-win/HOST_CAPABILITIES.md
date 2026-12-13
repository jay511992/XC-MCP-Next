# Windows host capabilities and evidence

`HostContext` is a safe typed surface; it exposes no callable host pointer or
raw XCGUI handle. `HostElement` and `MainWindow` are opaque null-check-only
tokens; no operation accepts a retained token as a handle. IDE/XCGUI UI work
runs through `UiDispatcher`; the bounded parse-count image checks use
`ReadProcessMemory`/`WriteProcessMemory` directly from host-win instead of
calling the IDE UI. Numeric identities in
`HostDiagnostics`, `EditorIdentity`, and `BuildResult` preserve diagnostic JSON
fields only; they are not accepted back as callable handles.

The current Rust plugin calls `UiThreadDispatcher::install` during its init
callback and passes that dispatcher to `HostContextHandle`. Transport metadata
also uses the live host adapter. This makes host calls executable in the Rust
composition; it does not establish that the IDE unload callback runs on the
owner thread or that production DLL replacement is safe.

## Install and stop the UI dispatcher

Call `UiThreadDispatcher::install` from the plugin initialization thread with
the validated `HostHandles`. It obtains the native HWND through the measured
XCGUI adapter, confirms that the HWND belongs to the current process and thread,
and creates a message-only window only after those checks pass. It returns the
trait object for `HostContextHandle` plus a distinct lifecycle handle:

```rust
let (dispatcher, ui_shutdown) = UiThreadDispatcher::install(&handles)?;
let host = HostContextHandle::new(handles, Some(dispatcher));

// On the owning UI thread, outside a dispatcher callback:
ui_shutdown.shutdown()?;
host.invalidate();
```

Shutdown is **owner/UI-thread-only**. A call from any other thread returns
`HostUnavailable` with `IDE UI dispatcher shutdown must run on its owning UI
thread` before changing the shutdown state, cancelling queued callers, or
destroying the window. On the owner thread, `DestroyWindow` runs synchronously,
and shutdown returns only after the dispatch window's
`WM_NCDESTROY`/`DefWindowProcW` WndProc stack has unwound. A null HWND alone
is not the completion condition.

If shutdown is called reentrantly from a dispatcher callback on the owner
thread, it closes the queue and cancels queued callers but returns
`HostUnavailable` (`UI dispatcher shutdown must finish after the active callback
unwinds`) without destroying the window. Retry only after that callback and its
WndProc have returned, then wait for that successful owner-thread call before
unloading. A successful shutdown therefore means no dispatcher WndProc code
from this DLL remains on the owner thread's stack.

The measured IDE ABI identifies `OnExitPlug`/`OnPlugExit`, but neither
`doc/abi.md` nor the checked-in exit-entry source establishes that the host
invokes them on the UI thread. Static inspection of the local IDE build
(`ts=69DB26DC,image=597000`) found its loader ignores an exit callback result
and calls `FreeLibrary` immediately. The Rust plugin takes one additional
module reference when exit cleanup fails or failed initialization still owns
resources, keeping dispatcher and worker code resident after a loader releases
its reference. The isolated loaded-DLL harness confirms the production
`OnPlugExit` entrypoint can retry cleanup on the owner thread; the inspected IDE
has no proven second-call path. Without that retry, resources remain in
`Closing`. The failure-only module reference stays pinned until process exit,
even after a retry succeeds, because code cannot safely unload its module while
the cleanup callback is still returning. A clean first-call owner-thread exit
does not take the pin. The static `FreeLibrary` evidence describes the inspected
C++ IDE exit path, not its handling of failed initialization.
The normal direct caller path is after `XRunXCGUI` returns, but runtime init and
exit thread IDs have not been measured. Do not enable production replacement
until controlled IDE acceptance records those IDs and confirms successful
owner-thread cleanup.

Dispatch calls run inline on the UI thread or post to its message queue from a
worker. At most 32 requests may be queued; a full queue returns
`HostUnavailable`. The `UiDispatcher::dispatch` callback is `Send` so the
borrowed operation can be accessed safely on the UI thread. The compatibility
`HostContext::dispatch_ui` path accepts non-`Send` callbacks only when already
on the UI thread; worker callers that need marshalling should use
`dispatch_ui_send`.

Queued work is removed on cancellation, deadline expiry, or shutdown before
its callback starts. A callback that has begun is allowed to finish; the
dispatcher keeps its caller blocked so the borrowed operation cannot outlive
its stack frame. If cancellation or a deadline expires after it starts, the
result is `Cancelled` or `TimedOut` with `OutcomeUnknown`. `deadline: None`
continues to mean cancellation-only. Owner-thread shutdown rejects new work,
wakes queued callers, and destroys the message-only window synchronously;
off-thread shutdown is rejected before teardown. A reentrant shutdown returns
`HostUnavailable`; retry on the owner thread only after the callback and WndProc
unwind.

The Windows message-loop tests exercise inline dispatch, worker marshalling,
queued cancellation/deadline, queued shutdown, the 32-request limit, timeout
after a started callback, off-thread shutdown rejection without teardown,
owner-thread queued cancellation, and reentrant shutdown followed by retry only
after WndProc unwind. They assert that owner-thread shutdown returns with no
dispatcher WndProc frame active. These tests use real Win32 windows and
`GetMessageW`/`DispatchMessageW`, not a fake dispatcher.

## Live health metadata

`HostContext::metadata` reads the checked numeric HWND plus current project
file, directory, and name together in one UI dispatch. Composition can map
these values to `xcmcp_transport::HostMetadata`; the HWND is a `u64` solely for
health/instance metadata and is not accepted as a callable host or tool-result
handle. `HostContext::project` and `HostContext::main_window` remain dispatched
through the same installed dispatcher.

`host_paths()` returns `HostPaths { ide_root, plugin_file }`: `ide_root` is the
current executable's parent directory and `plugin_file` is the loaded module
containing host-win. Rust module-library discovery prefers these actual
process/module paths, falls back to a valid `XC_IDE_ROOT`, and does not require
the environment variable when installed paths are available.

`ToolContext::deadline` is optional: `None` means the call has no deadline and
still observes cancellation; `Some(instant)` adds deadline enforcement. The
live-tool consumer should use the typed calls below and keep its filesystem and
project/module file operations on the workspace/filesystem boundary.

## Implemented from measured calls

| Safe API | Evidence and exact operation | Limit |
|---|---|---|
| `project` | `doc/abi.md` type 8: `getProject`; copies the three borrowed UTF-16 outputs (`name`, project file, directory) immediately. | Current active project only; no named-project query. |
| `symbol` | `doc/abi.md` types 3 and 4: measured name and path+line lookups and 64-bit record offsets; strings are probed/copied immediately with `ReadProcessMemory`. | No `getSymbolEx` call without both path and name. |
| `active_editor` / `active_editor_snapshot` | `doc/abi.md` type 16: current file path and editor element; the snapshot form copies the path and reads text in the same UI dispatch. | No arbitrary-file editor lookup (the measured query only reliably accepts full path, but this API is current-editor only). |
| `editor_text(pane_id, ...)` | `src/xcgui_min.h` declares `XEdit_GetLength`, `XEdit_GetText`, and `XEdit_GetRowCount`; `doc/abi.md` records successful full-text reads. Pane lookup and text read are one UI dispatch. | Read-only and bounded by `max_chars`; no set-text API because `XEdit_SetText` is verified destructive/corrupting. |
| `pane_handle` | `doc/abi.md` type 6 `getHELE`, with the documented pane-ID range. | Handle remains opaque and can only be consumed by safe APIs in this crate. |
| `log` | `doc/abi.md` type 2 `debug_addString`; passes a temporary NUL-terminated UTF-16 buffer during a synchronous host call. | Requires UI dispatcher; text is appended, not persisted as a durable log contract. |
| `module_info` | `doc/abi.md` type 17, path / file-name / module+author inputs and eight returned strings. | Does not imply the filesystem module listing/search APIs are IDE calls. |
| `import_file` | `doc/abi.md` type 12: full path in `v[0]`, open flag in `v[1]`; call result is not assumed transactional. | Re-import can duplicate project nodes. Failures after a possible start are `OutcomeUnknown`; read back project state before retry. |
| `send_menu_command` | `doc/abi.md` §9 and `src/tools.cpp`: direct child scan, `XC_IsHELE`, object type 31, `XEle_SendEvent` event 59; allowlisted IDs SaveAll `0x16E`, Build `0x171`, Rebuild `0x174`, BuildAll `0x172`. | UI-thread only; event acceptance means dispatched, not that a build completed. |
| `build` | `src/tools.cpp` posts F7 `WM_KEYDOWN`/`WM_KEYUP`; Rust validates the XCGUI HWND with `IsWindow` and current-process ownership, then returns `hMainFrame`/`hwnd` only as numeric diagnostic identities. | Asynchronous; the response preserves C++ `status`, `action`, `channel`, `mainFrameIsWindow`, `compiled`, and note/error fields, but queue acceptance is not build completion. |
| `main_window` | `src/plug_abi.cpp` and `doc/abi.md` §9: convert XCGUI frame with `XWnd_GetHWND`, validate `IsWindow` and current-process ownership. | Only obtainable by dispatch-routed `HostContext::main_window`. |
| `diagnostics` | Copies the init version, numeric `funSet`/`hMainFrame`, PE tag, and parse-count write gate through the UI dispatcher. | Numbers preserve C++ status JSON only; they are not callable pointers. |
| `parse_count_status` / `reset_parse_count` | `src/tools.cpp` §18.9: only the x64 image tagged `ts=69DB26DC,image=597000` may use RVA `0x4B83EC`; PE header, image-size, committed-region, allocation-base, and writable-page checks precede access. Reset revalidates the image/page immediately before `WriteProcessMemory`, then reads back the value. | Wrong-image or non-writable pages refuse without mutation. Write, readback, or post-write cancellation uncertainty is `OutcomeUnknown`; tests use an injected owned-memory boundary, not the user's IDE. No reset was invoked during this phase. |
| `dialogs` | `src/dialogs.cpp` and `test/dialogs_host.cpp`: enumerate same-process top-level popups on the registered IDE desktop, then read native controls or XCGUI controls on the IDE UI thread. Rust reuses the installed UI dispatcher rather than creating a second reader window. The private XMsg body adapter requires XCGUI tag `ts=69DD049C,image=3A3000`, the measured `XObj_GetType` instruction bytes, live registry identity, and bounded string metadata. | Native `#32770` dialogs are covered by a private-desktop Win32 test. The C++ dialog fixture remains the baseline for XCGUI modal bodies, timeout and race cases; the Rust XCGUI path still needs controlled IDE acceptance. Unsupported XCGUI layouts return a diagnostic without exposing stale text. |
| `active_editor_identity` | `src/tools.cpp`'s no-name `xc_symbol` response copies current path and returns `hEle` as a numeric diagnostic identity. | The number is read-only JSON data and cannot be used to call XCGUI. |
| `goto_function` | `src/tools.cpp` resolves type 3, gets the active editor (type 16), then calls `XEdit_SetCurPosEx` with the returned line and column; Rust returns all symbol fields, `moved`, and the fallback note. | The C++ functional fixture asserts `moved`; the Rust call still needs real-IDE acceptance. |

The `XCGUI` declarations and calling convention used here are the checked-in
`src/xcgui_min.h` declarations, corroborated by the documented tested paths.
Exports are resolved from the IDE's already-loaded `XCGUI.dll`, so host-win
tests do not require that IDE DLL to be installed on the test machine. Host-owned
strings and records are copied through `ReadProcessMemory`, so an invalid or
stale borrowed address is an error rather than an unchecked dereference.

## Live-tool mapping (30 names)

The list follows `src/tools.cpp` and the accepted migration matrix. “Host API”
means a typed operation exists; live host calls run through the dispatcher
installed by the current plugin composition. Filesystem-only work does not
need a host API.

| Tools | Required operation / status |
|---|---|
| `xc_status` | Process/transport health and response counts come from plugin/transport; host diagnostics and image-protection state come from host-win. Rust has no visible IDE transcript pane: `mcpLogPane=false`, `mcpLogVisible=false`, `mcpLogRows=0`, `mcpLogPending=0`, `mcpLogLines=0`, and `mcpLogDropped=0`; `mcpLogExchanges` counts HTTP responses handed to the response writer. |
| `xc_parse_status`, `xc_reset_parse_count` | Host-win checks the measured PE identity and live page protection before accessing RVA `0x4B83EC`; tools preserve the C++ parsing/warning and reset success/refusal fields. The reset branch is implemented but has not been invoked against the user's IDE. |
| `xc_get_project` | `project` (documented type 8). |
| `xc_ide_log` | `log` (documented type 2). |
| `xc_get_output` | Reads a complete output-pane snapshot from `editor_text_full(1101)`/fallback `(1012)`, bounded to 32 Mi UTF-16 units, then applies tail-line and response limits. Clear remains unsupported because `XEdit_SetText` corrupts/writes the file. |
| `xc_get_dialogs` | Implemented in host-win: bounded same-process dialog discovery, native control reads, documented XCGUI control reads, and a version-guarded XMsg body adapter all run on the registered IDE UI thread. The native-dialog path has an isolated Rust message-loop test. Rust's XCGUI/private-layout behavior still needs its controlled IDE acceptance pass. |
| `xc_editor_get` | `active_editor_snapshot`; unavailable until UI dispatch. |
| `xc_editor_set` | The established tool writes the file while preserving BOM/CRLF; it does not mutate an IDE editor buffer. Host-win does not take filesystem ownership. |
| `xc_symbol` | `symbol` (types 3/4); a no-name call uses `active_editor_identity` and preserves `current_file` plus numeric `hEle`. |
| `xc_goto_function` | `goto_function` performs the C++ type-3 lookup, active-editor lookup, and `XEdit_SetCurPosEx` call. The matching C++ real-IDE fixture asserts `moved`; run Rust through that same acceptance path before treating it as accepted. |
| `xc_tree_probe` | Current implementation is filesystem-view fallback. The direct XTree first-child path has a documented reproducible access violation; no XTree call is exposed. |
| `xc_list_functions` | Filesystem/source parsing only; no host ABI call. |
| `xc_read_file`, `xc_list_projects` | Filesystem operations only. |
| `xc_add_file`, `xc_add_dir_files`, `xc_open_in_ide`, `xc_new_file` | File creation/enumeration is filesystem behavior; project inclusion/open uses `import_file` where applicable. Caller must marshal and read back after uncertain outcomes. |
| `xc_build`, `xc_save_all`, `xc_menu_cmd` | Build posts F7 and preserves numeric diagnostic fields; save/menu commands use the allowlisted direct-child menu path. Unsupported arbitrary menu IDs or guessed command types are rejected. |
| `xc_module_info` | `module_info` (documented type 17). |
| `xc_module_list`, `xc_module_search`, `xc_module_add`, `xc_module_remove`, `xc_module_create` | Filesystem/XML module-library operations in `src/tools.cpp`; no IDE host call to add here. |
| `xc_server`, `xc_probe_cmd` | `xc_server` is implemented by plugin/transport runtime, not host-win; request-worker stop only requests shutdown, restart joins the old accept thread before rebinding, and completed retired workers are reaped during normal status/start progress. `xc_probe_cmd` preserves input preflight but rejects all execution: type 20/21 enqueue plugin callbacks 13/14, and type 21 reads the C++ tool's null UTF-16 payload when its queue is active. |

### `xc_symbol` record fields

Types 3 and 4 write a 48-byte record inline at `&Data.v[1]` and `&Data.v[2]`,
respectively. `SymbolInfo` maps that record to the established `xc_symbol`
field names as follows:

The requested operation selects the slot: type 3 uses `v[1]`, while type 4
uses `v[2]`; the returned `Data.type` is not used to select it. The first
eight bytes are the `kind` and `line` fields, not a record pointer. The host
return code signals not-found, so a successful result with `kind == 0` and
`line == 0` is still decoded when its `name` pointer is non-null.

| `SymbolInfo` field | `xc_symbol` JSON key | Inline record offset |
|---|---|---:|
| `kind` | `symbol_type` | `0x00` |
| `line` | `lineno` | `0x04` |
| `column` | `col1` | `0x08` |
| `end_column` | `col2` | `0x0c` |
| `extra1` | `extra1` | `0x10` |
| `extra2` | `extra2` | `0x14` |
| `name` | `name` | `0x18` pointer |
| `alias` | `alias` | `0x20` pointer |
| `file` | `file` | `0x28` pointer |

The three string fields are copied from borrowed UTF-16 pointers immediately,
with bounds of 4,096 units for `name` and `alias` and 32,768 units for `file`.

`src/mcp_log.cpp`'s visible transcript pane is separate from `xc_ide_log`: it
binds event 11, creates a pane/editor, then flushes queued lines on the UI
thread. This Rust candidate does not register event 11 and does not create that
pane. Static inspection found that the C++ IDE loader clears its own plugin
event table before exit, but that does not establish any Rust callback
registration or prove teardown of a future XCGUI window callback. Rust
preserves the counters' meaning instead of treating retained memory as a pane:
`mcpLogPending`, `mcpLogLines`, and `mcpLogDropped` stay zero;
`mcpLogExchanges` counts each generated HTTP response handed to the response
writer, including a framing-error response.

## Explicitly unsupported pending evidence or composition

- `xc_probe_cmd` remains blocked because type 21 dereferences the C++ tool's
  null UTF-16 payload when the task queue is active, and both types enqueue
  plugin events 13/14. A future implementation needs a valid payload contract,
  the intended callback ID/recipient, and evidence for installed-plugin effects;
  do not invoke either probe in the IDE.
- `xc_goto_function` follows the existing C++ type-3/editor/caret call path and
  has a real-IDE C++ fixture that expects `moved=true`, but the Rust implementation
  still needs its own live-IDE acceptance pass. `xc_get_dialogs` also needs a
  controlled Rust acceptance pass against the IDE's live native and XCGUI
  dialogs; the C++ fixture and Rust private-desktop test are not that pass.
- Tree traversal is excluded because the documented child traversal crashes.
- Editor writes through XCGUI are excluded because `XEdit_SetText` is proven
  destructive; the safe existing operation writes project files instead.
- Arbitrary `xc_probe_cmd`, undocumented `funSet` types, and arbitrary menu IDs
  are not represented in the safe API.
