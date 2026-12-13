# Rust plugin composition

The plugin composes the host adapter, the canonical live and workspace
registries, MCP, and the loopback HTTP transport. `tools/list` is assembled
from the live catalog first and the workspace catalog second; calls route only
to the registry that published each name.

Initialization acquires an owned DLL reference before installing
`UiThreadDispatcher` on the IDE init-callback thread. If acquisition fails,
initialization returns failure without creating any runtime resources.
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
`FreeLibrary`. This observation applies to its exit path. The isolated loader
also tests immediate release after failed initialization.

The init guard and then the active runtime own the `ModuleLease`. Clean init
rollback or a successful first exit releases it while the host still holds its
original reference. If rollback fails or an exit is refused or fails, the
plugin keeps the lease for the rest of the process. The host may already have
released its reference, so dropping the lease inside a retry could unload the
DLL before `OnPlugExit` returns. An owner-thread retry can still destroy the
dispatcher and release the other resources. Off-thread exit leaves the runtime
in its current phase. Failed cleanup retains its resources in `Closing`.

The inspected IDE has no proven retry path. Its normal static caller runs
cleanup after `XRunXCGUI` returns, but actual init/exit thread IDs remain
unmeasured.
Do not replace the production DLL or restart the IDE until the real IDE
acceptance pass confirms owner-thread cleanup and successful resource release.
The C++ backend remains the production default.

## Isolated loader check

On x64 Windows, run
`pwsh -File rust\crates\xcmcp-plugin\tests\loader_harness.ps1` from the workspace
root. It builds a private test DLL, loads it in an isolated process, and calls
the real `LoadLibraryW` / `FreeLibrary` APIs. The harness creates and destroys
its own hidden HWND. An injected lease acquisition failure checks that the
runtime builder was never called, no dispatcher is live and `FreeLibrary`
unloads the DLL. Clean init rollback and successful first owner-thread exit
also unload normally. For failed rollback, off-thread exit, and shutdown
panic, the harness releases the loader's
reference first, dispatches an in-DLL callback through the live dispatcher
window, then retries through `OnPlugExit` on the owner thread. It checks that
the DLL remains loaded after retry and the dispatcher is gone. Only this
separate build includes the fault injection and test exports.
