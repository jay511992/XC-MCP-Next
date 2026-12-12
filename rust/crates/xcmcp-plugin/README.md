# Rust plugin composition

The plugin composition root connects the audited host adapter, both tool
registries, MCP, and the loopback HTTP transport. `tools/list` is assembled
from the live catalog first and the workspace catalog second; calls go only to
the registry that published each name.

Initialization installs `UiThreadDispatcher` on the thread that receives the
IDE init callback. A cancellable six-second worker delay runs before transport
startup. The transport reads complete, live `HostMetadata` through the
host-win metadata API and the UI dispatcher; if that read fails, startup fails
without publishing health metadata or starting a fallback listener.

## Workspace adapter seam

There is not yet a concrete IDE/process `WorkspaceHost` adapter. Production
composition uses `HostUnavailableWorkspaceHost`: session-only tools remain
available, while unsupported project, compiler, process, and preview operations
return `HostUnavailable` rather than simulated success. The
`compose_tool_registry(host, workspace_host)` constructor is the seam for the
separately owned adapter; it can be supplied once that adapter exists.

The 30 live handlers are the current `xcmcp-ide-tools` implementation, not an
accepted live-handler parity result. Unsupported host operations continue to
fail closed; see `xcmcp-ide-tools/README.md` and
`xcmcp-host-win/HOST_CAPABILITIES.md` for their current limits.

## Unload thread requirement

The host ABI evidence establishes the exit callback names and signatures, but
does not establish which thread invokes `OnExitPlug` or `OnPlugExit`. The
plugin permits cleanup only on the same thread that installed the UI
dispatcher. An exit callback on another thread returns failure before changing
dispatcher state and leaves all runtime resources owned. If shutdown fails
reentrantly, the dispatcher has rejected queued work, but transport and host
references remain owned; retry on the owner thread only after the active
callback and WndProc have unwound. The plugin marks itself closed and releases
host references only after dispatcher shutdown succeeds and transport workers
are joined.

The dispatcher shutdown API must guarantee that successful owner-thread
shutdown returns after its WndProc stack has unwound. The accepted
`xcmcp-host-win` repair supplies that contract; a build using an earlier
dispatcher implementation is not safe to unload. The measured host ABI does
not prove exit-callback thread affinity, and a failing `OnExitPlug` return does
not prove the host will keep the DLL loaded. The host must arrange owner-thread
shutdown and keep the DLL loaded until cleanup succeeds before real unload can
be accepted.

The C++ backend remains the production default. Rust composition does not
change the build selector, package target, or C++ listener behavior.
