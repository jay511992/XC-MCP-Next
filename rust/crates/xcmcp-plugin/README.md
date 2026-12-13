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

## Choose the plugin build

| `xcmcp-plugin` features | Behavior |
|---|---|
| Default | Runs the live and workspace tools without registering a pane callback. Pane flags and counters stay false or zero. |
| `log-pane` | Registers the create-view callback during initialization and sends bounded HTTP summaries to the IDE's MCP output pane. Initialization fails if the IDE image or required XCGUI exports cannot be validated. |
| `ide-acceptance` | Enables `log-pane` and writes process, thread and lifecycle events to `plug_xcmcp.events` beside the DLL for the disposable IDE fixture. Use only in the private copy. |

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
`FreeLibrary`. The plugin therefore takes one extra module reference only on a
failed shutdown or failed initialization cleanup that still owns runtime
resources, keeping its callbacks and workers resident after a loader releases
its reference. The `FreeLibrary` evidence is specific to the inspected C++ IDE
exit path; it does not establish how that build handles failed initialization.
The isolated loader check below confirms the production `OnPlugExit` entrypoint
can retry cleanup on the owner thread; the inspected IDE has no proven
second-call path. Without that retry, resources remain resident. A module
reference acquired after failure stays pinned until process exit, even if a
retry later succeeds, because the callback cannot safely unload its own module
while it is returning. Clean first-call owner-thread cleanup takes no pin.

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

## Private IDE evidence

The [private IDE fixture](../../../test/rust-migration/private_ide.py) observed
DLL load, initialization, the recorded host callbacks, successful exit and DLL
unload on the main window's UI thread. It also exercised a nested private IDE,
compiled a temporary x64 project and ran the resulting executable. These
observations cover normal shutdown on the measured IDE build. The isolated
loader harness supplies the failure and retry evidence. See the
[acceptance status](../../../doc/rust-migration/IMPLEMENTATION_STATUS.md) for
the tested configuration and remaining limits. C++ remains the production default.
