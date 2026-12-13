# Rust MCP output pane

The plugin's `log-pane` feature adds the `MCP 输出` tab. It is off by default.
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
to register the create-pane handler. Event 11 supplies the frame in `Data.v[0]`
and accepts the first returned pane in `Data.v[1]`. Ordinary host work and HTTP
startup retain the six-second cancellable delay.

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
the returned pane and editor. Check their public XCGUI identities before use.
The inspected `xcgui.dll` (`TimeDateStamp=0x69DD049C`, `SizeOfImage=0x3A3000`)
exported the required pane and editor functions.

## Acceptance evidence

The 1920 × 1040 `pane.png` capture from a disposable IDE showed the selected
`MCP 输出` tab and request metadata lines. The docked pane did not overlap the
editor, menus or side panes. The corresponding pane/group trace was
`pane.true.true.625.832.1686.993` (rectangle `625,832` to `1686,993`).
Load, UI work and normal unload ran on the same thread. Every observed event-11
entry had a matching return. These measurements cover the observed layout and
normal exit; they do not rule out a callback selected before shutdown but not
yet entered.

## Shutdown requirements

The [inspected loader](HOST_EXIT_EVIDENCE.md) clears its bound-event vector
before calling plugin exit. There is no verified public unregister operation.
On the owner thread, stop enqueueing and check that the event handler is no
longer registered or executing. Destroy the notification window synchronously
and unregister its class after `DestroyWindow` returns.

The loader calls `FreeLibrary` even after a failed exit. The plugin must keep
the DLL resident if initialization cannot roll back or shutdown fails. Clean
first-call shutdown must still permit unload. After the `complete_init` fix,
the [integrated DLL harness](IMPLEMENTATION_STATUS.md#integrated-dll-lifecycle)
passed both clean unload and failure retention checks. The pane-enabled IDE
run covered normal exit only. Whether the IDE retries a failed exit is unknown.
