# Rust migration architecture contract

This is the single interface contract for the Rust migration. Consumers should implement these paths, traits and rules rather than define parallel abstractions. It describes the current C++ product as observed in `README.md`, `doc/abi.md`, `src/`, `dll/build.ps1`, `test/` and `bridge/`; where current behavior is not evidence for an ABI fact, this contract says so.

## Decision

Keep one in-process Windows plugin DLL and replace implementation behind stable boundaries in small, reviewable increments. The Rust deliverable is an x64 `cdylib` named `plug_xcmcp.dll`, not a sidecar process and not a second transport. Preserve the current JSON/HTTP and MCP contract while ports are in progress. Do not expose raw C++/Rust objects, Rust strings, `Vec`, trait objects, or panic payloads across the plugin ABI.

The initial workspace is in `rust/`:

```text
rust/
  Cargo.toml
  crates/
    xcmcp-core/       # shared contracts, errors, tool/session traits; no Win32 calls
    xcmcp-plugin/     # cdylib, host ABI adapter and composition root
```

When implementation grows, put transport and MCP protocol in `crates/xcmcp-transport/`, workspace-domain operations in `crates/xcmcp-workspace/`, and IDE/XCGUI integration in `crates/xcmcp-host-win/`. These are boundaries, not a mandate to make a crate per source file. Dependency direction is `plugin -> transport + workspace + host-win -> core`; core never depends on a platform or a product adapter. `xcmcp-plugin` owns startup/shutdown composition and exports only the host ABI. Keep `xcbuild/` and `bridge/` as separate, optional clients; they are not DLL runtime dependencies.

The checked-in `rust/` workspace is deliberately only a compilable boundary skeleton. It does not yet export callable plugin entrypoints or claim functional Rust parity.

## Host ABI and ownership

Export the four entry names already attempted by the IDE. Their observed declarations are in `src/plugin.cpp` and the measured x64 ABI is in `doc/abi.md`:

```c
BOOL OnInitPlug(void *funSet, HWND hMainFrame, int ver, int rsv);
BOOL OnPlugInit(void *funSet, HWND hMainFrame, int ver, int rsv);
BOOL OnExitPlug(void);
BOOL OnPlugExit(void);
```

Rust implementation signature: `unsafe extern "system" fn(...)->i32` for init and `unsafe extern "system" fn()->i32` for exit, each exported with `#[no_mangle]`. On x64 Windows `system` matches the platform ABI. Treat handles/function pointers as opaque; copy host-owned temporary text immediately; never retain a borrowed output pointer. Preserve the host's alias behavior: both init aliases share one idempotent initializer, and both exit aliases share one idempotent shutdown. Contain panics at every ABI boundary and return failure rather than unwinding into the IDE.

The current measured `plug_data_` is `int type; int id; void *v[31]`, and `funSet` is `int (*)(plug_data_*)`. `doc/abi.md` describes observed type values/layouts and also records unverified, dangerous, or stale branches. Port only calls individually supported by that evidence. Do not infer missing XCGUI/IDE constants, signatures, struct layouts, calling conventions, or offsets; no ABI number is added by this contract. Keep unsafe host calls in `xcmcp-host-win`, with small audited wrappers and UI-thread assertions. XCGUI and `funSet` callbacks must not run from arbitrary request threads.

Any future Rust-owned buffer crossing C must use an explicit pointer+length contract and a matching Rust export to free it, or caller-provided storage. Prefer the existing plugin callback entrypoints for inbound calls. Never let either CRT free memory allocated by the other runtime.

## Runtime, threads, lifetime and cancellation

There is one plugin runtime and one HTTP instance per IDE process. Runtime states are `Fresh -> Initializing -> Active -> Closing -> Closed`; duplicate init/exit calls are safe. Startup does not call `funSet` synchronously from init: the IDE panes/bridge are not ready then. Current C++ waits 6 seconds on a cancellable boot worker before querying panes and starting HTTP. Preserve deferred startup, cancellability, and truthful startup failure; the exact delay may change only with measured host-ready evidence.

