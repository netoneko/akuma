# memfd cost on ext2: a sparse `ftruncate`, and the write-back still open (2026-12-08)

**Status:** the `ftruncate` half is fixed and verified. The write-back half is measured and open.

## Symptom

Firefox on the yoga7 scrolls slowly where Chrome is smooth. `[PSTATS]` from the kiosk showed glycin's image
loaders spending about 600 ms in each `memfd_create` call. glycin creates a memfd per decoded image, sizes it
with `ftruncate`, and maps it shared.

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

## Still open

- **The write-back.** 2.7 s to `munmap` 1 MiB of dirty shared pages. Linux backs a memfd with shmem and never
  writes it anywhere. The candidates are a RAM-backed memfd (an in-memory filesystem that supports unlinked,
  pinned inodes; the one in `akuma-vfs` is path-based and does not), or skipping the per-write `flush_meta` for an
  unlinked inode. Neither is started.
- Whether Firefox's scrolling goes through memfds (Wayland `wl_shm` buffers) is not measured yet. Count
  `memfd_create`, `munmap` and `msync` time in `[PSTATS]` during a scroll on the yoga7 before choosing.
- `memfd_create` itself is 14–44 ms per call (create and unlink, each flushed).

## Background

- `EXT2_WRITEBACK_DESIGN.md`, `EXT2_PERFORMANCE_AUDIT.md`: why ext2 writes are synchronous.
- `FIREFOX_FORKSERVER_CLONE_STACK.md`: the run that got Firefox up.
