# Sharing socket slots between wasm and the native stack

2026-11-26. The wasm kernel now depends on `akuma-net` with default features
disabled. Both the kwemu host bridge and the smoltcp backend use
`SocketTable` for stable, fixed-size socket indices. Each backend keeps its
transport payload and synchronization. Wasm also uses the shared
`SocketAddrV4` and Linux socket flag constants.

Native builds keep smoltcp as the default feature. That feature explicitly
enables the NIC's smoltcp device adapters. The native rump-only build can use
the raw NIC without pulling in smoltcp. The wasm build excludes the native
NIC crate entirely. The socket table uses an explicit zero vacancy tag.
With an ordinary `Option` the compiler used a nonzero niche for vacant wasm
sockets, putting their receive buffers in the module's initial data rather
than zero-initialized memory.

The VFS serves reads and writes at explicit offsets. The state for an open
description still belongs above the filesystem. The native `KernelFile` in
`akuma-exec-core` uses a heap-backed shared offset, a mount and inode identity,
and an inode pin. The wasm descriptor currently carries its offset inline.
Directory batching now uses the same Linux ABI encoder as the native syscall
glue, including byte names and the last complete record's cursor.

Unkernel already has a JSPI implementation of `wasm_switch_to` in
`js/core/kernel.ts`. It supplies stack suspension when the host and kernel
agree on the task lifecycle and entry points. Using it with `akuma-exec`
also requires the guest address-space and user-entry seams. The current host
bridge continues to use kwemu and restartable syscalls. [Earlier crate reuse decisions](AKUMA_WASM_CRATE_REUSE.md)

The wasm source directory went from 4,076 to 4,042 physical lines.
`cloc_akuma.py` counted 3,241 code lines. The release module is 492,284 bytes.
The shared table adds eight mutation sites to `akuma-net`. The wasm kernel
loses four and the ABI crate loses one. Unsafe-site counts did not change.

Wasm64 Clippy and all 15 guests passed on both checkpoints. The isolated
Node v26 runs returned `HTTP/2 200`, `HTTP/1.1 200 OK`, and the
`/dev/null` redirect marker. Host tests passed with and without smoltcp.
Build checks passed for amd64 headless and for the AArch64 smoltcp and
rump-only devbox profiles. All four budget checks passed.
