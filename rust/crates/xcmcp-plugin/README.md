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

## Choose the plugin build

| `xcmcp-plugin` features | Behavior |
|---|---|
| `--no-default-features` | Runs the live and workspace tools without registering a pane callback. Pane flags and counters stay false or zero. |
| `log-pane` (default) | Registers the create-view callback, selects `MCP 输出` on the startup notice and appends bounded HTTP summaries without switching tabs again. Initialization fails if the IDE image or required XCGUI exports cannot be validated. |
| `ide-acceptance` | Enables `log-pane` and writes process, thread and lifecycle events to `plug_xcmcp.events` beside the DLL for the disposable IDE fixture. The private fixtures also use marker files to enable fixed-content modal dialogs or a one-time failed return after cleanup. Use only in the private copy. |

In every build `mcpLogExchanges` counts responses handed to the HTTP writer,
including framing errors. It cannot confirm network delivery. With `log-pane`,
the plugin retains the `McpLogPane` owner before installing the callback so
that failed initialization can clean up partial state. The host owns the pane
and editor returned through event 11. The plugin owns the message-only window
that flushes queued text on the UI thread.

## Workspace adapter integration

The plugin constructs `NativeWorkspaceHost` with the live `HostContext` and
retains its concrete owner through shutdown. The workspace registry still owns
catalog routing and per-session state. Call `NativeWorkspaceHost::shutdown()`
before destroying the UI dispatcher or releasing the host context.

## Unload thread requirement

The host ABI does not establish which thread calls `OnExitPlug`/`OnPlugExit`.
Cleanup is accepted only on the same thread that installed the dispatcher. A
callback on another thread requests startup/listener stop, retains all runtime
owners, and returns failure before destroying dispatcher state. The owner
thread must retry. A reentrant quiesce cancels queued UI work but keeps the
window and owners until the active callback and WndProc unwind.

On normal owner-thread shutdown the plugin performs these steps in order.

1. Cancel startup, request listener stop and cancel queued UI work before
   joining any caller that might be waiting for the UI thread.
2. Recheck listener stop under the startup lock, then join the startup worker
   and transport generations.
3. Shut down the workspace's private processes and helper threads.
4. If the pane is enabled, check that the host retired the callback and no
   callback is active, then destroy the pane notification window.
5. Destroy the dispatcher, release the request handlers and invalidate the host.

A failed stage leaves the remaining owners available for an owner-thread retry.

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

The inspected IDE runs normal cleanup after `XRunXCGUI` returns. The private
fixture observed init, event-11 callbacks, normal exit and unload on the main
window's UI thread. When the acceptance DLL returned failure after cleanup,
the IDE called exit only once. The plugin cannot rely on a retry.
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
separate build exposes the loader harness test exports.

## Private IDE evidence

The [private IDE fixture](../../../test/rust-migration/private_ide.py) observed
DLL load, initialization, the recorded host callbacks, successful exit and DLL
unload on the main window's UI thread. It also exercised a nested private IDE,
compiled a temporary x64 project and ran the resulting executable. These
observations cover normal shutdown on the measured IDE build. The separate
[failed-return test](../../../test/rust-migration/failed_exit_ide.py) injected
failure after successful cleanup. The isolated loader harness exercises
failures with resources still active and initiates its own retry. See the
[acceptance status](../../../doc/rust-migration/IMPLEMENTATION_STATUS.md) for
the tested configuration and remaining limits. C++ remains the production default.