The listener accepts loopback connections, dispatches requests to connection workers, and serializes IDE-facing request execution with one process-wide dispatch lock. Only the UI thread may perform XCGUI or IDE UI work. The Rust host adapter must marshal those operations to the IDE UI thread; it must not block that thread waiting for work that itself needs the UI thread. A per-request cancellation token signals disconnect, timeout or unload to queued work. Cancellation is cooperative: once a mutating operation has begun, a caller timeout does not prove it did not complete. Return an explicit outcome-unknown error and require readback before retry; never imply rollback or kill a running IDE operation.

Shutdown order is contractual: reject/cancel pending UI work; stop dialog/log dispatchers; mark HTTP unavailable and stop accepting; close active sockets to wake blocked workers; join accept and connection workers; stop/close owned child processes; release host references last. No thread may call host code after unload begins. Never detach threads that capture plugin state. Tool execution and long-running workspace jobs have explicit deadlines; only operations that can safely stop should acknowledge cancellation as completed.

## MCP and tool registration

Keep the stateless JSON response endpoint: MCP protocol version `2024-11-05`, server name `xcide-mcp`, server version `1.4.0`; initialize advertises `tools.listChanged=false`. Implement `initialize`, `ping`, `tools/list`, `tools/call`, empty `resources/list` and `prompts/list`; notifications produce no JSON-RPC response. Preserve JSON-RPC single requests and batches, including omission of notification responses, empty-batch `-32600`, parse `-32700`, invalid request `-32600`, invalid params `-32602`, and unknown method `-32601`. A notification-only HTTP call has an empty body and HTTP 202. Tool results remain MCP text content containing the tool's JSON result; `isError` is set for tool failures.

The exact canonical tool inventory is **92**: 30 `xc_*` real-time IDE tools plus 62 `xcide_*` workspace tools. The authoritative schemas and names are the current `tools::list()` and `workspace::list()` in `src/tools.cpp` / `src/workspace.cpp`; clients discover them through `tools/list`. Do not hand-maintain a second inventory or silently rename/drop tools. Treat list output and schemas as compatibility surface; porting each operation keeps its name, arguments, defaults, JSON result fields, and error semantics unless an explicitly approved contract change says otherwise.

`rust/crates/xcmcp-core/src/lib.rs` is the canonical starter API:

```rust
pub trait ToolRegistry: Send + Sync {
    fn list_json(&self) -> Result<String, ToolError>;
    fn call_json(&self, name: &str, arguments_json: &str,
                 context: &ToolContext) -> Result<String, ToolError>;
}
pub trait SessionStore: Send + Sync {
    fn snapshot(&self, name: &str) -> Result<WorkspaceSession, ToolError>;
    fn select(&self, name: &str, project_file: &str) -> Result<WorkspaceSession, ToolError>;
}
```

The starter's `ToolContext` carries cancellation and deadline; `ToolError` has stable `kind`, message and retry-safety (`SafeToRetry`, `OutcomeUnknown`, `NotRetryable`). Add typed tool DTOs only where a tool family needs them; wire JSON remains the public interface.

## Workspace sessions and errors

Session names match `[A-Za-z0-9_-]{1,64}`. Session state is process-local and is cleared when the host IDE process/plugin runtime exits. Distinct clients should use distinct names and send the same name on each call. `default` is the shared compatibility session and, only before a project has been selected, may resolve to the host's current project. Named sessions do not inherit the IDE's active project. An explicit `workspace_project` scopes one call and does not change the stored selection. Successful `xcide_project_open`, `xcide_project_new`, `xcide_example_copy`, session undo or redo update selection/history; history truncates redo on a new selection. `dry_run` must not write session or project state.

`WorkspaceSession` owns the selected canonical project path, history and cursor. `SessionStore` serializes mutation per session; a tool call sees a consistent snapshot and only commits a selection after the operation succeeds. Preserve established errors in tool JSON (`{ "ok": false, "error": ... }`) and MCP `isError`; transport/protocol errors remain JSON-RPC errors. Rust `ToolError` categorizes invalid input, missing selection, path/policy denial, host unavailable, operation failure, timeout/cancelled and outcome unknown. Do not expose panic text or OS internals as if they were stable public error codes.

