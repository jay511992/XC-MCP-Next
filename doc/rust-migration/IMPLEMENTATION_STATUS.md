# Rust implementation and acceptance status

**C++ remains the production default.** The Rust candidate includes the
`ModuleLease` change (`2ea7ed1`) and the `complete_init` race fix (`baea244`).
The private IDE runs used disposable copies of IDE 3.3.9 x64 and the
`ide-acceptance` feature. The default release excludes the test controls.

## Current implementation

The plugin connects MCP over HTTP to both tool registries. The
[migration matrix](../RUST_MIGRATION_MATRIX.md) lists all 92 registered
schemas, checked against the C++ catalogs:

- **30 live IDE tools.** The plugin supplies the UI dispatcher, typed Windows
  host and transport controls. Both tool crates read the live catalog from
  `xcmcp_core::LIVE_TOOL_CATALOG_JSON`. `xc_probe_cmd` retains its schema but
  refuses execution.
- **62 workspace tools.** The session layer handles four operations. The
  plugin selects `NativeWorkspaceHost` for the other 58 and retains it to stop
  owned processes and helper threads before releasing the host.

## What the private IDE run verified

The [private IDE harness](../../test/rust-migration/private_ide.py) exercised
selected live and workspace calls. The 92-tool count covers registration and
schemas.

- **Tools:** The workspace tools built a project in a nested private IDE and
  ran the program. A second build with an undefined function returned a
  diagnostic on line 2 and no executable.
- **Dialogs:** `private_ide.py --dialogs` opened a Win32 `MessageBoxW` and an
  XCGUI `XMsg` in turn. For each visible, same-process popup, `xc_get_dialogs`
  returned the expected title, multiline Chinese text and stable window identity.
  A 128-character limit kept the entire emoji at the boundary. The next full
  read restored the original text and closing the popup returned the list to
  empty. PID `37216` loaded and unloaded the DLL on UI thread `5704`. The
  Win32 client capture matched the fixture. XMsg returned a blank `PrintWindow`
  surface, so its visual appearance remains unverified.
- **UI:** The `log-pane` feature is off by default. With `ide-acceptance`
  enabled, the [MCP output pane](LOG_PANE_DESIGN.md) showed the selected
  `MCP 输出` tab and request metadata without obscuring the editor or adjacent
  controls. The capture recorded the pane rectangle and group state.
- **Normal shutdown:** Load, UI work and unload ran on the same thread.
  Event-11 callback entries and returns balanced.

## Integrated DLL lifecycle

The [IDE loader](HOST_EXIT_EVIDENCE.md) calls `FreeLibrary` even when exit
fails. After the `complete_init` fix, the integrated plugin passed all
`LoadLibraryW`/`FreeLibrary` harness scenarios, including clean unload,
retention after failed cleanup and an explicit owner-thread retry. In the
[failed-return IDE run](HOST_EXIT_EVIDENCE.md#measured-normal-and-failed-exits),
the host called exit once and did not retry. The fault followed successful
resource cleanup. Recovery from an actual active-resource failure in the IDE
remains unverified.

## Reproduce the focused IDE checks

Run from the repository root on Windows with the installed IDE and Python
fixture dependencies. Both scripts use private desktops and temporary projects.

```powershell
$target = Join-Path $PWD 'rust/target/dialog-acceptance'
cargo +1.75.0 build --manifest-path rust/Cargo.toml -p xcmcp-plugin --features ide-acceptance --release --locked --offline --target x86_64-pc-windows-msvc --target-dir $target
python -X utf8 -B test/rust-migration/private_ide.py --dialogs
python -X utf8 -B test/rust-migration/failed_exit_ide.py --dll (Join-Path $target 'x86_64-pc-windows-msvc/release/plug_xcmcp.dll')
```

Each test writes `result.json` under `rust/target/dialog-acceptance` or
`rust/target/exit-acceptance`. The longer build/run test uses
`rust/target/ide-acceptance` and `private_ide.py` without `--dialogs`.

## Minimum supported Rust version

Rust 1.75.0 passed the locked, offline all-features workspace tests for
`x86_64-pc-windows-msvc` and built the acceptance and default release DLLs.
`dumpbin /exports` on the default release reported exactly `OnInitPlug`,
`OnPlugInit`, `OnExitPlug` and `OnPlugExit`.

## Earlier evidence by revision

These results apply to the indicated revisions, not to the combined DLL.

| Revision | Evidence |
|---|---|
| `9c6700d`, `160ab3c` | The initial seven-crate candidate passed 107 offline tests, formatting, Clippy, inventory validation, an x64 MSVC release build and a four-export check. The later Windows path test covered `host_paths()` returning the actual `ide_root` and `plugin_file`. |
| `34c0722`, `b1a6d6a`, `c80373c` (from `b085673`, `586311a`, `8a170c9`) | Native workspace regressions covered session serialization, file and encoding rules, XML, archives, preview cache compatibility and owned process cleanup. |
| `c9c2f64`, `7ea02a6` | Four pane tests used a real Win32 notification window and injected XCGUI operations. The later private IDE capture supplied the visual evidence. |
| `0bfb1fb`, `1da8050`, `0c10344`, `3e64479` | A test barrier timeout followed by a second panic during cleanup caused the original parallel `0xC0000409` abort. The repaired suite passed 132 tests in parallel. The loaded-DLL harness exercised rollback and failed cleanup. Later dialog tests distinguished windows, elements and shapes. |
| `b01ab23` | The private IDE harness and pane capture recorded the earlier targeted run and visible layout. |
| `b6cb6d9` (separate lifecycle candidate) | Eight isolated loader scenarios exercised lease acquisition, rollback, immediate loader release and owner-thread retry. The default-parallel suite passed 134 tests; the release DLL retained four exports. |

## Remaining limits

`xc_probe_cmd` stays disabled. Static inspection shows type 21 reads the C++
tool's null UTF-16 payload and types 20/21 enqueue plugin callbacks 13/14.
Enabling these operations requires a valid payload and recipient/effect
contract, not a confirmation flag. The documented crashing tree traversal and
destructive XCGUI editor replacement also remain excluded; their established
filesystem alternatives are retained. See [probe evidence](PROBE_EVIDENCE.md).
