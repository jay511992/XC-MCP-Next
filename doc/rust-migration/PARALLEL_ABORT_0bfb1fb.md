# Windows parallel-test abort on 0bfb1fb

The original default `cargo test --workspace --offline` abort is retained in
these local logs:

- `E:\Data\Temp\xcmcp-workspace-cdb-run.log`
- `E:\Data\Temp\xcmcp-cargo-cdb\9988-xcmcp_host_win-4d0e1764e7457a91.log`
- `E:\Data\Temp\xcmcp-cargo-cdb\5560-xcmcp_host_win-4d0e1764e7457a91.log`

The failing binary was
`rust/target/x86_64-pc-windows-msvc/debug/deps/xcmcp_host_win-4d0e1764e7457a91.exe`;
the failing test was
`ui_dispatch::tests::owner_shutdown_cancels_queued_work_and_returns_after_wndproc_unwinds`.
The debugger recorded `0xC0000409`, subcode `0x7 FAST_FAIL_FATAL_APP_EXIT`,
while Rust's test thread was aborting after a panic. The preceding diagnostics
show the UI test command timed out, then `wait_until` timed out inside its
message-loop closure.

The defect was the test harness's synchronous `on_ui` helper being used for a
closure that itself waited for a worker to enqueue dispatcher work. On timeout,
the closure panic escaped the UI test thread without completing the command;
the test owner then timed out in `on_ui`, unwound, and `UiLoop::drop` called the
same timeout-prone synchronous helper again. The second panic during unwinding
made Rust abort the process with `FAST_FAIL_FATAL_APP_EXIT`; this was not an
IDE memory-write or arbitrary host-call failure.

The regression uses a posted UI barrier with explicit entered/release channels,
waits for the worker queue from the test owner, and only then permits owner
shutdown. UI test commands now catch and return panic payloads, and the loop
owner posts `WM_QUIT` and joins without a second panic while unwinding. A focused
regression also forces a UI command failure from a separate owner thread and
confirms the process survives that cleanup path.
