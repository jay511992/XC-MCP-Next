# Restore the MCP output pane without a main-window callback

The Rust log pane will retain the C++ user-visible behavior: an `MCP 输出`
pane, read-only wrapped text, two metadata-only lines per HTTP response,
bounded RPC/tool summaries, a 4,096-line queue, UI batches of 128, and at most
2,000 editor rows. `pending`, `lines` and `dropped` retain their queue/UI
meanings. Request arguments, headers and response bodies are never logged.

## Use the host event only to create the pane

`SET_BIND_EVENT` is registered during plugin initialization. Event 11 supplies
the frame in `Data.v[0]` and accepts the first returned pane in `Data.v[1]`.
Normal host work and HTTP startup retain the six-second cancellable delay.

Static inspection of the installed IDE (`TimeDateStamp=0x69DB26DC`,
`SizeOfImage=0x597000`) confirms the create-view loop at RVA
`0x1AFF10..0x1AFFE3`. It loads the callback range from manager offsets
`+0x38..+0x40`, sets event type 11 at `0x1AFF59`, calls each callback at
`0x1AFF75`, and reads returned pane entries starting at the payload's
`v[1]` at `0x1AFF7A`. It consumes at most ten non-null entries. The exception
directory splits this function, so use the full instruction-aligned span,
not just its `0x1AFF38` fragment, when reproducing the inspection.

## Flush through an owned message-only window

Do not port the C++ `XWnd_RegEventC(main, XWM_WINDPROC, ...)` callback. Its
removal is unsafe once the host frame is destroyed. Instead, use an owned
message-only Win32 window on the same checked UI thread. HTTP workers enqueue
owned strings and post a coalesced notification. The window drains bounded
batches and performs XCGUI operations on that UI thread. No worker stack
pointer crosses the asynchronous notification.

The host owns the returned pane and editor. Validate their public XCGUI
identities before use; do not call into destroyed handles during shutdown.
The pane requires no XCGUI event callback of its own. All required pane/editor
exports are present in the installed `xcgui.dll` with
`TimeDateStamp=0x69DD049C`, `SizeOfImage=0x3A3000`; this export inspection
does not establish runtime rendering or behavior.

## Make callback retirement part of shutdown

The measured loader clears the bound-event vector before calling plugin exit;
see [the loader evidence](HOST_EXIT_EVIDENCE.md). There is no evidenced public
unregister operation. The log owner therefore checks the measured image and
event list at its owning boundary and refuses successful retirement while
its callback is still registered or a callback is executing. Unknown image
layouts do not authorize private list writes or guessed unregistration.

Shutdown must run on the owner thread, close enqueueing, verify callback
retirement, synchronously destroy the owned notification window, and unregister
its class after `DestroyWindow` returns. Off-thread/reentrant failure retains
ownership and routes through the plugin's failure-only module residency
policy. Normal successful shutdown must not permanently pin the DLL.
Initialization failures after event registration need the same containment.

## Integration and acceptance

The coordinator owns the new host-win log-pane module and its transport/plugin
consumers. The current live repair worker leaves the pane disabled while
finishing its separate lifecycle batch. Final composition retains the concrete
workspace owner and the log owner alongside transport and UI dispatcher.

Acceptance requires bounded queue/counter tests, a real Win32 notification
window test for worker posting and synchronous teardown, event-slot and
callback-retirement tests, and integration with the loaded-DLL lifecycle
harness. The eventual private IDE acceptance must inspect the actual pane,
exercise scrolling/trimming, verify status counters, and measure normal exit.
This design and static evidence do not claim those checks have already run.
