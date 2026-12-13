# Type 20/21 probes are plugin events, and the type-21 payload is invalid

Static inspection on 2026-12-12 of `I:/xcide/炫彩IDE.exe`
(`TimeDateStamp=0x69DB26DC`, `SizeOfImage=0x597000`,
`ImageBase=0x140000000`) resolves the immediate behavior of the two branches
previously described as safe defaults in `doc/abi.md` section 13. The findings
below are instruction-level evidence, not results of executing either probe.
All addresses are RVAs.

## Type 21 dereferences the null payload supplied by the C++ tool

`src/tools.cpp::doProbeCmd` zeroes `Data`, sets only `type=cmd_id` and
`id=arg0`, and calls `funSet`. Therefore `Data.v[0]` is null.

The exact type-21 path is:

```text
1B0CB9  mov  r8, [rcx+8]        ; Data.v[0]
1B0CBD  mov  edx, [rcx+4]       ; Data.id
1B0CC0  lea  rcx, [4E8B60]     ; live task queue
1B0CC7  call 28AB00

28AB0F  cmp  qword ptr [rcx], 0 ; queue's destination HWND
28AB13  mov  rbx, r8
28AB1B  je   28ABB4             ; return only if queue is inactive
...                            ; allocate a task containing a UTF-16 string
28AB69  mov  rdx, rbx          ; still Data.v[0]
28AB6F  call 134060

134060  mov  r8, -1
134070  inc  r8
134073  cmp  word ptr [rdx+r8*2], 0
134079  jne  134070
13407B  jmp  68060              ; copy the measured string
```

When the queue is active, the first string read dereferences address zero for
the baseline tool's payload. There is no null check or substitution before
that read. The queue is initialized with the main HWND at
`0x1A1619..0x1A1623 -> 0x28A580`; its inactive early-return path is not a
safe operating-mode guarantee.

## Both types enqueue callbacks to installed plugins

Type 20 at `0x1B0CA4` passes `Data.id` and `Data.v[0]` to `0x28AA60`.
That producer creates task kind `0x78`, stores the ID and raw payload, and
posts `WM_USER+1` (`0x401`) to the queue HWND. Type 21 at `0x28AB00`
creates task kind `0x79`, copies the UTF-16 payload, and posts the same message.

The consumer at `0x1A6650` pops these tasks through `0x28A5E0`.
The jump table at `0x1A6B8C`, indexed by `task_kind-0x65`, maps:

| Task kind | Consumer branch | Plugin callback dispatcher | Callback type |
|---|---|---|---|
| `0x78` | `0x1A6A69` | `0x1B0E40` | `13` |
| `0x79` | `0x1A6A81` | `0x1B0EA0` | `14` |

Each dispatcher forms a callback payload containing that callback type,
the caller's `arg0` as the ID, and the queued data pointer. It iterates the
registered plugin event list until a callback returns nonzero or the list
ends. The effects therefore depend on installed plugins and their handlers
for types 13/14 and the selected ID. Neither branch is a read-only query.

## Read-only pane query in Rust

The IDE SDK `plug_test/plug.h` describes `data_getHELE_` (type 6). The Rust
adapter uses the same UI-thread pane lookup as the output reader. It accepts
only `cmd_id=6` with `arg0` set to 1001, 1012 or 1101 and requires both
`allow_unsafe=true` and `confirm="I-UNDERSTAND-THE-RISK"`. The response keeps
`unsafe=true` for compatibility with the command classification and returns
`rc` and the grouped 128-byte diagnostic dump.

In the private IDE 3.3.9 release run, all three pane IDs returned `rc=1` and
nonzero handles. The confirmation fields cannot enable other command IDs.

## Consequence for the Rust port

Do not port the zero-payload type-21 call or advertise type 20/21 as verified
safe diagnostics. Keep both event commands disabled while preserving tool discovery
and input validation. The rejection can now identify the
invalid UTF-16 payload and asynchronous plugin-event semantics, rather than
claim that the immediate implementation is wholly unknown.

A future executable operation needs an explicit payload contract and evidence
for the target plugin callback/ID and its effects. Passing an empty string
instead of null would avoid this one dereference but would change the baseline
payload and still dispatch a potentially mutating event; it is not a faithful
or proven-safe implementation of the existing tool.

The same local PE reader documented in `HOST_EXIT_EVIDENCE.md` reproduces these
paths with `--span 1b0ca4:1b0ccc`, `--span 28aa60:28abc4`,
`--span 134060:134080`, `--rva 1a6650`, `--rva 1b0e40`, and `--rva 1b0ea0`.
