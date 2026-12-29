# VFS / filesystems

Current-state architecture for the VFS layer, file descriptors, ext2, procfs,
mount namespaces, and pipes/PTY.

> **Stability: A (stable).** VFS/ext2/procfs were dormant from Mar 2026 until
> **2026-08-24 ("mount now works")**, which landed real `umount2`/`MS_REMOUNT`,
> multi-disk `mount(2)`, real `statfs`/`fstatfs`, and `/proc/mounts` +
> `/proc/filesystems` + `/etc/mtab` — see "Mount table" and "procfs" below.
> The `VFS_LOCK_OPTIMIZATION_PLAN.md` is planning, not a fire. Safe to trust;
> verify the SubdirFs box-root limitations if doing container rootfs isolation.

## VFS layer

`src/vfs/mod.rs` is the kernel glue: owns the global mount table
(`MOUNT_TABLE`), provides process-aware path resolution, re-exports types from
the `akuma_vfs` crate.

- **Mount table:** `Spinlock<Option<MountTable>>`. Global root is the ext2
  mount; boxes get a scoped namespace (see Namespaces below).
- **Every mount carries an id** (`ResolvedMount::id`, assigned by
  `MountSet::mount_with` from a counter private to `akuma-vfs`, never reused —
  including after unmount, and `replace_pristine_root` mints a fresh one). It is
  what makes an inode number mean something: an inode is only unique *within* a
  filesystem, and `mount(2)` can bring up a second ext2 whose numbers come from
  the same range. Anything storing an inode across time stores the pair —
  the file page cache's key, and `LazySource::File`. See
  [`../../archive/FPCACHE_MOUNT_IDENTITY.md`](../../archive/FPCACHE_MOUNT_IDENTITY.md).
  **Identity is assigned by the table, never reported by the filesystem**: a
  `Filesystem` that could declare its own id could claim another's cached pages,
  and those pages are mapped as executable text.
- **Resolution falls through to the global table.** `resolve_mount` tries the
  spawn override, then the process's namespace, then the global table — so a box
  whose namespace does not resolve a path reaches the host's mounts. A jailed box
  (`root_dir != "/"`) has a `SubdirFs` at `/`, and the `path == "/"` arm matches
  everything, so it never falls through; a box created with `root_dir == "/"`
  gets **no** namespace mount at all and therefore resolves everything globally.
- **`with_fs`** is the VFS critical-section entry (disables preemption before
  the spinlock — the priority-inversion fix). **Never `yield_now()` or do slow
  I/O inside** (see [`scheduler.md`](scheduler.md)).
- **CWD** per-process; `canonicalize_path` / `resolve_path` handle relative
  paths. See `archive/CWD.md`. Both are **single-allocation**: the returned
  `String` is the only thing allocated. `resolve_path` runs on every VFS
  operation (`resolve_mount` calls it before touching any mount) and used to
  cost three — a `format!` to join base and path, a scratch `Vec<&str>` of
  components, and the result. It now walks the two halves straight into the
  output buffer, handling `..` by truncating at the last `/`; feeding the
  halves in sequence is exactly canonicalizing their concatenation, so `..`
  still crosses the base boundary (`/a` + `../b` → `/b`) and still clamps at
  the root. `path_components` returns an iterator for the same reason —
  `akuma_ext2`'s `lookup_path_internal` walks it on every path resolution.
- **`write_at` syscall** (`archive/WRITE_AT_SYSCALL.md`) — the streaming write
  optimization that avoids slurping into kernel heap.
- **Remount / unmount** (`vfs/mod.rs:179,190`, `#[cfg(feature =
  "sc-containers")]`): `remount` flips the global table's stored `MS_RDONLY`
  bit; `unmount` refuses `/` (`FsError::PermissionDenied`) and otherwise drops
  the entry. Both operate on the global table only — a box's namespace mounts
  are composed from outside via `MOUNT_IN_NS` and torn down with the box, so
  neither of these can empty a box's namespace and trigger the `with_fs`
  global-fallback hazard below. Real since 2026-08-24 — before, `sys_umount2`
  returned `EPERM` unconditionally. Syscall boundary:
  [`syscalls/container.md`](syscalls/container.md) "mount / umount2".
- **`statfs`/`fstatfs`** (`vfs/mod.rs:660` `stats_for_path`, called from
  `syscall::fs`, not `syscall::container`): resolves a path the same way file
  operations do and returns the mount's real `FsStats` + `MS_RDONLY` as
  `ST_RDONLY`. Real since 2026-08-24 — before, `fstatfs` returned hardcoded
  numbers for every fd and `statfs` was undispatched. Detail:
  [`syscalls/fs.md`](syscalls/fs.md) "statfs / fstatfs".
