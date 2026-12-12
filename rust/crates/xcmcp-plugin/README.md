# Rust plugin composition

The plugin composes the host adapter, the canonical live and workspace
registries, MCP, and the loopback HTTP transport. `tools/list` is assembled
from the live catalog first and the workspace catalog second; calls route only
to the registry that published each name.

Initialization installs `UiThreadDispatcher` on the IDE init-callback thread.
The six-second startup worker delay is cancellable; transport startup then
reads current `HostMetadata` through the UI dispatcher. A failed metadata read
does not publish health metadata or start a fallback listener.

`xc_status` and `xc_server` use the plugin's typed `LiveRuntime` service. The
service observes the transport instance it owns rather than a global or stale
snapshot. Its reference to the transport is weak, so the HTTP handler's
`MCP -> tools -> runtime -> transport` path cannot become a strong ownership
cycle. `xc_server stop` only requests the listener to stop; a request worker
never joins itself. Restart keeps stopped generations owned for the lifecycle
owner to join during shutdown. Transcript counters summarize accepted HTTP
requests in a bounded in-memory buffer; Rust does not create the visible IDE
MCP log pane.

## Workspace adapter integration

This branch still uses `HostUnavailableWorkspaceHost` until the separate
workspace adapter and shutdown integration are delivered to the coordinator.
Session-only workspace tools remain available; unsupported project, compiler,
process, and preview operations return `HostUnavailable`, not simulated
success. The adapter must be composed with the existing host/runtime services
without changing the live catalog owner routing.

## Unload thread requirement

The host ABI identifies `OnExitPlug`/`OnPlugExit`, but does not establish which
thread calls them. Cleanup is accepted only on the same thread that installed
the dispatcher. A callback on another thread returns failure before changing
dispatcher state and leaves runtime resources owned. If shutdown fails
reentrantly, retry on the owner thread only after the active callback and
WndProc have unwound. Transport workers and host references are released only
after dispatcher shutdown succeeds and workers are joined.

This lifecycle behavior does not prove that the IDE will keep the DLL loaded
after a failing exit callback. The host must arrange owner-thread shutdown and
keep the DLL loaded until cleanup succeeds before real unload can be accepted.
Do not replace the production DLL or restart the IDE until the real IDE
acceptance pass confirms both dispatcher use and unload behavior. The C++
backend remains the production default.
