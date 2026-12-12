# Windows host capabilities and evidence

`HostContext` is a safe typed surface; it exposes no callable host pointer or
raw XCGUI handle. `HostElement` and `MainWindow` are opaque null-check-only
tokens; no operation accepts a retained token as a handle. Every IDE/XCGUI
action is queued through `UiDispatcher`.
`UiThreadDispatcher::install` now publishes the concrete Windows dispatcher;
`xcmcp-plugin` still passes `None` until the separate composition change wires
it in. Until then, host calls continue to return `HostUnavailable`.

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
destroying the window. The caller must marshal the call to the owner thread and
keep the DLL loaded until shutdown returns `Ok(())`; if it cannot arrange that,
it must fail the unload rather than unload with the dispatcher still installed.
On the owner thread, `DestroyWindow` runs synchronously, and shutdown returns
only after the dispatch window's `WM_NCDESTROY`/`DefWindowProcW` WndProc stack
has unwound. A null HWND alone is not the completion condition.

If shutdown is called reentrantly from a dispatcher callback on the owner
thread, it closes the queue and cancels queued callers but returns
`HostUnavailable` (`UI dispatcher shutdown must finish after the active callback
unwinds`) without destroying the window. Retry only after that callback and its
WndProc have returned, then wait for that successful owner-thread call before
unloading. A successful shutdown therefore means no dispatcher WndProc code
from this DLL remains on the owner thread's stack.

The measured IDE ABI identifies `OnExitPlug`/`OnPlugExit`, but neither
`doc/abi.md` nor the checked-in exit-entry source establishes that the host
invokes them on the UI thread. The current C++ `exitEntry` calls
`tools::shutdownUi()` without an owner-thread check; that C++ path is outside
this crate's scope and is not evidence that off-thread unload is safe. The Rust
plugin composition is still disabled for host UI dispatch (`HostContextHandle`
is constructed with `None`), so real IDE unload behavior has not been accepted.
Before enabling this dispatcher in the plugin, its unload path must prove or
arrange owner-thread shutdown; until then, an off-thread shutdown error is a
hard stop and the DLL must remain loaded.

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
| `post_key_command` | `doc/abi.md` §9: ownership-checked HWND and F7 `WM_KEYDOWN`/`WM_KEYUP` posts for Build. | Asynchronous; queue acceptance is not build completion. |
| `main_window` | `src/plug_abi.cpp` and `doc/abi.md` §9: convert XCGUI frame with `XWnd_GetHWND`, validate `IsWindow` and current-process ownership. | Only obtainable by dispatch-routed `HostContext::main_window`. |

The `XCGUI` declarations and calling convention used here are the checked-in
`src/xcgui_min.h` declarations, corroborated by the documented tested paths.
Exports are resolved from the IDE's already-loaded `XCGUI.dll`, so host-win
tests do not require that IDE DLL to be installed on the test machine. Host-owned
strings and records are copied through `ReadProcessMemory`, so an invalid or
stale borrowed address is an error rather than an unchecked dereference.

## Live-tool mapping (30 names)

The list follows `src/tools.cpp` and the accepted migration matrix. “Host API”
means a typed operation exists; it is still unavailable at runtime until the
real dispatcher is installed. Filesystem-only work does not need a host API.

