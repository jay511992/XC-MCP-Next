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
the visible IDE MCP log pane. This candidate does not register a `funSet`
event-11 handler. The inspected IDE build clears its C++ plugin event list
before exit callbacks, but that loader evidence does not describe this Rust
candidate or prove safe teardown of a future XCGUI window callback.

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
failed shutdown or failed initialization cleanup that still owns runtime
resources, keeping its callbacks and workers resident after a loader releases
its reference. The `FreeLibrary` evidence is specific to the inspected C++ IDE
exit path; it does not establish how that build handles failed initialization.
The isolated loader check below confirms the production `OnPlugExit` entrypoint
can retry cleanup on the owner thread; the inspected IDE has no proven
second-call path. Without that retry, resources remain in `Closing`. A module
reference acquired after failure stays pinned until process exit, even if a
retry later succeeds, because the callback cannot safely unload its own module
while it is returning. Clean first-call owner-thread cleanup takes no pin. The
normal static caller path runs cleanup after `XRunXCGUI` returns, but actual
init/exit thread IDs remain unmeasured.
Do not replace the production DLL or restart the IDE until the real IDE
acceptance pass confirms owner-thread cleanup and successful resource release.
The C++ backend remains the production default.

## Isolated loader check

On x64 Windows, run
`pwsh -File rust\crates\xcmcp-plugin\tests\loader_harness.ps1` from the workspace
root. It builds a private test DLL, loads it in an isolated process, and calls
the real `LoadLibraryW` / `FreeLibrary` APIs. The harness creates and destroys
its own hidden HWND; it does not load or modify the installed IDE plugin. Clean
init rollback and successful owner-thread exit unload normally. For failed-init
cleanup, off-thread exit, and shutdown panic, the harness releases the loader's
reference first, dispatches an in-DLL callback through the live dispatcher
window, then retries through `OnPlugExit` on the owner thread. Test-only exports
exist only in this separate build and are absent from production.
