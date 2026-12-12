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

This establishes the normal exit call order on the caller's stack. It supports
owner-thread cleanup after the UI loop, but does not measure the actual init
and exit thread IDs, cover indirect/exceptional paths, or prove a dispatcher
window remains valid at that point. The isolated IDE acceptance must record
those facts and exercise successful cleanup.

## Required Rust behavior

The existing owner-thread check and synchronous dispatcher destruction remain
necessary. The plugin must also keep its code resident if cleanup fails; merely
retaining Rust objects and returning `FALSE` leaves their callbacks and workers
exposed to the loader's unconditional `FreeLibrary`.

The live-runtime implementation owns this repair and an isolated loader
regression that deliberately calls `FreeLibrary` after a rejected exit.
Successful owner-thread shutdown must still join workers and release resources.
Any failure-only retention policy must state its recovery and unload limits;
unconditional permanent pinning is not a substitute for normal cleanup.

The inspection used `pefile` for imports, strings and exception-directory
function bounds, and Capstone for x64 instructions. The reproducible local
reader is
`E:/AIWork/orca/task-briefs/xc-mcp-rust-20261212/inspect-ide-lifecycle.py`;
`--rva 1afff0` prints the unload function, and `--rva 1ada20 --rva 1a9f60`
prints its normal caller chain.