- **`/proc/mounts` / `/proc/filesystems` / `/etc/mtab`** (added 2026-08-24):
  `render_mounts` (`vfs/mod.rs:687`) renders `/proc/mounts` rows
  allocation-free into a caller stack buffer while holding the mount locks,
  via `akuma_primitives::console::FmtBuf` — **not** a hand-rolled writer; the
  console-print rule (`console.md` "Printing rules") applies here too even
  though this isn't a console path, per the pre-commit hook's blanket
  `impl core::fmt::Write` grep. Mount set = the target process's namespace
  mounts, then any global mounts the namespace doesn't already shadow — the
  same set `with_fs` can actually resolve. **Box policy:** a boxed viewer sees
  *which* paths are mounted into it, never *where they came from* — the
  source column reports `none`; the host sees real sources. `/etc/mtab` is
  virtual too, intercepted before `with_fs` (`is_mtab`/`mtab_rows`,
  `vfs/mod.rs:628`) and rendered from the same live tables on every read —
  nothing is stored on disk, so it can never drift stale the way a real file
  would the moment a mount changes.
- **Multi-disk `mount(2)`** (added 2026-08-24): `crate::block` now tracks up to
  `MAX_BLOCK_DEVICES = 4` virtio-blk devices (`vda`..`vdd`,
  `crates/akuma-virtio/src/block.rs`), not just the boot disk. `mount(2)` with
  fstype `"ext2"` and a `source` device name calls
  `crate::vfs::ext2::mount_device(idx, Some(16 MiB))` — a fixed, small cache
  cap rather than the root's global budget, which never shrinks. See "ext2"
  below.

## File descriptors

`FileDescriptor` enum (`crates/akuma-exec/src/process/types.rs:138`):

| Variant | Backing |
|---|---|
| `Stdin` / `Stdout` / `Stderr` | console |
| `File(KernelFile)` | a VFS file handle: path, position, flags, **the inode `open(2)` resolved, and an `InodePin` on it** |
| `Socket(usize)` | smoltcp TcpSocket handle |
| `ChildStdout(Pid)` | a child process's stdout (used for PTY winsize routing) |
| `PipeRead(u32)` / `PipeWrite(u32)` | kernel pipe ends |
| `UnixSocket { rx, tx }` | AF_UNIX socketpair = two unidirectional kernel pipes (peer has rx/tx swapped) |
| `EventFd(u32)` | eventfd |
| `DevNull` / `DevUrandom` / `DevZero` | device nodes |
| `DevDsp { capture }` | virtio-sound `/dev/dsp`; `capture` = this open claimed the microphone ([drivers/microphone.md](drivers/microphone.md)) |
| `TapDevice` | `/dev/net/tap0` raw L2 frames (rump feature) |

**Shared FD tables:** `CLONE_FILES` shares the table across threads
(`archive/SHARED_FD_TABLES.md`). Across **fork** the table is copied (with
CLOEXEC stripping at exec). epoll fds are stripped on fork (not refcounted).

**Per-fd inode caching** (2026-08-27,
[`../../archive/EXT2_PER_FD_INODE_READ_PATH.md`](../../archive/EXT2_PER_FD_INODE_READ_PATH.md)):
`sys_openat` resolves the path to an inode once (`vfs::open_file_inode`) and
stores it on the `KernelFile`; `read`/`pread64` — and so `readv`/`preadv`/
`preadv2`, which route through them — then call `read_at_by_inode` instead of
re-running a full `lookup_path_internal` directory walk **per syscall**. Three
things follow:

- **An fd is bound to a file, not to a name.** It keeps reading what it opened
  after that name is unlinked or renamed over, which is what POSIX has always
  said and what path-based reads answered `ENOENT` to. The `InodePin` the fd
  holds is what makes reading by a reissuable number safe: ext2 defers the free
  of a pinned inode (`release_last_link`, and see `inode_pin`). `is_pinned` is
  conservative only through the per-region overflow count, because a pin
  `acquire` could not record is counted there. Inside the table its answer is
  exact: a key lives only in its own 32-slot window, so a full window without
  it means "not pinned". Answering `true` there kept unlinks deferred forever
  (`archive/INODE_PIN_CONGESTED_WINDOW.md`). A deferred free finishes at the
  **next ext2 write hold or `statfs` after the inode's last pin goes**, not at
  the next unlink: the pin table counts last-pin releases (`unpin_epoch`), and
  `write_state` drains when that count has moved since the mount last drained
  (`archive/UNLINKED_FILE_SPACE_RETURNED_LATE.md`).
- **`inode == 0` means "read by path"**, and that is the path every filesystem
  without inode addressing takes — procfs, synthetic nodes, a `MemoryFilesystem`
  *directory* — plus `/etc/mtab`, which must stay a resolve-time synthetic.
