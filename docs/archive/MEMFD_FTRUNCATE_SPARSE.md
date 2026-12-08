# memfd cost on ext2: a sparse `ftruncate`, then memfds moved to a memory filesystem (2026-12-08)

**Status:** both halves fixed: ext2 grows sparsely, and memfds no longer live on ext2 (fix 2).

## Symptom

Firefox on the yoga7 scrolls slowly where Chrome is smooth. `[PSTATS]` from the kiosk showed glycin's image
loaders spending about 600 ms in each `memfd_create` call. glycin creates a memfd per decoded image, sizes it
with `ftruncate`, and maps it shared.

**Correction (same day):** that `[PSTATS]` reading was wrong. On amd64 the per-process stats were recorded with
x86_64 syscall numbers and named with the asm-generic table, so x86_64 281 (`epoll_pwait`, the loader's idle wait)
printed as `memfd_create` (see fix 3). memfd was not what stalled glycin. The ext2 and memfd costs below were
measured directly with probes and stand on their own.

## Measured (amd64 under KVM, virtio-blk; Linux on the host for comparison)

A probe does `memfd_create`, `ftruncate(1 MiB)`, maps it `MAP_SHARED`, reads then writes every page, `munmap`s
and closes, ten times:

| step (10 rounds) | Linux | Akuma before | Akuma after |
|---|---|---|---|
| `memfd_create` | 1.2 ms | 280 ms | 140–440 ms |
| `ftruncate` 1 MiB | 0.9 ms | 4,552 ms | 12–14 ms |
| read faults, 256 pages | 234 ms | 234 ms | same |
| write faults | 1.7 ms | 1.6 ms | same |
| `munmap` (write-back) | 17 ms | 27,600 ms | unchanged |

`pwrite` of 4 KiB costs 2.2 ms even over an existing block (Linux: 0.02 ms). 64 KiB writes cost 17 ms each.

## Cause

1. **`ftruncate` grow allocated and zero-wrote every new block.** `truncate_inode_locked`'s extend called
   `ensure_block(_, true)` per block, 256 allocations and zeroed writes per MiB, each flushed. Linux leaves a
   hole. ext2 reads already return zeros for a hole (`read_at`, `read_inode_data`).
2. **Every ext2 write is synchronous.** `write_inode_locked` ends in `flush_meta`, which pushes every dirty block,
   bitmap, group descriptor and the superblock to the device before the call returns (the "sync" durability class
   in `EXT2_WRITEBACK_DESIGN.md`). A shared mapping's write-back (`akuma-syscalls-glue` `flush_shared_write`) calls
   `write_at` once per present page, so 1 MiB is 256 synchronous writes. A memfd is on ext2 because
   `memfd_create` creates and unlinks a file in the host's `/tmp`.

## Fix (1)

The extend leaves a hole: only an existing partial last block has its tail zeroed. Pinned by
`ftruncate_extend_is_sparse` (a 1 MiB grow allocates no block, one write into it allocates one, everything else
reads zero). This also lets a truncate grow an extent-mapped (ext4) file, which `ensure_block` refuses.

## Verified

- `cargo test -p akuma-ext2`: 148 tests; with `--features ext4`: 175.
- amd64 boot suite: 769 passed, 0 failed.
- On an image repaired with `e2fsck -fy`: the probes ran, a file was grown, shrunk, re-grown and poked at 4.5 MB,
  then `sync`. `e2fsck -fn` is clean, and `debugfs dump` matches the guest's md5: a 9 MB file using 24 KiB of
  blocks, zero past its first 5000 bytes.

## Fix (2): memfds in RAM

`akuma-vfs`'s `MemoryFilesystem` (tmpfs) could not hold a memfd: a file's inode number was a hash of its path and nothing
could address it, so an unlinked file was simply gone. Rather than add a second in-memory filesystem, it was given ext2's
contract: files are inodes in a table that directory entries name, the by-inode operations, `truncate`/`fallocate` (it
had neither, so `ftruncate` on tmpfs failed), a filesystem identity (one counter shared with ext2 now,
`text_busy::next_fs_identity`; ext2 had its own), and an unlink that keeps a pinned inode as an orphan until the
`InodePin` of the last fd or mapping drops. Every Akuma kernel mounts one at `/dev/shm`
(`akuma_vfs_glue::fs::mount_dev_shm`).

`memfd_create` moved from the amd64 kernel into `akuma_syscalls_glue::mem::sys_memfd_create`, so AArch64 has it too
(it had none). It creates in the host's `/dev/shm`, falling back to `/tmp` on a kernel with no `/dev/shm` (the tokio
kernels).

Same probe, amd64 under KVM, 10 rounds:

