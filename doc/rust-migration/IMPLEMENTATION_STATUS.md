# Rust implementation and acceptance status

**The build scripts default to C++.** The Rust release candidate passed
all 18 functional scenarios and seven single-DLL tests on disposable copies
of IDE 3.3.9 x64. The packaged DLL uses the default release features. Separate
instrumented runs covered dialogs, pane callbacks and exit behavior.

## Current implementation

The plugin connects MCP over HTTP to both tool registries. The
[migration matrix](../RUST_MIGRATION_MATRIX.md) lists all 92 registered
schemas, checked against the C++ catalogs:

- **30 live IDE tools.** The plugin supplies the UI dispatcher, typed Windows
  host and transport controls. Both tool crates read the live catalog from
  `xcmcp_core::LIVE_TOOL_CATALOG_JSON`. `xc_probe_cmd` supports the
  [read-only pane query](PROBE_EVIDENCE.md#read-only-pane-query-in-rust).
- **62 workspace tools.** The session layer handles four operations. The
  plugin selects `NativeWorkspaceHost` for the other 58 and retains it to stop
  owned processes and helper threads before releasing the host.

## Packaged release on a private desktop

On 2026-12-14, the default Rust release completed **199 calls across 18
scenarios** with zero failed, errored or skipped scenarios. Each of the 30
live and 62 workspace tools had at least one successful non-dry-run call.
The run covered saving edits, real compiler output, a nested IDE, Chinese
input and a click in the counter program, project selection and session
isolation. The process audit passed. The plugin logged `OnPlugInit`, its
loopback endpoint and `OnPlugExit` for PID 29296. The release selected
`MCP 输出` at startup. Two reads showed the appended line count growing
from 9 to 15 with zero drops. The selected tab and live summaries are
visible in `verification/pane.png` in the ZIP.

- Repeating the module list returned the same data. Cache hits rose from 0
  to 32 while misses stayed at 32.
- The three supported pane queries returned `rc=1` and nonzero handles.
  Command 1 was rejected. Commands 20 and 21 were never dispatched.
- The idle private IDE reported `before=0`, `after=0` and `wrote=true` for
  the reset. A separate status read confirmed zero. A nonzero reset was tested
  only against owned memory, outside the IDE.

The same DLL passed the seven single-DLL checks and the AMD64 binary audit.
The local ZIP `out/xc-mcp-next-single-dll-rust-win-x64.zip` contains the DLL,
installation instructions, build and audit reports, and `verification/` with
`report.json`, the catalog, all 199 call records and the interaction captures.
The seven-test report is `out/rust-single-dll-verification.json`.

To reproduce from the repository root with Rust 1.75.0, cached locked
packages, the IDE toolchain and Python fixture dependencies, run the following.
Use the new evidence directory printed by the functional driver in the last command.

```powershell
pwsh -File dll/build.ps1 -Backend Rust -IdeRoot I:/xcide
python -X utf8 -B test/test_single_dll_functional.py --backend Rust
python -X utf8 -B dll/verify.py --backend Rust --functional-report out/functional/<run>/report.json
```

## What the private IDE run verified

The separate [private IDE harness](../../test/rust-migration/private_ide.py)
used `ide-acceptance` to measure UI and lifecycle behavior. The packaged
release enables `log-pane` and excludes the test controls.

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
- **UI:** With `ide-acceptance`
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

`xc_probe_cmd` accepts only type 6 for pane IDs 1001, 1012 and 1101. Static inspection shows type 21 reads the C++
tool's null UTF-16 payload and types 20/21 enqueue plugin callbacks 13/14.
Enabling these operations requires a valid payload and recipient/effect
contract, not a confirmation flag. The documented crashing tree traversal and
destructive XCGUI editor replacement also remain excluded; their established
filesystem alternatives are retained. See [probe evidence](PROBE_EVIDENCE.md).
