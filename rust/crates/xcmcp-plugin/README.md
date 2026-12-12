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
never joins itself. Restart joins the old accept thread before reusing an
explicit port, and ordinary status/start calls reap completed retired workers.
The final lifecycle shutdown joins every remaining generation.
`mcpLogExchanges` counts each HTTP response handed to the response writer; pane,
pending, line, and drop counters stay false/zero because Rust does not create
the visible IDE MCP log pane. Its event-11 registration is cleared before plugin exit, but this does
not prove teardown of an already-registered XCGUI window callback or unwind of
an in-flight callback.

## Workspace adapter integration

This branch still uses `HostUnavailableWorkspaceHost` until the separate
workspace adapter and shutdown integration are delivered to the coordinator.
Session-only workspace tools remain available; unsupported project, compiler,
process, and preview operations return `HostUnavailable`, not simulated
success. The adapter must be composed with the existing host/runtime services
without changing the live catalog owner routing.

## Unload thread requirement

The host ABI does not establish which thread calls `OnExitPlug`/`OnPlugExit`.
Cleanup is accepted only on the same thread that installed the dispatcher. A
callback on another thread returns failure before changing dispatcher state;
a reentrant shutdown keeps its window and returns failure until the active
callback and WndProc unwind. Transport workers and host references are released
only after dispatcher shutdown succeeds and workers are joined.

Static inspection of the local IDE build (`ts=69DB26DC,image=597000`) found
that its loader ignores a failed exit result and immediately calls
`FreeLibrary`. The plugin therefore takes one extra module reference only on a
failed shutdown, keeping its callbacks and workers resident after the loader
drops its reference. This is a process-lifetime failure-containment path: the
resources remain in `Closing`, and no safe later owner-thread retry outside the
dispatcher WndProc has been proven. The normal static caller path runs cleanup
after `XRunXCGUI` returns, but actual init/exit thread IDs remain unmeasured.
Do not replace the production DLL or restart the IDE until the real IDE
acceptance pass confirms owner-thread cleanup and successful resource release.
The C++ backend remains the production default.