| step | Linux | ext2 (before) | `/dev/shm` |
|---|---|---|---|
| `memfd_create` | 1.2 ms | 280 ms | 3.9 ms |
| `ftruncate` 1 MiB | 0.9 ms | 4,552 ms | 48 ms |
| map, touch, `munmap` | 255 ms | 27,874 ms | 180 ms |
| 4 KiB `pwrite` x 256 | 5.6 ms | 577 ms | 8.6 ms |

After 40 memfds `/dev/shm` shows 0 bytes used and `MemFree` is unchanged: orphans are freed once their fd closes.

**Verified:** `cargo test -p akuma-vfs` 84 (new: inodes outlive their name while pinned, max-size growth),
`akuma-isolation` 111, `akuma-primitives` 95; amd64 boot suite 770/0 (the mount-count check now expects `/dev/shm`).
AArch64 under TCG (`SMP=1`, the gate runbook's recipe) with a Rust probe as init: 10 rounds of memfd, `ftruncate`,
shared map, write, `munmap`, `pread` back, all bytes correct, `/dev/shm` empty after (`MEMFDPROBE PASS`); the boot's
own tests 297 passed, one TCG latency check (`test_epoll_socket_waker`) over its bound.

**Size:** the AArch64 image was 23.9 KB under `mkbin.sh`'s 4 MB cap. A `BTreeMap` of inodes put it 672 bytes over;
the slab (`Vec<Option<FileInode>>`) brought it to 4,182,688 bytes (+12.3 KB, 11.6 KB of room left).

A freed memfs inode number is reissued (lowest free slot), so `free` calls the inode-freed hook, which moved from
`akuma-ext2` to `akuma_vfs::inode_freed` (ext2 re-exports it): the page caches drop a dead file's pages before its
number names another file (`SELFHOST_ZERO_PAGE_HUNT.md` §15).

## Fix (3): `[PSTATS]` on amd64 named the wrong syscalls

`akuma_exec::process::syscall_name` is the asm-generic table, and the amd64 entry recorded raw x86_64 numbers into
`syscall_stats` and the BKL holder tag. Every amd64 `[PSTATS]` line and `[BKL]` tag was mislabelled: x86_64 281
`epoll_pwait` read `memfd_create`, 46 `sendmsg` read `ftruncate`, 202 `futex` read `accept`, 0 `read` read
`io_setup`. Glue also counted the calls amd64 forwards to it, a second time in asm-generic numbering.

The amd64 entry now records `usermode::stats_nr(nr)`: the call's aarch64 number via `akuma_syscalls_abi`
(a legacy spelling as its modern one, an x86_64-only call in bucket 510, `amd64_only`), and glue's
`process_stats` is off on x86_64. The table's own `memfd_create` entry was 281 (`execveat` on aarch64); it is 279.

The yoga7 run that exposed it: Firefox's content-process `IPC I/O Child` showed 29,790 "`memfd_create`" calls
taking 178 s; an `LD_PRELOAD` shim logging every real `memfd_create` counted 106 in a minute, 16-85 us each.

Earlier amd64 readings that relied on the names are suspect, e.g. `networking.md`'s sshd `accept=N` tell (on amd64
that bucket was `futex`).

**Verified:** amd64 boot suite 774/0; on the yoga7 the same run reads `futex=..` for the waits and
`mmap`/`madvise` in single milliseconds.

## Firefox scrolling on the yoga7 after all three

A local page frames the site and scrolls it 6000 px down and back by `requestAnimationFrame`, logging frame rate
and the worst frame per pass (`devtools.console.stdout.content`):

| page | pass 1 | later passes |
|---|---|---|
| akuma.sh | 31 fps, 71 frames over 50 ms, worst 2.0 s | 69-74 fps, 0-3 frames over 50 ms, one 1.0 s stall |
| live.akuma.sh | 48 fps, 50 over 50 ms, worst 1.8 s | 85-97 fps, 2 over 50 ms, one 1.1 s stall |

Warm scrolling is smooth; the first pass over new content is not. Syscalls in the visible content-process threads
are cheap and rare, so the first-pass cost is not syscall time.

## Still open

- **The first pass over new content** (31-48 fps, stalls up to 2 s) and **a ~1 s stall every few passes**. Not
  syscalls; next suspects are page faults (first-touch of tile and image memory) and the compositor. `[PSTATS]`
  dumps more threads than the kernel log keeps, so the parent, compositor and GPU threads are lost to the tail.
- A file's data is one heap `Vec`: a 9 MB `wl_shm` buffer is 9 MB of kernel heap plus the shared mapping's frames.
  Page-granular storage (or serving the shared frames directly) would halve that.
- `memfd_create` falls back to ext2 on the tokio kernels, which mount no `/dev/shm`.

## Background

- `EXT2_WRITEBACK_DESIGN.md`, `EXT2_PERFORMANCE_AUDIT.md`: why ext2 writes are synchronous.
- `FIREFOX_FORKSERVER_CLONE_STACK.md`: the run that got Firefox up.