- **`MemoryFilesystem` (tmpfs) files are inodes** with ext2's contract: a number
  that survives `rename`, the by-inode operations, an identity from the shared
  `text_busy::next_fs_identity`, and an unlink that keeps a pinned inode as an
  orphan until its last pin goes (freed at the next operation on that mount).
  Its numbers start at `0x4000_0000`, clear of ext2's, because pins are keyed on
  the number alone. Data is a heap `Vec` per file; growth is fallible (`NoSpace`).
- **The host mounts a `MemoryFilesystem` at `/dev/shm`** on every Akuma kernel
  (`akuma_vfs_glue::fs::mount_dev_shm`), and `memfd_create` makes its files there
  ([`syscalls/mem.md`](syscalls/mem.md) § memfd seals).
- **The fd names its mount, so the path is not re-resolved.** `KernelFile` carries
  the mount id next to the inode, and `vfs::fs_for_mount_id` finds the filesystem
  by identity — searching spawn override, then the process's namespace, then the
  global table, the same order `resolve_mount` uses. If that mount is gone
  (unmounted, or re-rooted, which mints a new id) the operation **fails**; it must
  not fall back to the path, because resolving the path would hand this fd's inode
  number to whatever is mounted there now. That is the aliasing the id exists to
  prevent.
- **`fstat`, `statx(AT_EMPTY_PATH)` and `lseek(SEEK_END)` go by inode too**
  (`vfs::metadata_open_file` → `Filesystem::metadata_by_inode`), so they stay
  coherent with `read` on an unlinked-but-open fd. They did not, briefly:
  `fstat` answered `ENOENT` and `SEEK_END` answered `0` — silently reporting a
  live file as empty. Still path-based, and still failing on an unlinked fd:
  `ftruncate`, `fchmod`, `fallocate`, `flock`, and `newfstatat`'s dirfd (that
  one correctly — it is a base for a relative path, not a file identity).

## /dev

`/dev` is virtual, in the same shape `/etc/mtab` is: a resolve-time check ahead
of `with_fs` in `src/vfs/mod.rs`, **not** a mounted `Filesystem`. There is no
`DevFilesystem` and no `mknod` — the set is fixed at boot from what was actually
probed.

Two halves, deliberately kept apart:

| Concern | Where | Covers |
|---|---|---|
| **What exists** (`ls`, `stat`, `statx`, `access`, `chmod`) | `akuma_vfs::dev`, one table | `null`, `zero`, `random`, `urandom`, `dsp`/`audio`, `vda`..`vdd` |
| **What `open()` does** | `sys_openat`'s per-device blocks (`src/syscall/fs.rs`) | the same list, plus `vda`..`vdd` (raw block fd) and `/dev/net/tap0` |

`akuma_vfs::dev` (`crates/akuma-vfs/src/dev.rs`) is pure data: every entry is a
function of a `DevProbe` (`audio`, `block_slots`, `in_box`), so the whole table
is host-unit-tested with no boot. `src/vfs/mod.rs::dev_probe` is the only thing
that reads live state (`crate::audio::is_available`, `crate::block::device_name`,
`box_id`).

**Nothing on this path allocates.** All three tables (static, audio, block) are
`&'static [DevNode]`, `lookup` and `list` return iterators borrowing from them,
and `DevProbe` is a 3-byte `Copy` struct passed by value — so a `stat` on a
device path walks at most ten `&'static DevNode`s and allocates nothing at all.
The only `Vec` is the `DirEntry` listing `vfs::dev_entries` was going to build
anyway; "does `/dev` have any nodes?" is `list(probe).next().is_none()`.

`dev_node(path)` / `dev_node_named(name)` are the single lookup behind
every stat-family syscall — before 2026-08-25 `sys_newfstatat` and `sys_statx`
each hardcoded `/dev/null` and `/dev/zero` independently, so `/dev/random`,
`/dev/urandom` and `/dev/dsp` `open()`ed fine and `stat()`ed `ENOENT`
([`../../archive/DEVFS_MISSING.md`](../../archive/DEVFS_MISSING.md)).

Details that bite:

- **`open()` on `vda`..`vdd` returns a working raw block fd**
  (`FileDescriptor::BlockDev { idx, pos, writable }`,
  [`../../archive/RAW_BLOCK_DEVICE_FD.md`](../../archive/RAW_BLOCK_DEVICE_FD.md),
  implemented 2026-08-25) — `read`/`write`/`pread64`/`pwrite64`/`lseek`/`fstat`
  all work (`pread64`/`pwrite64` at their offset, the position untouched, up to
  64 KiB a call), backed by
  the block driver's byte-granular `read_bytes_at`/`write_bytes_at`
  (`crates/akuma-virtio/src/block.rs`), so no sector-alignment burden lands on
  the syscall layer. **Write-open of a *mounted* device is refused with
  `EBUSY`** (`crate::vfs::device_is_mounted`) — a raw write bypasses
  `Ext2Filesystem`'s cache, so this is what keeps a stray `dd` onto the
  mounted root (`vda`) from silently corrupting it. Reads are unrestricted on
  every device. `mount(2)` still resolves its `source` by *name*
  (`device_index_by_name` strips an optional `/dev/` prefix and never touches
  the filesystem or this fd machinery), so mounting a second disk needs none
  of this.