## HTTP, health and instance identity

Bind only `127.0.0.1`. `XC_MCP_PORT` unset means prefer 18766 then choose an OS free port on conflict; `0` asks the OS for a port; an explicit nonzero port fails on conflict. `GET /health` returns live process metadata; `POST /mcp` accepts JSON; unsupported methods return 405, unknown paths 404, wrong content type 415. Keep request limits, keep-alive behavior and loopback/Host/Origin protections from `src/http.cpp`; do not add CORS or an SSE stream. Preserve `X-XC-Instance` stale-instance rejection and `X-XC-Project` UTF-8-percent-encoded absolute path guard (409 on mismatch or change during a request).

The instance ID identifies one IDE process (PID plus process creation FILETIME), not a connection. Keep health fields and registry convention compatible with `bridge/instances.py`: schemaVersion 1, server `xc-mcp-next`, status `ok`, instanceId, pid, startedAt, port, URL, IDE exe, hwnd, live project file/dir/name, tokenFile. `XC_MCP_INSTANCE_DIR` overrides `%LOCALAPPDATA%/xc-mcp/instances`. `.token`/`tokenFile`, `XC_MCP_TOKEN`, `X-XC-Token`, and Authorization are compatibility metadata only: current DLL has **no token authentication**. Preserve that meaning; do not claim the token protects requests. Publish a complete health record only after a successful bind and remove it at stop. `/health` must report current project, not a stale startup snapshot.

## Windows, MSVC and XCGUI

Target `x86_64-pc-windows-msvc` only: the observed IDE/plugin ABI and `lib/XCGUI.lib` are x64. Build using the IDE/MSVC toolset and Windows SDK paths currently selected by `dll/build.ps1`; keep `I:\xcide` a build-script default/configuration, not a Rust source constant. Link `lib/XCGUI.lib` plus the Windows system libraries only where the relevant crate uses them. The C++ build currently uses `/std:c++17 /EHa /utf-8 /MT` and links XCGUI, Win32, Winsock, BCrypt, XmlLite, Shlwapi, OLE, GDI, WIC, WinHTTP and Advapi32. Rust should own its own runtime and avoid cross-runtime allocation; resolve CRT/static-link details in the eventual mixed-link prototype before selecting a release profile. XCGUI remains an import dependency from the IDE installation, not vendored code. Keep OS calls behind `xcmcp-host-win`; no non-Windows fallback is part of the product contract.

The build entrypoint remains `dll/build.ps1` until an approved migration updates it. Rust outputs must be x64 and named `plug_xcmcp.dll`; package/install paths and binary audits must not select a C++ DLL by accident. Do not make a Rust build claim of successful XCGUI linking until built against the actual local IDE toolchain and library.

## Dual stack and cutover

There is one implementation owner for each exported symbol and one listener per IDE process. `XC_MCP_BACKEND=cpp|rust` (default `cpp`) is the agreed future build/runtime selector; it chooses implementation at build/composition time, not two simultaneously initialized DLLs. Until Rust passes ABI, health, MCP, lifecycle and functional parity gates, production remains C++ and Rust must not be packaged as the plugin. Keep the C++ implementation intact during parity work; do not change its behavior to make a Rust comparison pass. Remove the temporary selector only after Rust is the sole tested implementation and the rollback window has closed. The selector is a migration contract; adding it to current C++ behavior is outside this task.

## Required adoption gates

For a Rust implementation release, prove x64 plugin load and all four entry names; clean init/exit/re-init behavior; live health and identity under two IDE processes; 92/92 tools with matching schemas; MCP error/notification/batch behavior; workspace session isolation/undo/redo; UI-thread affinity and bounded unload; C++ baseline parity on existing relevant `test/` scenarios; actual XCGUI/MSVC link and binary audit. No Rust functional gate is asserted by the workspace skeleton.
