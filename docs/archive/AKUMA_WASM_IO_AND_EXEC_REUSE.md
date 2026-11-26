# Reducing wasm syscall and exec code

2026-11-26. Three checkpoints reduced the wasm source directory from 4,042
to 3,887 physical lines. It started at 4,894 before the earlier rootfs and
socket work.

The file syscalls share one transfer loop for read, write, pread64 and
pwrite64. The backing store remains byte-addressed and the descriptor owns
its sequential position. Positional calls keep their own offset. The
native `KernelFile` bundles a shared heap-backed offset with mount and
inode pins. The wasm rootfs uses stable inode numbers and the wasm
descriptor still copies its position on dup and fork. Adopting the native
type would change that behavior and require a mount and inode adapter.

`akuma-user-walk` now supports NUL-terminated reads into caller-owned
storage and the stack-buffer transfer shared by files, pipes, TCP sends,
and the zero and random devices. Each transfer keeps the existing buffer
size and returns the completed prefix on a later fault. The console
continues to hand guest pages directly to the host without an intermediate
buffer. `pipe2` gives its two descriptors the references already supplied
by `akuma-pipes`. The filesystem uses the shared Linux `Timespec` ABI for
the modification timestamp.

Wasm builds against `akuma-exec-core` and uses its `ProcessInfo` ABI type
and address. Fork uses the inherited `akuma-fdtable` table directly to
retain descriptors, removing the temporary vector. Scheduler wakeup and
`wait4` share the child scan. Program and interpreter loads share the
archive-or-scratch read path. The machine still runs kwemu in a single
host loop and resumes blocked calls at the guest syscall instruction.
Reusing the full native process runtime would require a wasm implementation
of the stack switch, task entry, wakeup, address-space and user-access
contracts. See [the earlier runtime and backend analysis](AKUMA_WASM_SOCKET_TABLE.md).

The VFS memory backend owns file bytes and would copy the root image into
the heap. The ext2 backend uses copied blocks and UTF-8 path names. The
[earlier filesystem analysis](AKUMA_WASM_CRATE_REUSE.md) records the
wasm build and RAM-device verification of ext2.

`cloc_akuma.py crates/akuma-kernel-wasm/src/` counted 3,241 → 3,105
production lines. `akuma-user-walk` gained 41 production lines, so the
two directories together lost 95. The release wasm went from 492,284
to 488,166 bytes. Unsafe sites stayed at 24 in the wasm crate. The mutation
ratchet went from 298 to 267 in wasm and from 12 to 21 in user-walk.

| File | Before | After |
| --- | ---: | ---: |
| eventfd.rs | 112 | 112 |
| fs.rs | 597 | 530 |
| heap.rs | 31 | 31 |
| host.rs | 82 | 82 |
| kernel.rs | 638 | 623 |
| kw.rs | 195 | 195 |
| lib.rs | 178 | 178 |
| mem.rs | 155 | 155 |
| net.rs | 610 | 603 |
| pipe.rs | 123 | 95 |
| poll.rs | 165 | 165 |
| process.rs | 342 | 331 |
| rootfs.rs | 81 | 81 |
| sv48.rs | 369 | 357 |
| syscall.rs | 364 | 349 |
| Total | 4,042 | 3,887 |

## Verification (2026-11-26)

- Wasm64 Clippy (`-D warnings`): clean.
- Host tests: 69 passed; all four budget checks passed.
- `poc/akuma/build.sh test`: 15 of 15 guests `ok`
  (`/tmp/akuma-wasm-guests-chunk-reuse`).
- Node v26 curl run over `rootfs-curl.tar`: `HTTP/2 200`,
  `HTTP/1.1 200 OK`, and `redirect-ok` with the `/dev/null` redirect
  hiding its output; exit 0 (`/tmp/akuma-wasm-network-chunk-reuse`).