- **`/dev` itself is synthesized when the image has no real one**, otherwise
  `ls /dev` would fail at `open("/dev")` before reaching the listing.
- **A real on-disk node shadows a synthetic one**, matching how a mount point
  shadows an existing directory.
- **`/dev/net/tap0` is not in the table** — nested path, `open()`-only, rump
  feature. It is unaffected by all of the above.
- **`getdents64` asks the table for `d_type`** (`DT_CHR`/`DT_BLK`), because
  `DirEntry` carries only `is_dir`/`is_symlink` and would otherwise report
  `DT_REG`. The check is hoisted: non-`/dev` listings pay one string compare.

### Boxes get no synthetic /dev

A scope decision made 2026-08-25 to keep this simple, not a limitation
discovered. `DevProbe::in_box` (set when `box_id != 0`) empties the table, so a
box sees only whatever its own rootfs holds — the host's disks and sound card
never appear in a box's `ls /dev`. Two carve-outs:

- `null` and `zero` still answer `stat` in a box, because they did before the
  table existed and turning `stat("/dev/null")` into `ENOENT` inside a box would
  be a regression. They are still absent from the *listing* — the asymmetry
  preserves the old behavior rather than inventing new behavior for boxes.
- **`/dev/net/tap0` keeps working**, since it was never in the table and
  `sys_openat` is untouched. A `stack = rump` box's `rump_server` opens it to
  drive the NetBSD stack ([`rump-stack.md`](rump-stack.md)), so this is the one
  device a box genuinely needs.

Expand later if something asks for it; nothing does today.

## ext2

`src/vfs/ext2.rs` bridges `akuma_ext2` to the kernel block devices
(`KernelBlockDevice { idx }` → `crate::block::{read,write}_bytes_at` — VirtIO
block, `crates/akuma-virtio/src/block.rs`). Boot mounts device 0 (`vda`) at
`/`; `mount_device(idx, cache_cap)` (added 2026-08-24) mounts any other
registered device (`crate::block::device_index_by_name`), giving a runtime
data disk its own `Ext2Filesystem` instance with a small fixed cache rather
than sharing or re-committing the root's global cache budget. See "Mount
table" above and [`syscalls/container.md`](syscalls/container.md) "mount /
umount2".

