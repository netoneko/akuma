# Wasm kernel: the runtime seam, the descriptor seam, and one ephemeral-port counter

Date: 2026-11-26. Branch `unkernel-poc`, after
[the shared transfer loop](AKUMA_WASM_IO_AND_EXEC_REUSE.md).

This pass looked for the largest remaining overlap between `kernel.rs`, `fs.rs` and
`net.rs` and the crates. It found two seams that would add code, not remove it, and
one duplicate that was also a bug.

## The native runtime through JSPI: not smaller

`unkernel`'s `js/core/kernel.ts` implements `wasm_switch_to` as a JSPI suspending
import: one wasm stack per task, with `ret_from_fork` started through
`WebAssembly.promising`. The Akuma PoC does not run on that host. `poc/akuma/host.mjs`
(253 lines) imports only `host_write`, `host_now_ns` and `host_wall_ns`, and drives
`kernel::step` from a loop. Blocking is a restart (`kernel.rs` module doc).

Running `akuma-exec` as written would need all of the following:

- `akuma-exec`: 5,704 code lines. It does not build for wasm64: `akuma-switch`
  fails on `akuma_exec_core::thread::Context`, which has only AArch64 and x86_64
  layouts.
- `akuma-switch` (227), `akuma-user-access` (579) and `akuma-el0-entry` (111):
  stack switching, user copies with a fault trampoline, and the user-mode entry.
  These hold 14 `asm!` sites that would need wasm counterparts.
- `akuma-mmu` (2,405): AArch64 descriptors. kwemu walks sv48 tables (`sv48.rs`),
  so the page-table half would need a second encoding.
- `host.mjs` would have to take on `kernel.ts`'s resumer map, task drop and
  `ret_from_fork` contract.

The wasm scheduler, fork, exec and wait in `kernel.rs` total 623 lines, and
`akuma-exec-core` already supplies `ProcessInfo`. No version of this swap ends with
less code. The restart model stays.

## `KernelFile`: not a smaller descriptor

`akuma_exec_core::process::KernelFile` holds a `String` path, an
`Arc<AtomicUsize>` cursor, an `Option<Vec<DirCacheEntry>>` and an `InodePin`. Every
`open` allocates, and `dup` and fork clone an `Arc`. The wasm `Fd` is a 16-byte
`Copy` value in a fixed 64-entry `akuma-fdtable` table, so open, dup and fork
allocate nothing today. Adopting `KernelFile` would make those paths allocate and
would bring the native mount-id and pin machinery to a filesystem that has one
mount and stable inode numbers.

The cursor difference is pinned rather than fixed. Wasm `dup` and fork copy the
offset, which `fs.rs`'s module doc states and no guest test depends on. Sharing it
would need a fixed slot table of open-file descriptions. That would be new code,
not reuse.

`fs.rs`'s `S_IF*`, `SEEK_*` and `TMPFS_MAGIC` constants exist in no crate. The amd64
kernel spells `0o140_000` as a literal. Moving them would shift lines without
removing any, so they stay.

## `net.rs`: the byte ring and the datagram queue stay

The host writes received bytes straight into the socket's ring through
`akuma_net_rx_buf`, so the ring must be fixed memory at a stable address. The
`akuma-pipes` buffers are heap-backed (`VecDeque`/`BTreeMap`).
`akuma-tokio-kernel-core::ring::Ring` is an overwrite trace ring. Neither fits.

## Fix: three ephemeral-port allocators, one of them seeded

Local ports came from three counters:

1. `akuma_net::socket::alloc_ephemeral_port`, private and smoltcp-gated. It
   served `bind(0)`, `connect` and `socket_send_udp`, and so every DNS query.
2. `akuma_net::smoltcp_net::consts::alloc_ephemeral_port`, which served only
   the in-kernel `tcp_connect`.
3. The wasm kernel's `NEXT_PORT`, which wrapped at 65000.

`smoltcp_net::init` seeded only counter 2 from the RNG. Its comment claimed "the
first DNS query after boot no longer leaves from 49152", but DNS drew from
counter 1, which always started at 49152. The seed never reached it. Counters 1
and 2 could also hand the same port to two sockets.

The fix keeps counter 1, makes it public and ungated, and adds
`seed_ephemeral_port`, which `init` now calls. It deletes counter 2, its duplicate
`EPHEMERAL_PORT_START`, and wasm's `NEXT_PORT`. The new host test
`the_seed_moves_the_shared_ephemeral_counter` pins that the seed moves the counter
every allocator uses.

Kernels affected: the main AArch64 and amd64 kernels (every smoltcp build). They
now start DNS, `bind(0)`, `connect` and UDP source ports at the seeded offset. The
wasm kernel now wraps at 65535 instead of 65000. Rump-only builds compile the
counter but never seed it. `akuma-net-nic`'s ingress filter keeps its own
`EPHEMERAL_START` (49152) as a range test, not an allocator. `akuma-net` depends on
that crate, so it cannot import the constant.

## Counts

| | Before | After |
| --- | ---: | ---: |
| wasm `src/` physical lines | 3,887 | 3,884 |
| wasm `src/` code (`cloc_akuma.py`) | 3,105 | 3,102 |
| `akuma-net/src` code (`cloc_akuma.py`) | 3,160 | 3,155 |
| `net.rs` physical lines | 603 | 600 |

That is 8 production code lines fewer across the two crates, plus a 10-line test.

## Verification

- `akuma-net` host tests: 60 passed (smoltcp); 13 passed (`--no-default-features`).
- Clippy `-D warnings`: wasm64 `akuma-kernel-wasm`; host `akuma-net --all-targets`
  and `--no-default-features --features rump`.
- `cargo check --release` (AArch64) and amd64 `headless`: clean apart from the
  existing `unused dependency akuma-irq-lock` warning.
- `check_budgets`, `check_unsafe_budget`, `check_addr_params`,
  `check_user_ptr_params`: all ok.
- `poc/akuma/build.sh test`: 15 of 15 guests `ok` (`/tmp/akuma-wasm-guests-ephemeral-port`).
- Node v26 curl run over `rootfs-curl.tar`: `HTTP/2 200`, `HTTP/1.1 200 OK`, and
  `redirect-ok` with the `/dev/null` redirect hiding its output; exit 0.
- Release module: 488,166 → 488,201 bytes. The 35 bytes are the shared
  `AtomicU16` counter and `seed_ephemeral_port`, which replaced a plain `u16`.

## Still open

- Wasm `dup` and fork copy a file offset, where Linux shares one open-file
  description. This is pinned above, not fixed.
- No tested pure function exists for the wrap at `EPHEMERAL_PORT_END`. The seed
  range (at most 65,151) cannot reach it, and a test that drains the shared static
  would race the other tests.
