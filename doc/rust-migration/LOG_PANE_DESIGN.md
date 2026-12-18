# Rust MCP output pane

The Rust plugin enables `log-pane` by default. The startup notice selects
`MCP 输出` once after the six-second delay. Subsequent HTTP traffic appends
lines without switching tabs. Use `--no-default-features` in a direct Cargo
build to omit the pane.
The opt-in `ide-acceptance` configuration includes the pane and records
lifecycle observations for private IDE testing.

The read-only editor wraps text. It displays bounded RPC and tool summaries,
without request arguments, headers or response bodies. Workers can queue up to
4,096 lines. The UI drains batches of 128 and keeps at most 2,000 editor rows.
`mcpLogPending`, `mcpLogLines` and `mcpLogDropped` track queued, appended and
dropped lines. `mcpLogExchanges` counts responses handed to the HTTP writer,
including framing errors, regardless of delivery to the peer.

## Host integration

With the feature enabled, the plugin uses `SET_BIND_EVENT` during initialization
to register the create-pane handler. Event 11 supplies the frame in `Data.v[0]`.
The handler leaves that slot intact, writes null to `Data.v[1]` (an empty pane
list), and queues one UI notification. Returning a pane here would let the
IDE restore one tab for every matching entry in an old layout.

After layout restoration, the UI thread creates one pane and merges it into
the debug output group (ID 1012), falling back to the bottom of the frame.
Repeated requests share the pending frame or the existing view. The plugin
does not rewrite the IDE layout file. HTTP startup retains its six-second
cancellable delay.

In the inspected IDE (`TimeDateStamp=0x69DB26DC`, `SizeOfImage=0x597000`), the
create-view loop at RVA `0x1AFF10..0x1AFFE3` reads the callback range from
manager offsets `+0x38..+0x40`. It sets event 11 at `0x1AFF59`, calls each
handler at `0x1AFF75` and reads up to ten non-null pane entries starting at
`v[1]` at `0x1AFF7A`. The exception directory splits this function; the
`0x1AFF38` fragment alone does not cover the loop.

HTTP workers enqueue owned strings and post a coalesced notification to an
owned message-only Win32 window. The UI thread drains bounded batches and
performs the XCGUI operations. No worker stack pointer crosses the asynchronous
notification. The pane uses this private window for flushing rather than
registering `XWnd_RegEventC` on the host's XCGUI main window. The host owns
the docked pane and editor. Check their public XCGUI identities before use.
The inspected `xcgui.dll` (`TimeDateStamp=0x69DD049C`, `SizeOfImage=0x3A3000`)
exported the required pane and editor functions.

## Acceptance evidence

On 2026-12-14 the default release in an isolated IDE selected `MCP 输出`
and showed live MCP request and response summaries. The first two status
reads recorded 9 and 15 appended lines with zero drops. The ZIP includes
`verification/pane.png`. A window test checked that 1,100 subsequent
exchanges did not select the tab again.

The earlier 1920 × 1040 `pane.png` capture from a disposable IDE showed the selected
`MCP 输出` tab and request metadata lines. The docked pane did not overlap the
editor, menus or side panes. The corresponding pane/group trace was
`pane.true.true.625.832.1686.993` (rectangle `625,832` to `1686,993`).
`rust/target/ide-acceptance/result.json` records PID `31096`, with load, UI work,
`exit.ok` and DLL unload on thread `28872`. Every observed callback entry,
including event 11, had a matching return. These measurements cover the
observed layout and normal exit; they do not rule out a callback selected
before shutdown but not yet entered.

## Shutdown requirements

The [inspected loader](HOST_EXIT_EVIDENCE.md) clears its bound-event vector
before calling plugin exit. There is no verified public unregister operation.
On the owner thread, stop enqueueing and check that the event handler is no
longer registered or executing. Destroy the notification window synchronously
and unregister its class after `DestroyWindow` returns.

The loader calls `FreeLibrary` even after a failed exit. `ModuleLease` is
acquired before resource creation. Clean rollback or successful first-call
shutdown releases it and permits unload. A refused exit or failed cleanup
keeps the DLL resident until process termination, even if a later owner-thread
retry cleans up the remaining resources.

After the `complete_init` fix, the
[integrated DLL harness](IMPLEMENTATION_STATUS.md#integrated-dll-lifecycle)
passed clean unload and failure-retention checks using real loader calls.
Following loader release after a failure, it executed an owned dispatcher
callback and explicitly retried cleanup on the owner thread.

The separate real-IDE failed-exit test recorded one exit call, no retry and no
DLL unload before process termination. The injected failure occurred after
runtime cleanup, including pane shutdown, had succeeded. This verifies the
measured host's failed-return behavior, not recovery from an active pane or
callback failure. The plugin cannot rely on the IDE calling exit again. See
[exit evidence](HOST_EXIT_EVIDENCE.md#measured-normal-and-failed-exits) for the
run identities and scope.
