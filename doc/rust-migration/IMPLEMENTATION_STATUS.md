# Rust implementation follow-through

## Current target

Complete the concrete `WorkspaceHost` and unfinished live-tool behavior before
starting real IDE acceptance. The integration checkout is
`E:/AIWork/orca/workspaces/XC-MCP-Next/rust-integration`, branch
`jay511992/rust-integration`.

The starting candidate is `9c6700da0a7b698f14d0009fe6c17d427213cad9`.
Its prior acceptance record reports formatting, 107 offline workspace tests,
warnings-denied Clippy, the 92-tool inventory validator, an x64 MSVC release
build, and four exported plugin entrypoints. That evidence covers this starting
candidate, not the new implementation work.

## Active continuation

New Orca run: `run_6137bddb3a8a`. Both workers started successfully with
`codex` and model `apifuli/gpt-6.1-sol`, from the starting candidate above.

| Assignment | Worktree | Task / dispatch |
|---|---|---|
| Workspace implementation | `E:/AIWork/orca/workspaces/XC-MCP-Next/rust-complete-workspace` | `task_35fe4b9314ed` / `ctx_be7f0683c31c` |
| Live tools and runtime repairs | `E:/AIWork/orca/workspaces/XC-MCP-Next/rust-complete-live` | `task_f53ab25567bf` / `ctx_de600d148626` (follow-up to `task_203b0e654c62` / `ctx_82884d0cb66e`) |

The shared path-discovery dependency is available: live-worker commit
`de1fb91fedc67ac02d6cb408339d6be4b3200388` was reviewed and adopted into
integration as `160ab3c`. Its Windows test checks actual process-image and
containing-module paths; the worker reports that focused test passed. The
workspace worker received the commit and is integrating its increment while
preserving the local native-module work. No real IDE test is implied.

Live implementation candidate `0bfb1fb` was delivered but is not adopted. The
producer reported 117 serial offline tests and build/lint/catalog checks passing,
but one default parallel test run aborted with `0xC0000409`. The active follow-up
owns that diagnosis and the coherent repair batch recorded in
`LIVE_REVIEW_0bfb1fb.md`. The review also found unfinished output/path behavior,
mutable dialog-registry caching, changed log-counter semantics, retained stopped
transport generations, and missing parse-write boundary coverage. Integration
remains at `160ab3c` while these repairs and the workspace adapter are developed.

Additional static inspection of the installed IDE established that it ignores
the exit callback's return value and immediately calls `FreeLibrary`. This
refutes the earlier assumption that the host could keep a failed-shutdown
plugin loaded. The live-runtime owner has received the exact instructions and
owns a plugin-residency repair plus an isolated loader regression. See
`HOST_EXIT_EVIDENCE.md` for the build identity and normal exit call chain;
actual init/exit thread IDs still require isolated IDE acceptance.

The coordinator also resolved the immediate type-20/21 implementation from
that PE: both enqueue plugin callbacks, and type 21 dereferences the null
UTF-16 payload supplied by the existing C++ probe when its task queue is
active. `PROBE_EVIDENCE.md` records the branch and consumer chain. The live
owner must retain execution rejection with this specific reason; enabling a
probe now requires a valid payload contract and evidence for the receiving
plugin callback/ID. This is a confirmed unsafe baseline path, not a generic
missing implementation to copy.

Workers report through this new run; the old provider session is historical
reference only. Worker briefs are retained at
`E:/AIWork/orca/task-briefs/xc-mcp-rust-20261212/`.

## Remaining implementation

| Outcome | Owner and scope | Completion evidence |
|---|---|---|
| Concrete workspace backend | Workspace implementation worker: `xcmcp-workspace`, its native Windows support in a new `xcmcp-host-win/src/workspace_native` module, and focused tests | Actual filesystem, catalog, project, archive, compiler, process, preview, and private-IDE behavior behind the 62-tool registry; C++ result and failure semantics compared with regression fixtures |
| Live tools and runtime services | Live implementation worker: existing `xcmcp-host-win` APIs, `xcmcp-ide-tools`, plugin/transport composition, and their tests | Every missing branch accounted for; supported behavior implemented with typed host calls and real runtime state; precise evidence dependency for any unsafe operation that cannot yet be implemented |
| Adoption and integration | Coordinator: review delivered changes, compose the workspace backend, update migration state, and verify the integrated candidate | Concrete adapter selected in production Rust composition, complete tool inventory, targeted regressions, workspace tests, Clippy, MSVC build, and export check |
| Real IDE acceptance | Coordinator after implementation acceptance | Isolated IDE load and tool behavior, measured init/exit threads, safe module residency after rejected cleanup despite the host's unconditional FreeLibrary, clean shutdown/re-init, and C++ rollback retained |

At the starting candidate, the workspace registry implements four session
operations itself and delegates the other 58 operations to
`HostUnavailableWorkspaceHost`. The plugin already installs
`UiThreadDispatcher`; statements in older capability documentation saying it
still passes `None` are stale and must be corrected with the live-tool work.

The known live-tool gaps include runtime status/server services, parse state,
dialog discovery, guarded probes, build diagnostics, no-name symbol metadata,
caret movement, and default installation/plugin-root discovery. Read-only
numeric handle identities in existing JSON responses are compatibility data;
they must never become callable pointers accepted from clients.

## Shared boundaries

`WorkspaceHost` and `WorkspaceRequest` in `xcmcp-workspace/src/registry.rs`
remain the registry/implementation boundary. The workspace worker owns a concrete
`NativeWorkspaceHost::new(Arc<dyn HostContext>)`, its real operation dispatch,
and an explicit shutdown operation for owned processes. The coordinator will
adopt that constructor and shutdown operation in plugin composition.

The workspace worker may add the new native-support module and its single
module declaration to host-win. The live worker owns the existing host API and
must leave that module and declaration to the workspace worker. The live worker
does not replace the workspace constructor in plugin composition; the coordinator
will make that change after both deliveries are ready. Existing measured host
APIs remain usable by their current callers.

The live worker produces `xcmcp_host_win::host_paths() -> Result<HostPaths,
ToolError>` with `ide_root: PathBuf` and `plugin_file: PathBuf`. Both tool families
consume that discovery; explicit workspace installation overrides keep their
existing precedence. The path API is delivered early to the workspace worker
as a focused commit, without duplicating the native implementation.

The workspace worker owns `xcmcp-host-win/Cargo.toml`,
`xcmcp-workspace/Cargo.toml`, and `rust/Cargo.lock` for the new native dependencies,
including required `windows-sys` features. The live worker routes any additional
shared dependency requirement through the coordinator rather than editing those
files concurrently. The declared Rust version remains part of compatibility.

Unknown ABI layouts, arbitrary host calls, unguarded image-relative memory
writes, or a reported `HostUnavailable` result do not count as implemented
behavior. Evidence gaps block only the affected operation; they do not block
independent filesystem or runtime implementation.
