# Live candidate 0bfb1fb requires repairs

Candidate: `0bfb1fb`, on top of the accepted path-discovery commit `de1fb91`.
The candidate is not adopted into `rust-integration` yet. Its typed runtime
service, weak transport ownership, numeric diagnostic identities, version-guarded
parse access, and native-dialog fixture are useful additions. The remaining
issues below affect the requested functional completion or acceptance.

## Default parallel tests aborted

The producer reported one `cargo test --workspace --offline` run ending with
`0xC0000409`. A subsequent serial 117-test run and a separate parallel host-win
run passed. Neither explains the abort. The live implementation owner is
investigating the original log, failing binary and exception, then a targeted
reproduction. Acceptance needs the cause, a repair where warranted, and the
default parallel test path; forcing serial execution is not a repair.

## Large output panes still lose the supported read path

`xcmcp-ide-tools/src/lib.rs:470` passes the caller's output limit (60,000 by
default) to `HostContext::editor_text`, then rejects any truncated snapshot.
The host implementation reads only the prefix up to that limit. Consequently,
an output pane larger than 60,000 UTF-16 units makes even the ordinary default
call unavailable instead of returning its last lines. Nonpositive `maxChars`
also remains unimplemented.

`src/tools.cpp:463-517` reads the measured full text before applying tail lines
and the response limit. Restore that behavior through an owning host API with
checked allocation and cancellation. Do not use row APIs: the baseline records
that those row counts can be stale. Cover a large pane with a small requested
tail, the nonpositive limit modes, Unicode boundaries, and cancellation.

## Path compatibility is incomplete

`scoped_path` at `xcmcp-ide-tools/src/lib.rs:1646` still includes only project
and module-library roots. It never adds the discovered plugin directory.
`src/tools.cpp:1891-1928` explicitly allows that root for file reads and editor
file writes without `allowOutsideProject=true`. Use `HostPaths.plugin_file`'s
parent and preserve the existing boundary checks.

`ide_root_path` also prefers a valid `XC_IDE_ROOT` over the actual installation.
The C++ `ideRootDirW` first derives the installation from the loaded plugin and
uses that environment variable only as fallback. Preserve that precedence so a
stale environment value cannot redirect module writes to another installation.
This does not change the separate explicit `workspace_ide` override contract.

## Dialog inspection caches mutable registry state

`xcmcp-host-win/src/dialogs.rs:313` calls `xcg_message_adapter` for every
XCGUI object-range check. The adapter at line 1183 is a process-long `OnceLock`
that stores the initial registry minimum, maximum and table pointer. Those
values describe live objects, not immutable PE identity. New handles or a
changed table can be incorrectly rejected or read through an obsolete table.

The same dependency makes all public XCGUI control traversal depend on the
private XMsg image/layout check. In the C++ baseline the private adapter gates
only the otherwise unreadable XMsg body; supported public control text remains
a separate path.

Cache immutable image/export validation only. Read and validate current object
registry state at the owning UI boundary where needed; keep public traversal
separate from private-body capability. Add isolated regression coverage for
objects created after the first snapshot, destroyed/replaced objects, and
public-body traversal when the private-body layout is unavailable. Do not load
the candidate into the user's IDE to obtain that evidence.

## Transcript counters were given a different meaning

The new transport `Transcript` retains two summary rows per exchange, never
flushes them, and reports retained rows as `mcpLogPending` and ring eviction as
`mcpLogDropped`. Plugin composition fixes pane/visible/rows/lines to false/zero.
The existing `src/mcp_log.cpp` contract is an actual visible pane: pending means
queued UI work, lines counts flushed records, and drops includes queue/post
loss. It also records RPC/tool summaries and framing-error responses.

The README accurately describes the new ring buffer, but that does not approve
the product or metric change. Restore the original log-pane and counter behavior
using the evidenced event-11 callback and UI lifecycle, or retain it as an
explicit unimplemented product capability with the exact missing safe callback
teardown evidence. An unreadable in-memory ring is not completion of that
behavior. Resolve the init-event registration timing against `src/plugin.cpp`
and `doc/abi.md:129-139`; the six-second delay must remain for normal host work.

## Stopped transport generations accumulate until plugin unload

`xcmcp-transport/src/server.rs:309` moves every stopped generation into
`retired`, and line 513 drains that vector only during `stop()`. Ordinary
stop/start cycles therefore retain all generations, thread handles and runtime
resources for the lifetime of the plugin. Reap completed generations during
normal lifecycle progress while never joining the current request or its
still-running response. Keep the final unload join as a backstop.

The restart test uses fallback-port mode. Cover explicit-port restart too:
`start()` currently attempts a bind before the old accept thread has been
joined or its listener closure established. A coordinator's one-shot real
loopback harness using an explicit port passed, so no failure is claimed from
that run; add a controlled accept-exit ordering test to settle the race instead
of relying on scheduling. The harness is at
`E:/AIWork/orca/task-briefs/xc-mcp-rust-20261212/review-transport`.

## Parse-write guards need direct regression evidence

The tag `ts=69DB26DC,image=597000` and RVA `0x4B83EC` are supported by
`doc/abi.md:703-709` and the C++ source. The new Rust test establishes only that
the test executable is rejected. Add owned-memory or injected-memory-boundary
coverage for the accepted write/readback path and refusal without mutation for
wrong identity or memory protection. Cover cancellation after a possible write
and write/readback failure as `OutcomeUnknown`. Do not execute reset against
the user's running IDE during this phase.

Subsequent static inspection resolved the immediate type-20/21 implementation:
both enqueue plugin events, and the type-21 string-copy path dereferences the
baseline tool's null payload when its queue is active. See `PROBE_EVIDENCE.md`.
`xc_probe_cmd` must remain rejected until a valid payload contract and receiving
callback/ID semantics are established; do not port the unsafe baseline call.