- **`first_data_block`:** off-by-one fix (`archive/EXT2_FIRST_DATA_BLOCK_FIX.md`).
- **Directory-entry types follow `INCOMPAT_FILETYPE`.** A new entry stores its type byte only on a
  filesystem that declares the feature, else 0 (the byte is `name_len`'s high half there). `read_dir`
  trusts a nonzero byte only on such a filesystem; otherwise the inode decides whether an entry is a
  directory or symlink, because `DirEntry` has no "unknown" and a 0 read as a type is "regular file"
  (`archive/EXT2_DIRENT_TYPE_WITHOUT_FILETYPE.md`).
- **The block map is all four levels**: direct, singly, doubly and triply indirect, so a file reaches
  about 4 TiB at 4 KiB blocks, of which at most 2 TiB can be allocated (`i_blocks` counts 512-byte
  sectors in 32 bits). A
  regular file's size is 64 bits, `i_size_lo | i_size_high << 32`: read and write it only through
  `Inode::file_size()` / `set_file_size()`, never `size_lower` (in anything that is not a regular file
  the high field is `i_dir_acl`). The first regular file past 2 GiB sets `RO_COMPAT_LARGE_FILE`
  (`archive/EXT2_TRIPLE_INDIRECT_AND_LARGE_FILES.md`).
- **A directory entry is checked before anything edits through it.** `add_dir_entry` and `remove_dir_entry` read
  entries with `DirEntryRaw::parse_checked`: a nonzero `rec_len` holds the header and name, is a multiple of 4, and
  stays inside its own block and the directory's data, else the call is `FsError::Corrupt`. Never index a directory
  buffer by an on-disk `rec_len` or `name_len` that was not checked
  ([`../../archive/EXT2_DIRENT_OVERRUN_PANIC.md`](../../archive/EXT2_DIRENT_OVERRUN_PANIC.md)).
- **A name is resolved under the write hold that edits through it.** Every create, unlink, rename and inode update
  by path calls `lookup_path_internal`/`lookup_parent_internal` on the state it holds for writing; a lookup made
  under an earlier read hold lets a concurrent rename or create change what the name means in between (duplicate
  entries, a link dropped on a freed inode). `add_dir_entry` refuses an existing name as the backstop.
- **`getdents64`:** directory cache fix (`archive/GETDENTS64_DIR_CACHE_FIX.md`).
- **Block cache** (`akuma-ext2`'s `ClockBlockCache`, on in every build): large
  ext2 block cache (clock eviction) — keeps the read-only toolchain resident
  across the many process spawns in a self-host `cargo build`.
  Gives ~19× metadata speedup. See `archive/AKUMA_SELF_HOSTING.md` §7c.
- **Write path:** ext2 is read-write; `write_at` avoids heap slurp.
- **Hard links** (2026-10-14): `Filesystem::link`, real on ext2 (and the
  overlay, which copies the source up and links in upper — the new name joins
  the copy, as Linux overlayfs without `index=on`). The new entry is added and
  the existence of the name checked under one write hold, so `link()` works
  as an exclusive create. `stat` reports the on-disk `i_links_count` for files
  *and* directories (`2 + subdirectories`). Anything else (memfs, procfs) is
  `EPERM`; two mounts are `EXDEV`. `linkat` copied the file until then —
  [`../../archive/HARD_LINKS.md`](../../archive/HARD_LINKS.md). Gate:
  `/bin/linkprobe` (23 checks, Linux-identical).
- **Ownership** (`Metadata.{uid,gid}`, `Filesystem::chown`, ids above 65535 in
  `osd2`): [`permissions.md`](permissions.md).
- **A file being executed cannot have its data changed (`ETXTBSY`).** `akuma-ext2` refuses every write, truncate and fallocate of an inode
  that `akuma_primitives::text_busy` marks busy, by `(Filesystem::identity, inode)`, so a descriptor opened for writing before the exec is stopped too; `openat`
  refuses `O_WRONLY`/`O_RDWR`/`O_TRUNC` on it. Unlink and rename-over stay allowed. A process holds the mark (`TextPin`) from before its
  image is read until it exits (`Process::set_text`/`release_text` on the Akuma kernels, the task record on the tokio kernels):
  [`../../archive/ETXTBSY_TEXT_BUSY.md`](../../archive/ETXTBSY_TEXT_BUSY.md).
- **Growing a file with `truncate` leaves a hole.** Only an existing partial last block has its bytes past the old EOF zeroed; no
  block is allocated, and a hole reads as zeros on every read path. A write into the hole allocates its block. Every ext2 write is
  synchronous by default (`flush_meta` per call), which is why memfds live on `/dev/shm`:
  [`../../archive/MEMFD_FTRUNCATE_SPARSE.md`](../../archive/MEMFD_FTRUNCATE_SPARSE.md).
- **Deferred ext2 flushing is a knob, off by default** (amd64 `/dev/power` `ext2_flush_ms=<ms>`). On, file data
  writes stay dirty in the write-back cache and a kernel flusher runs `sync_all_filesystems` every `ms` when one is
  pending; `fsync`/`syncfs`/`sync`/`reboot` still flush at once, metadata operations and journaled mounts still flush
  per call, and a crash loses at most one period of data writes. Never make a write path skip `flush_meta` except
  through `Ext2Filesystem::defers_flush`: [`../../archive/EXT2_SYNC_WRITE_COST.md`](../../archive/EXT2_SYNC_WRITE_COST.md).

### Indexed directories (`dir_index`)

Akuma's ext2 keeps directories linear and does not maintain htree indexes. Every directory edit clears
`EXT2_INDEX_FL` on that directory, because a linear insert may land on top of the index: the index root lives in
the slack of block 0's `..` entry. The directory stays valid as a linear one, and Linux re-indexes it when it next
grows. Never set or keep that flag on a directory this driver has written
([`EXT2_HTREE_INDEX_FLAG.md`](../../archive/EXT2_HTREE_INDEX_FLAG.md)).

### Images built offline: hard links need their count

An image builder that makes a hard link with `debugfs ln` must also raise the inode's `links_count`:
`debugfs ln` adds only the directory entry. Use `scripts/debugfs-link.sh`, which does both and checks each step.
An undercounted inode is freed by the first unlink or rename-over of any one of its names, and the kernel is right
to do so. `e2fsck -fn` reports "ref count is 1, should be N". Incident:
[`MKDISK_BUSYBOX_LINK_COUNT.md`](../../archive/MKDISK_BUSYBOX_LINK_COUNT.md).

**Short symlinks.** A target of up to 59 bytes is stored in the inode; 60 bytes or more takes a data block. A 60-byte
inline target is still read (older kernels wrote them), never written: `e2fsck` deletes it. Incident:
[`EXT2_60_BYTE_SYMLINK.md`](../../archive/EXT2_60_BYTE_SYMLINK.md).

## procfs

`src/vfs/proc.rs`. Entries:

| Path | Content |
|---|---|
| `/proc/<pid>/stat` | Linux compact single-line format (what `ps`/`top` parse) |
| `/proc/<pid>/status` | human-readable; includes `Uid`/`Gid` (always 0) and `CapInh`/`CapPrm`/`CapEff`/`CapBnd`/`CapAmb` |
| `/proc/<pid>/cmdline` | argv |
| `/proc/<pid>/fd/` | fd listing + `/proc/<pid>/fd/<n>` symlinks |
| `/proc/<pid>/syscall` | **amd64 only.** The call that thread is in: number (x86-64 numbering) and six arguments in `0x` hex, then `0x0 0x0` for sp/pc, or `running`. Recorded at syscall entry (`akuma_threading::note_syscall_entry`), formatted by `akuma_procfs::render_syscall`. Each Akuma thread is its own pid, so `for p in /proc/[0-9]*; do cat $p/syscall; done` shows where every thread is parked ([`FIREFOX_PIPE2_NONBLOCK`](../../archive/FIREFOX_PIPE2_NONBLOCK.md)) |
| `/proc/self/…` | resolves to the calling process's pid (see below) |
| `/proc/cores` | one `N online bsp\|ap` row per core the kernel brought up — was a static `0 online bsp` until 2026-09-26, and amd64 additionally never forwarded `akuma-vfs-glue/smp-shared`, so its `/proc/stat` had one `cpu0` row on a four-core box |
| `/proc/boxes` | box listing |
| `/proc/mounts` | the caller's mount set (its namespace if boxed, the global table on the host) — `crate::vfs::render_mounts`, added 2026-08-24 |
| `/proc/filesystems` | supported fstypes, one per line: `ext2`/`proc`/`tmpfs`, plus `overlay` under `sc-containers` — added 2026-08-24 |
| `/proc/meminfo` | `MemTotal`/`MemFree`/`MemAvailable`/`Cached`/`Swap*`, real numbers off `pmm::stats()` + `file_page_cache::len()` — added 2026-08-25, what busybox `free` reads |
| `/proc/stat` | `cpu`/`cpuN` lines + `processes`/`procs_running`/`procs_blocked` — added 2026-08-25, what busybox `top` reads (unconditionally; missing this file makes `top` refuse to start at all) |
| `/proc/uptime` | `uptime_seconds idle_seconds`, Linux SMP semantics (idle summed across cores) — added 2026-08-25 |
| `/proc/loadavg` | `runnable/total` and `last_pid` are real; the three load-average figures are always `0.00` — no decaying run-queue average is tracked — added 2026-08-25 |
| `/proc/health` | `key value` per line, all decimal — counters for machinery that heals or sheds load **silently**: `bkl_recoveries`, `bkl_lost_ticket_recoveries` (must stay 0), `bkl_stuck_suppressed`, `bkl_max_wait_spins`, `trampoline_bails` (0 healthy), `pressure_reclaimed_pages`, `socket_slots_reclaimed`, plus the pipe table (`pipes_live`; amd64 adds `pipes_high_water`/`pipes_refused`/`pipes_cap`, which tell a leak — high-water climbing across a workload that ends — from demand; and the leak's *holder*: `pipes_open_both_ends`/`pipes_reader_only`/`pipes_writer_only`/`pipes_no_ends` by which ends still have references, `unix_socks_live` and `unix_fds_in_flight` (`SCM_RIGHTS` descriptors sent and not yet received). After every process exits, a reader-only + writer-only pipe per socket with `unix_socks_live` = `unix_fds_in_flight` is a socket kept alive only by a queued message, [`FIREFOX_KIOSK_PIPE_LEAKS`](../../archive/FIREFOX_KIOSK_PIPE_LEAKS.md)). Added 2026-10-18 (`docs/archive/POST_AMD64_CODE_AUDIT.md` §1.3). A file rather than a periodic console line: on the bare-metal boxes the console is the channel of last resort. Always present, every viewer. Kernels append lines through `akuma_vfs_glue::set_health_extra`, for state `akuma-vfs-glue` cannot name |
| `/etc/mtab` | not procfs, but the same idea and the same renderer: a virtual file, intercepted in `src/vfs/mod.rs` before any real filesystem is touched — see "Mount table" above |

**`/proc/stat`'s `cpu`/`cpuN` lines and `/proc/<pid>/stat`'s `utime` field are
real**, off the same per-thread microsecond counter the custom `/bin/top`
binary's CORE column already reads via `sys_get_cpu_stats`
(`akuma_exec::threading::get_thread_cpu_time`; bucketed by core in `proc.rs`'s
`cpu_time_snapshot`). The bucketing key is `LAST_CORE`, which **every switch
path must stamp**: AArch64's switch always did, but amd64's x86 arm
(`try_yield`) did not until 2026-09-26, and every `cpuN` row there read 0
busy. The row count is `active_core_count`, which needs `kernel_bkl_smp` on
this crate. A kernel that forgets to forward `akuma-vfs-glue/smp-shared` (amd64
did, until the same date) gets a single `cpu0` row with no build error
(`archive/AMD64_PROC_REPORTS_ONE_CORE.md`). There is no user/kernel-time split tracked, so all busy
time lands in `utime`/the `user` field; `idle` is derived as
`wall_time_per_core - busy_time`, which is enough for busybox `top`'s %CPU
(computed from two reads' deltas) to move correctly. **Read the per-core split
with suspicion**: it is attributed by `LAST_CORE` (the core a thread last ran
on), so a migrating thread's whole total jumps between rows and a delta can go
negative; the aggregate `cpu` line is the trustworthy one. `loadavg` is a hard
`0.00`, so it says nothing about contention.

**`/proc` is organized by thread group, as on Linux**: the root lists group
leaders only (`akuma_procfs::tree::listed_at_root`; a thread is listed under
`<tgid>/task/` and still resolves as `<tid>/`), and a leader's `stat`/`status`
answer for the group — `utime` is the sum over its live threads, `num_threads` /
`Threads:` the live count. A non-leader `<tid>/stat` is that thread alone. The
renderer cannot tell `<tgid>/task/<tgid>/` from `<tgid>/` (the tree folds both
to one path), so the leader's per-thread view reads the group too — a pinned
divergence. `State` is `S` when the row's thread is `WAITING` in the scheduler
(`archive/PROC_THREADS_LISTED_AS_PROCESSES.md`). See
`syscalls/time.md` § "times / getrusage / wait4 `rusage`" for what is and is not
accounted. Before 2026-08-25 neither
file existed at all: busybox `free` errored `can't open '/proc/meminfo'` and
busybox `top` errored `can't open 'stat'` — not a parsing bug, the files were
simply missing.

> `ps`/`top` parse `/proc/<pid>/stat` (compact), not `status`. The `stat` file
> was added after `ps` showed nothing (`archive/PROCFS.md`).

**`/proc/self` is rewritten, not chased.** The VFS hands procfs the literal
path rather than resolving the `self` symlink first, so `resolve_self`
(`src/vfs/proc.rs`) rewrites a leading `self/` to the caller's pid at the top of
`read_dir`/`read_at`/`read_file`/`exists`/`metadata`. The bare string `self`
is deliberately left alone so `readlink("/proc/self")` keeps working.

Before 2026-08-16 this did not happen at all: `read_symlink` reported `self`
correctly, but `open("/proc/self/status")` arrived as the string `self/status`
and matched nothing — `cat /proc/self/status` said `No such file or directory`
in box 0 and in containers alike, for every file that existed under
`/proc/<pid>/`. It is the reason `redis-server` could not start for four days
(`/proc/self/smaps`, `archive/LONG_ROAD_TO_REDIS.md`) and, later, the reason
libcap-ng failed inside a container (`archive/REDIS_END_TO_END.md` §4). If you
add a `/proc` entry, test it through `/proc/self/` too — the two paths take
different code.

**Adding a virtual file means touching four functions, not one.** `read_file`
renders the content, but `metadata`, `list_dir` and — separately — `read_at`
each keep their own idea of which paths exist, and `read_at` is the one that
serves the actual `read()`. `/proc/cores` was in three of the four until
2026-08-20: `open()` and `stat()` succeeded, `ls /proc` listed it, and every
`read()` returned `NotFound`. busybox renders that as `read error: No such file
or directory` rather than `can't open`, which is the only tell that the file was
found and the *read* was what failed
([`../../archive/DEVBOX_ISSUES.md`](../../archive/DEVBOX_ISSUES.md) Issue 4).
`read_at`'s whitelist must name every path `read_file` renders; the boot-suite
check is `test_procfs_virtual_files_are_readable` (`crates/akuma-kernel-tests-aarch64/src/process_tests.rs`),
which drives `openat` + `read` rather than calling `read_file` — testing the
renderer directly is what kept the gap invisible.

The `Cap*` lines report a full-root set (`000001ffffffffff`). Nothing enforces
capabilities; the lines exist because **libcap-ng reads a process's
capabilities from `/proc/self/status`**, not from `capget(2)`, and returns -1
without setting errno when it cannot — which surfaces as the useless
`setpriv: activate capabilities: No error information`.

## Mount namespaces & box isolation

`BOX_NAMESPACES: Spinlock<BTreeMap<u64, Arc<Namespace>>>` (`vfs/mod.rs`). Each
box can get a `Namespace` (from the `akuma_isolation` crate). If a box's
`root_dir` is non-"/", a `SubdirFs` scoped to that dir mounts at `/` in the box's
namespace.

- **`SPAWN_NS_OVERRIDE`** — per-thread namespace override for ELF loading during
  spawn (`set_spawn_namespace`/`clear_spawn_namespace`).
- **SubdirFs limitations:** `archive/BOX_SUBDIR_FS_LIMITATIONS.md` — the fresh-
  root isolation isn't a full chroot; some paths leak.
  **Every `Filesystem` method with a `NotSupported` default must be forwarded** by `SubdirFs` and `OverlayFs` — a missed one is `EIO` at the syscall. `truncate`/`fallocate`/`set_times` were missing until 2026-10-15 and broke `ftruncate` (hence `apk add`) in every container ([`archive/BOX_BUILD.md`](../../archive/BOX_BUILD.md) § 8).

## Pipes, PTY, TTY

- **Pipes** (`src/syscall/pipe.rs`): `PipeRead`/`PipeWrite` backed by kernel
  buffers. SIGPIPE delivery to the writer can spin on `cmd | head`
  (`../../runbooks/debug-devbox.md` — open wedge mode).
- **PTY** (`SPAWN_FLAG_PTY`): child gets a fresh `TerminalState` Arc (see
  [`ssh.md`](ssh.md) "Terminal handling"). `TIOCSWINSZ` reaches the child via
  `ChildStdout(pid)`.
- **TTY processing:** `archive/PIPE_TTY_FIX.md`.
- **Named pipes** (`mknodat(S_IFIFO)`, glue `fifo.rs`): the node is a data-less `S_IFIFO` inode
  (`Filesystem::create_fifo_node`, ext2 only today); opening it attaches to an ordinary pipe keyed by
  `(mount, inode)`, and the descriptors are plain `PipeRead`/`PipeWrite`. The open rendezvous (block until the other
  end, `O_NONBLOCK` reader returns, `O_NONBLOCK` writer with no reader is `ENXIO`) is `akuma_pipes::named`'s; decide
  it there, not in glue. A new filesystem type that should hold FIFOs implements `create_fifo_node` and
  `lookup_fifo_node`. [`archive/AKUMA_NAMED_PIPES.md`](../../archive/AKUMA_NAMED_PIPES.md).
- **Pipe capacity** is per pipe: 64 KiB at creation, changed by `fcntl(F_SETPIPE_SZ)` on either end (a named pipe's
  descriptors included). The size rule (whole pages, at least one, `EPERM` past 1 MiB for every uid) is
  `akuma_syscalls_linux::flags::fcntl::pipe_size`; a shrink below what is buffered is `EBUSY` and changes nothing
  (`akuma_pipe::Pipe::set_capacity`), and a successful change wakes the pipe's waiters. Any other fd is `EBADF`.
- **`stat`/`unlinkat`/`dup3`** + kernel pipes fix: `archive/STAT_AND_UNLINKAT_FIX.md`.

## Future work

- **`/proc/<pid>/stat` and `status` report the forking thread's pid as `ppid`.** `ProcStat.ppid` is `p.parent_pid.get()`
  (`crates/akuma-vfs-glue/src/proc.rs`), which is the *thread* that forked (wait4 and orphan reaping key on it).
  `getppid(2)` returns the parent's tgid since 2026-11-17; these two should too, or `ps`/`pstree` and anything comparing
  `/proc/self/stat` to `getppid()` disagree for a child forked from a non-main thread. Fix: resolve through
  `lookup_process_shared(parent_pid).tgid` as `sys_getppid` does (a helper both call), and add a forktest that forks from
  a worker thread and checks `getppid()`, `/proc/self/stat` field 4 and the parent's `getpid()` agree.
  [`archive/GETPPID_RETURNED_THREAD_PID.md`](../../archive/GETPPID_RETURNED_THREAD_PID.md).

## Background

- `archive/PROCFS.md`, `archive/NAMESPACES.md`, `archive/CWD.md`.
- `archive/EXT2_FIRST_DATA_BLOCK_FIX.md`, `archive/GETDENTS64_DIR_CACHE_FIX.md`.
- `archive/EXT2_TRIPLE_INDIRECT_AND_LARGE_FILES.md` (the 4 GiB cap).
- `archive/INODE_PIN_CONGESTED_WINDOW.md` (a full pin-table window read "pinned").
- `archive/UNLINKED_FILE_SPACE_RETURNED_LATE.md` (space came back at the next unlink, or at reap).
- `archive/VFS_LOCK_OPTIMIZATION_PLAN.md` (planning, not a fire).
- `archive/BOX_SUBDIR_FS_LIMITATIONS.md`, `archive/STAT_AND_UNLINKAT_FIX.md`,
  `archive/PIPE_TTY_FIX.md`, `archive/WRITE_AT_SYSCALL.md`.
- `archive/MOUNT_MISSING_SYSCALLS.md` — the pre-2026-08-24 audit of everything
  under "Mount table" above: what was missing (`umount2`, `MS_REMOUNT`, real
  `statfs`, `/proc/mounts`, multi-disk) and why, before it was built.