| Tools | Required operation / status |
|---|---|
| `xc_status` | Process/transport health and MCP-log counters belong to their respective runtime owners; host-win does not synthesize those values. |
| `xc_parse_status`, `xc_reset_parse_count` | Both read/write an IDE module RVA (`0x4B83EC`); unavailable because Rust has no approved image-identity/read-write protection contract for this memory access. |
| `xc_get_project` | `project` (documented type 8). |
| `xc_ide_log` | `log` (documented type 2). |
| `xc_get_output` | `editor_text(1101)`/fallback `(1012)`; unavailable until UI dispatch. Clear remains unsupported because `XEdit_SetText` corrupts/writes the file. |
| `xc_get_dialogs` | Unsupported: `src/dialogs.cpp` dynamically resolves many XCGUI exports and performs bounded cross-window discovery plus private reader-window dispatch. There is no measured Rust API/export contract or validated UI dispatcher for that behavior. |
| `xc_editor_get` | `active_editor_snapshot`; unavailable until UI dispatch. |
| `xc_editor_set` | The established tool writes the file while preserving BOM/CRLF; it does not mutate an IDE editor buffer. Host-win does not take filesystem ownership. |
| `xc_symbol` | `symbol` (types 3/4); current-editor hint also uses `active_editor`. |
| `xc_goto_function` | `symbol` lookup is available; cursor movement is not. `XEdit_SetCurPosEx` is declared in `src/xcgui_min.h` but has no measured/tested behavior in `doc/abi.md`, so navigation stays unsupported. |
| `xc_tree_probe` | Current implementation is filesystem-view fallback. The direct XTree first-child path has a documented reproducible access violation; no XTree call is exposed. |
| `xc_list_functions` | Filesystem/source parsing only; no host ABI call. |
| `xc_read_file`, `xc_list_projects` | Filesystem operations only. |
| `xc_add_file`, `xc_add_dir_files`, `xc_open_in_ide`, `xc_new_file` | File creation/enumeration is filesystem behavior; project inclusion/open uses `import_file` where applicable. Caller must marshal and read back after uncertain outcomes. |
| `xc_build`, `xc_save_all`, `xc_menu_cmd` | Allowlisted `send_menu_command`; Build may use `post_key_command`. Unsupported arbitrary menu IDs or guessed command types are rejected. |
| `xc_module_info` | `module_info` (documented type 17). |
| `xc_module_list`, `xc_module_search`, `xc_module_add`, `xc_module_remove`, `xc_module_create` | Filesystem/XML module-library operations in `src/tools.cpp`; no IDE host call to add here. |
| `xc_server`, `xc_probe_cmd` | `xc_server` controls the MCP server and belongs to transport/runtime composition, not this host adapter. `xc_probe_cmd` deliberately accepts unverified ABI branches behind a dangerous confirmation; host-win does not expose arbitrary `funSet` types, so this operation is unsupported. |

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

`src/mcp_log.cpp`'s separate MCP transcript pane is not part of `xc_ide_log`:
it registers a `bindEvent` callback for event 11, creates a pane/editor, and
queues private-window messages before calling XCGUI on the UI thread. That
pane adapter is not implemented here; it needs a real plugin callback/event
composition and bounded message-queue lifecycle, not a direct `debugAddString`
shortcut. Correspondingly, host-win does not yet supply `xc_status`'s
`mcpLogExchanges`, `mcpLogLines`, and `mcpLogDropped` counters.

## Explicitly unsupported pending evidence or composition

- The Rust plugin composition still installs no runtime UI dispatcher. Do not
  call host APIs directly from request workers or treat the six-second
  host-ready delay as UI readiness; install the dispatcher using the API above
  before enabling UI tools.
- `xc_reset_parse_count` needs an approved, version/image-guarded write contract;
  its current C++ RVA is not a portable or measured host ABI.
- `xc_goto_function` needs a tested caret-position call and real UI-thread
  integration; a declaration alone is insufficient evidence.
- `xc_server` remains a transport/runtime-owned operation; host-win does not
  expose server lifecycle controls.
- `xc_get_dialogs` needs a validated XCGUI export/signature set and an adopted
  dialog reader thread/window lifecycle.
- Tree traversal is excluded because the documented child traversal crashes.
- Editor writes through XCGUI are excluded because `XEdit_SetText` is proven
  destructive; the safe existing operation writes project files instead.
- Arbitrary `xc_probe_cmd`, undocumented `funSet` types, and arbitrary menu IDs
  are not represented in the safe API.
