# `xcmcp-workspace`

`NativeWorkspaceHost` is the concrete Rust adapter for the 62 native workspace tools. Give it the live `HostContext` already owned by the IDE plugin, then give the same `Arc` to `WorkspaceTools`:

```rust
use std::sync::Arc;

use xcmcp_core::ToolError;
use xcmcp_host_win::HostContext;
use xcmcp_workspace::{NativeWorkspaceHost, WorkspaceTools};

fn compose_workspace(
    host: Arc<dyn HostContext>,
) -> (Arc<NativeWorkspaceHost>, WorkspaceTools) {
    let workspace = Arc::new(NativeWorkspaceHost::new(host));
    let tools = WorkspaceTools::new(workspace.clone());
    (workspace, tools)
}

fn before_plugin_unload(workspace: &NativeWorkspaceHost) -> Result<(), ToolError> {
    workspace.shutdown()
}
```

Call `shutdown()` while the plugin's `HostContext` and UI dispatcher are still valid, before unloading the plugin. It permanently closes this adapter to new calls, terminates its own process trees and private IDEs, joins the idle reaper, and removes private IDE copies. It never stops the user's IDE or a process it did not start. Shutdown is idempotent; if it reports incomplete cleanup, call it again to retry resources that remain owned. A call that remains active for more than ten seconds makes shutdown return an error instead of pretending cleanup finished.

The existing `WorkspaceTools::new(host)` and default unavailable registry constructors remain available. The concrete adapter needs Windows for private IDEs, compiler execution, runtime process control, and desktop automation; it returns an explicit error when those operations cannot be performed. File and project operations remain local and do not require the live IDE selection when the call supplies a project.

`dry_run: true` validates a plan without starting processes or writing project, session, report, or preview files. Path checks follow each operation's project and outside-project rules; an explicitly permitted path may be under the configured installation. Private IDE sessions use a disposable copy and share installed catalogs through directory junctions.

The offline suite covers temporary workspace files and isolated owned-process fixtures. It does not yet exercise startup of a private copy of the installed IDE, IDE-tool calls, or a real compiler run; those require acceptance after the Rust plugin is composed in the host. That acceptance must stay on the private copy and must not reload the user's IDE or replace the installed plugin.
