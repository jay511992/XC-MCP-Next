# This IDE unloads a plugin even when its exit callback fails

## Observed loader behavior

Static inspection on 2026-12-12 of `I:/xcide/炫彩IDE.exe` found that the
plugin loader ignores the return value of `OnPlugExit` / `OnExitPlug` and
immediately calls `FreeLibrary`. Returning `FALSE` cannot keep this build's
plugin module loaded.

The inspected x64 PE has `TimeDateStamp=0x69DB26DC`,
`SizeOfImage=0x597000`, and preferred `ImageBase=0x140000000`. Addresses below
are RVAs relative to that image base. This finding is specific to that binary.

The PE exception directory bounds the unload function at
`0x1AFFF0..0x1B00C9`. Its relevant instruction sequence is:

```text
1B0044  lea  rdx, [OnPlugExit]
1B004B  mov  rbx, [rdi + rax]       ; plugin HMODULE
1B004F  mov  rcx, rbx
1B0052  call [GetProcAddress]
1B0058  test rax, rax
1B005B  jne  1B0072
1B005D  lea  rdx, [OnExitPlug]
1B0064  mov  rcx, rbx
1B0067  call [GetProcAddress]
1B006D  test rax, rax
1B0070  je   1B0074
1B0072  call rax                   ; invoke whichever exit alias was found
1B0074  mov  rcx, rbx
1B0077  call [FreeLibrary]         ; no test of the callback's EAX result
```

`OnPlugExit` is preferred; `OnExitPlug` is only its missing-symbol fallback.
The export-name strings are at RVAs `0x3F11C0` and `0x3F11D0` respectively.
The `GetProcAddress` and `FreeLibrary` import slots are at RVAs `0x372280`
and `0x372288`.

## The loader clears the bound-event list before exit

At `0x1B0004`, the unload function reads the plugin manager's event-list begin
pointer from `[rcx+0x38]`; at `0x1B000B`, it copies that value to the end pointer
at `[rcx+0x40]`. This happens before the module loop and exit callbacks. The
normal caller passes the manager at `main_object+0x1CB0`; with the main object
at RVA `0x4B75A0`, the list's begin/end slots are `0x4B9288` / `0x4B9290`.

The `SET_BIND_EVENT` branch at `0x1B0279..0x1B02B1` appends `Data.v[0]` to
that same list: it reads the end slot at `0x4B9290`, checks capacity at
`0x4B9298`, stores the pointer, and advances the end by eight bytes. Event
dispatch functions `0x1B0E40` and `0x1B0EA0` iterate the manager's
`+0x38..+0x40` range. Thus this loader stops new iteration over registered
`funSet` callbacks before unloading plugins.

This normal-path list clearing does not prove an already-running callback has
unwound and says nothing about separately registered XCGUI window callbacks.
The log-pane lifecycle must handle those callback sources separately.

## Normal exit follows the UI loop

The direct call chain found in the PE is:

```text
1ADA20..1ADE67  application entry function
  1ADE16 -> 2F4F6C -> XCGUI!XRunXCGUI
  1ADE22 -> 1A9F60                 ; after XRunXCGUI returns
  1ADE27 -> 2F4F72 -> XCGUI!XExitXCGUI

1A9F60..1AA1AE  main-object cleanup
  1A9FDF -> 1AFFF0                 ; plugin unload loop above
```

This establishes the normal exit call order on the caller's stack. The private
IDE measurements below confirm owner-thread cleanup for the tested normal
close. The static chain does not cover indirect or exceptional exit paths.

## Measured normal and failed exits

Both runs used a disposable copy of this IDE build on a private desktop.
Results are saved under `rust/target/` in the integration worktree.

- **Normal cleanup:** `ide-acceptance/result.json` records PID `31096` and
  thread `28872` for DLL load, initialization, UI callbacks, `exit.ok` and DLL
  unload. Every observed callback entry had a matching return. The process
  exited with code `1`, with no recorded unhandled exception.
- **Failed return:** [failed_exit_ide.py](../../test/rust-migration/failed_exit_ide.py)
  armed a one-shot fault only beside the copied acceptance DLL. It returned
  `FALSE` after `RuntimeResources::shutdown()` succeeded, before releasing the
  module lease. `exit-acceptance/result.json` records PID `29136` and thread
  `32240` for load, UI work and the only exit call. The sequence was
  `exit.enter`, `exit.injected_failure_after_cleanup`, `exit.retained`.
  The IDE did not retry before process termination. No DLL-unload event was
  observed; the process exited with code `1`, without an unhandled exception
  or forced termination.

The failed-return run measures this build's response to one normal close with
an injected failure after cleanup. It does not demonstrate recovery from a
real failure with active resources, or establish retry behavior on other host
paths. The plugin must not depend on the IDE retrying.

## Rust containment and loader-harness evidence

The plugin acquires `ModuleLease` before creating runtime resources. A clean
initialization rollback or successful first owner-thread exit releases that
extra reference while the loader still owns its original reference. A refused
exit or failed cleanup retains the lease for the rest of the process. An
owner-thread retry can release the remaining runtime resources, but cannot
release the retained module reference: the loader may already have called
`FreeLibrary`, making it the last reference to executing code.

The [isolated loader harness](../../rust/crates/xcmcp-plugin/tests/loader_harness.ps1)
uses real `LoadLibraryW` and `FreeLibrary` calls. Its eight scenarios cover
lease-acquisition failure before resource creation, clean init failure and
panic rollback, failed rollback, successful first exit, off-thread exit and
shutdown panic. After failed rollback or exit, it releases the loader's
reference, executes an in-DLL callback through the retained dispatcher, then
explicitly retries cleanup on the owner thread. Cleanup removes the dispatcher
while the DLL stays loaded. Clean first-exit and rollback cases unload normally.
The integrated harness passed; its explicit retry is not evidence that the IDE
performs that retry.

Normal cleanup still requires owner-thread dispatcher destruction, worker and
process shutdown, and pane-callback retirement. The recorded IDE events cover
the observed normal path, not every indirect callback schedule or a callback
selected before shutdown but not yet entered. Failure-only retention contains
blocked cleanup; it does not make that cleanup complete.

The inspection used `pefile` for imports, strings and exception-directory
function bounds, and Capstone for x64 instructions. The reproducible local
reader is
`E:/AIWork/orca/task-briefs/xc-mcp-rust-20261212/inspect-ide-lifecycle.py`;
`--rva 1afff0` prints the unload function, and `--rva 1ada20 --rva 1a9f60`
prints its normal caller chain.
