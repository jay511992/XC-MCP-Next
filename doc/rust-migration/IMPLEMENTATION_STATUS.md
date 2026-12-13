# Rust implementation and acceptance status

Complete the concrete workspace backend and supported live-tool behavior,
then verify the composed DLL in a disposable private IDE copy. The integration
checkout is `E:/AIWork/orca/workspaces/XC-MCP-Next/rust-integration`, branch
`jay511992/rust-integration`. C++ remains the production default.

## Adopted implementation

The starting candidate `9c6700d` contains seven crates, the 92-tool catalog,
MCP/HTTP and the plugin/UI-dispatcher composition. Its historical acceptance
reports 107 offline tests, formatting, Clippy, inventory validation, an x64
MSVC release build and four plugin exports. Those results do not cover the
new combined candidate.

| Implementation | Integration commits | Evidence and remaining use |
|---|---|---|
| Actual executable/plugin path discovery | `160ab3c` | `host_paths() -> Result<HostPaths, ToolError>` returns `ide_root` and `plugin_file`; focused Windows path test passed. |
| Concrete workspace backend and compatibility repairs | `34c0722`, `b1a6d6a`, `c80373c` from `b085673`, `586311a`, `8a170c9` | Coordinator reviewed process ownership and final repairs; independent review covered non-process behavior. Producer reports default-parallel offline tests, focused regressions, fmt, Clippy and inventory passing. Plugin still needs to select `NativeWorkspaceHost` and retain its shutdown owner. |
| Owned MCP pane notification window | `c9c2f64`, `7ea02a6` | Four focused tests use a real Win32 message-only window and injected XCGUI operations; focused warnings-denied Clippy passed. Not yet wired into transport/plugin or rendered in the real IDE. Callback lifetime is under independent review. |

Workspace has four session operations and a real backend for the other 58
catalog operations. The unchanged live catalog now lives in
`xcmcp_core::LIVE_TOOL_CATALOG_JSON`, shared by both tool crates without a
workspace-to-ide-tools dependency. File operations, session serialization,
encoding, XML, archives, preview cache compatibility and owned process cleanup
have focused regressions. Private IDE startup/tool calls and real compiler
behavior still require the integrated acceptance pass.

## Live/runtime candidate still under correction

The separate `rust-complete-live` worktree contains `0bfb1fb`, `1da8050` and
`0c10344`. These are not yet adopted. They implement live status/parse state,
protected parse reset, server control, dialogs, build, caret movement and
current-editor identity, along with output/path and transport lifecycle repairs.

The original parallel `0xC0000409` failure was traced to a test synchronization
timeout followed by a second panic during cleanup; the repaired candidate's
default-parallel 132-test workspace pass succeeded. `0c10344` also passed a
real `LoadLibraryW`/`FreeLibrary` harness: clean rollback and first-call cleanup
unloaded normally, while failed-init cleanup, off-thread exit and shutdown panic
retained callable dispatcher code for an owner-thread retry. Production-style
export inspection found only the four required entrypoints.

Coordinator review found that its public dialog validator incorrectly uses
`XC_IsHELE` for windows and shapes. The installed SDK and static DLL instructions
show distinct validators for windows, elements and shapes. The live owner must
correct those checks and make its fixture model the actual categories. The
same batch removes source syntax newer than the declared Rust 1.75 minimum and
an unrelated two-second deadline in ordinary handler tests. The machine has
Rust 1.96, so an actual Rust 1.75 build remains unverified.

## Integration and lifecycle

The coordinator owns the remaining composition:

- Select `NativeWorkspaceHost::new(Arc<dyn HostContext>)` and retain its concrete
  owner. Cancel request/UI work and stop its owned processes and helper threads
  before releasing host references or unloading.
- Install the MCP pane during initialization, connect bounded metadata-only
  HTTP summaries and startup notices, and expose actual queue/UI statistics.
  The design uses a private notification window rather than a callback on the
  host's XCGUI main window; see [the pane design](LOG_PANE_DESIGN.md).
- Retain each partial owner before a later fallible initialization step. If
  cleanup fails, keep resources and the DLL resident. Successful first-call
  owner-thread cleanup must still permit normal unload.
- Verify the integrated candidate once: default-parallel workspace tests, fmt,
  Clippy, exact inventory, x64 release/four exports and loaded-DLL lifecycle.

Static inspection proves this IDE ignores the exit result and immediately
calls `FreeLibrary`; returning false is not an unload guard. See
[host exit evidence](HOST_EXIT_EVIDENCE.md). Runtime init/exit thread IDs and
successful real-host cleanup still need measurement on the private copy.

## Unsafe baseline operations remain refused

`xc_probe_cmd` execution stays disabled. Static inspection shows type 21 reads
the C++ tool's null UTF-16 payload and types 20/21 enqueue plugin callbacks
13/14. Implementing them requires a valid payload and intended recipient/effect
contract, not a confirmation flag. See [probe evidence](PROBE_EVIDENCE.md).
Documented crashing tree traversal and destructive XCGUI editor replacement
also remain excluded; their established filesystem alternatives are retained.

## Work records and next acceptance

Current continuation is Orca run `run_6137bddb3a8a`; the old provider session is
historical reference only. Workspace repairs completed as
`task_0df9991547f1` / `ctx_bdf806ba2a39`. The live candidate completed as
`task_2b26d6d0b93b` / `ctx_147496f38b55`; its correction is running as
`task_102126500702` / `ctx_29f34dcabd7c`. The concrete follow-up brief is
`E:/AIWork/orca/task-briefs/xc-mcp-rust-20261212/repair-live-0c10344.md`.
The independent pane review is running as `task_8fc144880e25` /
`ctx_1df6f32456c6`, with the brief in the same directory as `review-log-pane.md`.

After composition is accepted, the coordinator will use a disposable IDE copy
to check actual tool behavior and compilation, inspect the pane's rendering
and counters, and record init/exit thread IDs and unload results. The production
installation is not the acceptance fixture. Implementation, isolated DLL tests
and real IDE acceptance are distinct gates; no production cutover is accepted.
