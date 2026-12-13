# Workspace acceptance review of b085673

This is the historical review of the first concrete backend candidate. The
coordinator accepted the repairs in `586311a` and `8a170c9` after checking the
implementation and focused regressions against this report and its follow-up.
The implementation and repairs are adopted on the integration branch as
`34c0722`, `b1a6d6a` and `c80373c`. See the [integrated results](IMPLEMENTATION_STATUS.md) for plugin and
private compiler acceptance.

The producer reports default-parallel offline workspace tests, formatting,
warnings-denied Clippy and the 92-tool inventory check passing at `8a170c9`.
The added regressions exercise native project creation/example copying and
history/undo, XML normalization, missing-parent errors, selected-project
dry-run validation, compatible preview cache reuse, and HTTP body limits.
Rust 1.75 was unavailable during this review. The later integrated workspace
[passed on Rust 1.75.0](IMPLEMENTATION_STATUS.md#minimum-supported-rust-version).
C++ regression tests establish the baseline only.

The original findings below explain why `b085673` alone was not accepted.

The independent non-process review is retained at
`E:/Data/Temp/xcmcp-workspace-acceptance-review-b085673-task-ce2afb81.md`.
The coordinator reviewed process/native boundaries separately. Source locations
below refer to b085673 in `rust-complete-workspace`.

## Process completion must include descendants and helper threads

`native/process.rs:1829-1843` skips process termination when the root has exited,
unregisters the job and joins stdout/stderr readers while `OwnedChild` still holds
the job. A descendant inheriting either writer keeps the readers blocked. The
job's kill-on-close cannot run until the function returns. `runtime_test` has the
same join order at 2605-2619; `OwnedChild::terminate` also immediately returns on
root exit at `host-win/src/workspace_native.rs:1399-1402`.

An isolated fixture spawned a short-lived root and a six-second descendant on
the private desktop. Root exit took 15 ms. Both readers were still blocked after
100 ms; calling `OwnedChild::terminate()` did not release them. Explicit
`ProcessTree::terminate()` allowed both joins to finish at 116 ms. Source and
output are in `E:/AIWork/orca/task-briefs/xc-mcp-rust-20261212/review-process/`.

Root exit is not whole-job exit. Terminate/reap the remaining owned descendants
before joining readers, while preserving the root's observed exit code. Retain
ownership until helper joins finish. The cancellation return in
`runtime_test:2596-2603` also drops both join handles and leaves the owner entry
behind: route success, cancellation and error through one cleanup path. A
successful workspace shutdown must not return with detached DLL reader threads.
Use a root-exits/descendant-holds-pipes regression and a cancelled scenario that
proves its readers are joined.

## Cancellation must interrupt the private HTTP exchange

`PrivateIde::invoke` notices cancellation/deadline, then calls `sender.join()` at
`native/process.rs:474-491` before terminating the uncertain private IDE. The
synchronous helper at `host-win/src/workspace_native.rs:254-420` applies WinHTTP
per-stage timeouts but has no total deadline or cancellation input. A peer that
keeps sending data can keep each read alive after the tool's deadline.

A loopback-only fixture using the actual helper with a 100 ms timeout sent 20
bytes 40 ms apart: the helper succeeded after 776 ms. The caller's join therefore
does not enforce its own timeout. The scratch source and `http-result.log` are
beside the process fixture above. Do not detach the sender as a workaround.
Provide an owned, interruptible request with a total budget, close/abort it before
joining on cancellation, and preserve OutcomeUnknown after dispatch.

`NativeWorkspaceHost::shutdown` currently joins the idle reaper before terminating
jobs (`native/mod.rs:57-65`). The reaper can be in a health request or a 15-second
graceful close (`process.rs:625-690`) outside the later ten-second active-call
wait. Stop/wake owned I/O and jobs before joining helpers; cover cancellation and
reaper shutdown with a bounded stalled-peer fixture, without running an IDE.

## Restore process planning and preview compatibility

The C++ `processTool` returns a normalized argument plan with `operation` and
optional selected `project` before process-specific inspection for dry-run
build/runtime/ide_call (`src/workspace_process.cpp:1211-1216`). Rust instead
inspects an executable/scenario or looks up a running instance first, and returns
different plan fields (`process.rs:1228-1236,1710-1756,2246-2310,1094-1130`). A
dry-run IDE call with an unowned instance or a planned executable that does not
yet exist consequently fails where C++ returns a plan. Restore the existing
entry-point behavior and exact planning fields.

Preview indexes are persistent compatibility data. C++ hashes the lowercased
resolved project path plus `|recipe`; Rust omits lowercasing
(`process.rs:2952-2956`). Existing indexes can become undiscoverable and a Windows
case-only spelling change produces a different index. C++ also includes the
ambiguous executable candidate list in the fingerprint; Rust omits that list
(`2803-2864` versus C++ `1329-1348`), so changing from two to three executables
can return a stale cached warning. Restore the baseline fingerprint/index inputs
and response fields, including the absence of an `exe` field for the project
recipe and no new `created` field. Test existing-index discovery, case variants
and ambiguous-candidate invalidation.

## Resolve selection, serialization and file compatibility

The independent review establishes these corrections:

- `registry.rs:197-235` resolves the default active project only for a subset of
  tools. Match C++ fallback for every non-session call with no explicit/stored
  project. Cover module removal, relative editor paths and project-only module
  listing. Named sessions remain isolated; call-scoped overrides stay scoped.
- Serialize each session's snapshot, operation and successful selection commit
  as one call. Individual store-method locks currently permit stale snapshots
  (`registry.rs:164-192`, `domain.rs:72-109`). Distinct sessions may proceed
  independently. Failed and dry-run calls still do not commit.
- Normalize safe parent segments before enforcing the resolved-root policy.
  `native/mod.rs:441-447` rejects all `..`, including paths that remain inside
  the permitted project. Do not weaken resolved symlink/traversal checks.
- Reject NUL-containing decoded text. Match C++'s CRLF-boolean encoding rule:
  CR-only source becomes LF on write, rather than retaining CR-only newlines.
  Independent scratch checks confirmed the NUL acceptance.
- Reject leading-space ZIP path segments, matching the existing filename
  validator. The independent fixture confirmed Rust currently extracts such a
  member where C++ labels it unsafe.

The new blanket installation-write prohibition is not C++ parity. The original
worker brief incorrectly described it as an existing protection. The preserved
product contract allows writes authorized by existing path/project rules;
restore those conditions rather than inventing a new permanent restriction.
This does not authorize acceptance tests to modify the actual installed IDE:
use temporary installations and projects only. Keep explicit guards where the
corresponding original operation already has them.

## Preserve the Rust and crate boundaries

The newly selected quick-xml 0.41 requires Rust 1.79; the workspace still declares
Rust 1.75. Choose dependencies compatible with the declared minimum and adapt
callers, rather than silently raising the minimum. Check the resolved dependency
set, not only successful compilation with the available newer compiler.

Remove the added `workspace -> ide-tools` dependency. Keep one canonical live
catalog as raw JSON in core, consumed by both tool crates. The coordinator has
authorized moving the unchanged catalog and exposing
`xcmcp_core::LIVE_TOOL_CATALOG_JSON`; this keeps core free of serializer or
platform dependencies and avoids constructing an unrelated live handler merely
to list schemas. Handler ownership remains in ide-tools and composition remains
in plugin. Update the direct include and documentation with the move.
