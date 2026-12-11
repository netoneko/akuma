# Writable `MAP_SHARED` file mappings (both kernels)

**Grade: C** — landed 2026-09-22, verified on bare metal the same day, one
caller (ParityDB via akuma-miot's `storeprobe`) exercised end to end. Made
coherent across processes 2026-10-03 (§ "Shared between mappers"); SQLite's
multi-process WAL and concurrent goose sessions verified on the metal.

> **Both kernels since 2026-11-12.** The design below began on amd64; step 6 of
> `proposals/AKUMA_MM_CONVERGENCE.md` made it AArch64's too and deleted AArch64's
> `SharedFileMapping` record (private frames, eager, single-mapper write-back). The table is
> `crates/akuma-exec/src/shm.rs`, `mmap`/`munmap`/`msync`/`madvise` are glue's, and the two
> fault paths each call `shm::fault_page`/`shm::map_existing`
> ([`../../archive/AKUMA_ONE_SHARED_WRITABLE_TABLE.md`](../../archive/AKUMA_ONE_SHARED_WRITABLE_TABLE.md)).
> A change to `mmap::plan` must still be checked against **both** fault paths.

`mmap(MAP_SHARED, PROT_WRITE)` on a regular file used to be `ENOSYS` on this
target: coherence needs either a page cache or write-back, and neither
existed. It is now served by **demand-paged fills plus whole-region write-back**, and
since 2026-10-03 the demand-paged pages are **shared between every mapper**
(§ "Shared between mappers" below):

- `akuma-syscalls-mem::mmap::plan` marks the request `is_shared_writable` and
  — since this change — leaves it `file_lazy_eligible` like every other file
  mapping. The old rule excluded it ("stay resident so pages can be written
  back") and was wrong in the other direction: parity-db maps
  `len + ~1 GiB` of **reserve address space** per file, and an eager fill of
  that is a gigabyte of zero frames.
- glue's `sys_mmap` refuses a shared-writable request whose fd is
  not opened for writing (`EACCES`) or has no inode — a `/dev` node,
  or no path. The region then carries **both** records: `file` (the
  `FileBacking` the demand-fill reads from, per fault, with the file's
  *current* bytes) and `shared_write` (a `MmapRegion::SharedWriteBack`:
  mount, inode, offset, path).
- Write-back runs on **`munmap`** (`unmap_range`, which snapshots the
  overlapping shared-writable regions *before* detaching anything), on
  **`msync`** (glue `sys_msync`), and on
  **`madvise(MADV_DONTNEED)`** (`release_shared_write` flushes and drops the
  caller's table pages, never zeroing them). The flush walks the region's **present leaves** — not the
  region's frame list, which an eager fill does not populate and a CoW break
  does not update — and writes each page whose offset is below the file's
  size *queried at flush time* through `akuma_vfs_glue::write_at`. No dirty
  tracking: whole pages, I/O spent, never bytes miswritten.
- Write-back reads the file's size through the fd's inode (`metadata_open_file`), and
  flushing does ext2 I/O with no region or address-space
  lock held: the walk collects, the locks drop, then the writes run.

## Shared between mappers (since 2026-10-03)

A lazy shared-writable region (both `file` and `shared_write` set; the normal case) is served from
the **shared writable page table**: `crates/akuma-fpcache-rw` holds the decisions (host-tested)
and `akuma_exec::shm` the lock, the refcounts and the copies, for both kernels. Every process that maps page
`p` of a file maps **one frame**, writable and never CoW-marked, for as long as any of them maps
it. That is the coherence SQLite's WAL index (`-shm`) depends on.

- **Lifetime.** An entry exists exactly while some address space maps its frame. The count is the
  PMM's CoW refcount (`1 + mappers`). `munmap`, exit and `execve` write back, then reap the
  entries whose frames the unmap released (`shm::reap_released`), never by a blanket sweep: an
  entry nobody maps may hold a killed mapper's unflushed stores. Nothing evicts it for capacity.
- **Readers.** A page of a read-only (or private read-only) mapping of the same file maps the
  table's frame while an entry exists (`shm::map_existing`), the page straddling EOF included, as
  Linux's one page cache would give it. A private *writable* mapping never does: its stores would
  land in every mapper. On AArch64 `PROT_READ` is EL0-executable, so an executable mapping takes
  this path too and the fault does the I-cache maintenance.
- **Fill.** A miss reads the file's *current* page, so a mapping made before the file grew still
  sees the new bytes, and publishes it. A lost publish race adopts the winner's frame. A
  `write(2)` that races the fill is caught by per-inode-bucket generations and the page is re-read.
- **`write(2)`/`pwrite`/`ftruncate`/hole punch** (`akuma_vfs_glue::MappedFileHooks`) are copied
  into, or zeroed in, every mapped frame they overlap. A write-back, whose source is the frame
  itself, is skipped.
- **`fork`** shares these pages by identity, like `MAP_SHARED|MAP_ANONYMOUS`. It reads the
  **thread-group leader's** region list: until 2026-10-03 a fork from a worker thread read the
  thread's own, empty, list and CoW-split the parent off every shared page.
- **`MADV_DONTNEED`** drops the caller's mapping and keeps the page. **`mprotect`** never
  CoW-marks an identity-shared page. **`mremap`** carries the region's records.
- **Write-back target.** A flush writes through the recorded path while that path still names
  the mapping's `(mount, inode)`. Once it does not (an `unlink`, a rename, or an
  unlink-and-recreate), it writes **by inode** (`akuma_vfs_glue::fs::write_at_open_file` →
  `Filesystem::write_at_by_inode`). The mapping's pin keeps the inode alive. Before 2026-10-08 such
  a flush was skipped. The bytes were then lost as soon as the last *mapper* left, even though a
  peer still held an fd or a not-yet-faulted mapping. On Linux they live as long as any reference
  does. Chromium unlinks every shared-memory file right after creating it, so this was its path.
  Writing by inode also keeps the 2026-10-03 guarantee that an unlink-and-recreate never writes
  into the *new* file.
- **`ftruncate`/`fallocate` on an unlinked fd** size the inode, not the path
  (`truncate_open_file`/`fallocate_open_file`). Chromium creates, unlinks, *then* sizes. By path
  that was `ENOENT`, the file stayed at 0 bytes, and every later write-back fell past EOF.

Probes: `userspace/probes/forktest/c_stress/shmcoh.c` (two lines, both `YES`) and `shmwrite.c` (13
rungs, one per path above). `chromeprobe.c` (2026-10-08) adds the case where a file is unlinked
before being sized, mapped untouched in one process, and written by another that then exits. Driver: `scripts/utils/amd64_shmwrite_check.py`. Stress:
`scripts/benchmarks/sqlite_wal_stress.py {procs,mixed,spawn}`. History:
[`../../archive/AKUMA_AMD64_SHARED_WRITABLE_PAGES.md`](../../archive/AKUMA_AMD64_SHARED_WRITABLE_PAGES.md).

## What this does **not** promise

> **Corrected 2026-10-03.** This section used to say "no page cache means no cross-mapper
> coherence" and, on the same day, that the gap had become load-bearing (SQLite, goose).
> Mappers are coherent now (above). What is still not promised:

- **`read(2)` does not see a mapping's unflushed stores.** Writes flow file → frames, never
  frames → file, except by write-back (`munmap`, `msync`, `MADV_DONTNEED`, exit, `execve`).
- ~~**Read-only and private mappings are not part of the table.**~~ **Corrected 2026-11-12:**
  a read-only fault maps the table's frame while a writer has one (§ "Readers"). What remains: a
  reader that faulted its page *before* the writer's first fault keeps the file's older bytes
  until it faults again.
- ~~**A rename under a live mapping** makes its write-backs skip.~~ **Corrected 2026-10-08:**
  write-back goes by inode once the path no longer names it (above). What remains: an
  **overlay** box writes by inode to its upper layer only, so a write-back to a file that lives
  in a lower layer and has lost its name is refused rather than written into the shared image.
- **Stores past the file's current EOF** are dropped by the write-back. The caller extends with
  `ftruncate` or `write`, as parity-db and SQLite both do.
- **A mapping whose fd has no inode identity** is refused (`EACCES`).
- **A process killed with unflushed table pages** leaves them in the table, unflushed, until
  another mapper flushes or the inode is freed.

## The three bugs this uncovered (all fixed same day)

1. **ext2 `truncate` answered `Ok(())` for extend.** "Extending would require
   allocating blocks — not implemented; bun only shrinks" — and then returned
   success. Every `ftruncate`-extend was a silent no-op, which made
   `parity-db`'s `set_len`-then-write pattern a zero-byte file. Extension now
   allocates zero blocks (`ensure_block(_, zero_leaf = true)`), zeroes the
   tail of the old EOF's block, and reports ENOSPC honestly if allocation
   fails. Host test: `akuma-ext2::tests::ftruncate_extends_with_zero_blocks`.
2. **`posix_fadvise` had no table row** (x86_64 221, asm-generic 223 — the
   one place the two ABIs are *allowed* to agree on this table is checked by
   name in `akuma-syscalls-abi`'s tests). parity-db `try_io!`s it after
   opening every file, so ENOSYS aborted the whole open. The handler returns
   0: advisory by Linux's own contract, and there is no readahead state to
   tune.
3. **The demand-fill path is growth-tolerant by construction** — the fill
   reads the file's current bytes per fault — which is why shared-writable
   mappings could join the lazy path rather than needing an EOF snapshot at
   `mmap` time. `SharedWriteBack` deliberately carries no `filesz` for the
   same reason.

## Verified

`dist/storeprobe` (akuma-miot) — fresh ParityDB open, 256 appends, read-back,
compact, rewind, **reopen across a process boundary**, 64 KiB value — all 7
stages on real bare metal (`ssh akuma`, the trashcan) and under the amd64
QEMU loop, after previously dying at stage 6 with `ENOSYS` on the metal.
The amd64 boot suite matches the stock baseline (`--local-only --smp 1`:
731 passed, the one pre-existing `lazy path` flake unchanged). `miot node`
survives `kill`/reboot over a grown database, supervised by `herd`, on the
trashcan.

Background: found from akuma-miot, where ParityDB's `MmapMut` died at
`reopen` on the physical box with `ENOSYS` — see that repo's
`docs/TOPOLOGY.md` `node5` section for the deployment and
`crates/miot-store/src/bin/mmapprobe.rs` for the raw-syscall probe that
pinned the original refusal (which **segfaulted** rather than returning
`ENOSYS` — the refusal lived inside `plan`'s eager arm, and the probe's
4th shape never came back). The full investigation, including the two
silent-wrong-answer bugs the new path exposed and the probe series that
eliminated the suspects: [`../../archive/AKUMA_AMD64_SHARED_WRITE_MMAP.md`](../../archive/AKUMA_AMD64_SHARED_WRITE_MMAP.md).
