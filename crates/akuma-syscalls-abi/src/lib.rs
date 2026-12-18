#![no_std]
// Nothing here touches memory: two number tables and the mapping between them.
#![forbid(unsafe_code)]
//! Which syscall a number means, **on which architecture**.
//!
//! Proposal item 5 (`docs/archive/REDUCING_PLATFORM_DEPENDENCY.md` §5), started
//! 2026-09-04 because the amd64 port made it stop being cosmetic.
//!
//! # Why this is a separate crate
//!
//! `akuma-syscalls-linux` describes itself as *"The Linux/aarch64 syscall
//! ABI"*, and that precision is the point of it — its numbers, wire structs and
//! flag tables are all one architecture's. Adding a second architecture's
//! numbering **inside** it would quietly make the crate's own name wrong, and
//! the next reader would have no way to tell which table a bare `nr::WRITE`
//! meant.
//!
//! So the arch-plural concept lives here instead, one level up: this crate
//! *reads* `akuma-syscalls-linux::nr` for the asm-generic numbers rather than
//! copying them, so the two can never drift, and owns the x86_64 table that has
//! no home down there.
//!
//! # The problem, concretely
//!
//! `nr`'s header says *"a syscall number is a fact about Linux, not about which
//! features this build compiles in"*, and that was right. But it is a fact about
//! Linux **on a particular architecture**, and the module name does not say
//! which. It is `asm-generic`, which is what aarch64 uses. x86_64 predates
//! `asm-generic` and has its own table:
//!
//! | | aarch64 (`asm-generic`) | x86_64 |
//! |---|---:|---:|
//! | `read` | 63 | **0** |
//! | `write` | 64 | **1** |
//! | `exit` | 93 | **60** |
//! | `exit_group` | 94 | **231** |
//! | `mmap` | 222 | **9** |
//! | `openat` | 56 | **257** |
//!
//! Note `read`: `0` on x86_64 is `io_setup` under `asm-generic`. A dispatcher
//! using the wrong table would not fail to find a handler — it would find the
//! **wrong** handler, which `akuma-syscalls-linux`'s own header calls out as the
//! failure mode worse than a crash.
//!
//! # Shape
//!
//! [`Syscall`] is the architecture-neutral name; [`Syscall::from_x86_64`] and
//! [`Syscall::from_aarch64`] are the two decodes. The raw constants stay exactly
//! where they are — they are still the wire facts, and `akuma-syscalls-glue`'s
//! 192 references to `nr::` are untouched. What changes is that a *new* caller
//! can dispatch on a name instead of a number.
//!
//! # One table, four views
//!
//! Widened 2026-09-07 from 36 variants to 80 (82 since 2026-10-15) for **C1**, the fold of
//! `crates/akuma-kernel-amd64/src/usermode.rs` into `akuma-syscalls-glue`
//! (`proposals/NEXT_AGENT_AMD64_C1_USERMODE_FOLD.md`). Glue dispatches on
//! asm-generic numbers and the amd64 kernel is handed x86_64 ones, so something
//! has to translate; this enum is that translation, applied once at the amd64
//! syscall boundary as `Syscall::from_x86_64(nr)` … `to_aarch64()`.
//!
//! **Glue's own `match syscall_num` is deliberately NOT changed.** Making it
//! dispatch on this enum would be more honest and would also rewrite the
//! AArch64 kernel's syscall hot path, which nothing in C1 needs — and it would
//! throw away the cheapest proof that the AArch64 kernel is untouched by the
//! port (a byte-identical `.text`).
//!
//! The consequence, pinned rather than hidden: **inside glue the number is the
//! asm-generic one even on x86_64**, so `CURRENT_SYSCALL_NR` and glue's traces
//! read `64` where an x86_64 `strace` would say `1`. The amd64 kernel's own
//! trace keeps the number userspace actually passed, so the hop is visible in a
//! log rather than silent.
//!
//! The alternative shape — `#[cfg(target_arch)]` over `nr`'s 191 constants — was
//! rejected for a reason worth recording: `cfg!(target_arch)` resolves to the
//! **host** under `cargo test`, so on an x86_64 developer machine `nr::WRITE`
//! would silently become `1` and every host test of the AArch64 tables would be
//! testing the other architecture.
//!
//! Every entry is one row of [`syscall_table!`], which generates the enum, both
//! decodes, both encodes and [`Syscall::ALL`] together. That is the whole point
//! of the macro: a transposed digit can only be transposed once, and there is no
//! second list to forget to update.
//!
//! # Scope, and how to grow it
//!
//! Deliberately a **subset**: an entry is a claim that *both* tables were
//! checked, and `tables_disagree_where_linux_does` is what makes that claim
//! testable. Three rules keep it honest:
//!
//! 1. **Add a row when a caller needs it**, not speculatively. It is not a
//!    mirror of `nr` and should not become one.
//! 2. **A row means the call exists on both architectures with the same
//!    meaning.** The x86-only legacy spellings — `open`(2), `stat`(4),
//!    `lstat`(6), `poll`(7), `access`(21), `pipe`(22), `select`(23), `dup2`(33),
//!    `fork`(57), `vfork`(58), `rename`(82), `mkdir`(83), `rmdir`(84),
//!    `unlink`(87), `symlink`(88), `readlink`(89), `gettimeofday`(96),
//!    `getpgrp`(111), `arch_prctl`(158), `settimeofday`(164), `time`(201),
//!    `epoll_create`(213), `epoll_wait`(232) —
//!    have **no** asm-generic number and must not get invented ones. Those that
//!    are a modern call with fixed arguments are [`legacy::fold`], which both
//!    x86_64 kernels apply before dispatching; the rest are arms in each
//!    kernel's dispatcher.
//! 3. **A row means the two numbers *differ*.** Every syscall Linux added
//!    since roughly 5.1 (`rseq`, `pidfd_send_signal`(424), `pidfd_open`(434),
//!    `clone3`, `openat2`, `epoll_pwait2`, …) was given the **same** number on
//!    every 64-bit architecture, x86_64 included — the two-table problem this
//!    crate exists to solve was recognized industry-wide and stopped being
//!    reproduced going forward. A row for one of these would violate
//!    `tables_disagree_where_linux_does` by construction (`to_x86_64() ==
//!    to_aarch64()`), so they are not rows: `crates/akuma-kernel-amd64/src/usermode.rs` dispatches
//!    them straight through by their one shared number, no `Syscall` variant
//!    or translation involved. `pidfd_open` is the first of these this target
//!    dispatches.

use akuma_syscalls_linux::nr;

/// The single source of truth: one row per syscall, four views generated.
///
/// A row is `Variant => X86_NAME = <x86_64 number>, nr::AARCH64_NAME;` — the
/// x86_64 side is a literal because this crate owns that table, and the aarch64
/// side is a *path into* `akuma-syscalls-linux` because that crate owns its own
/// and the two must not be able to drift.
///
/// Both numbers appear in pattern position as well as expression position, so a
/// number used twice is an `unreachable_patterns` warning rather than a silent
/// wrong answer. That is deliberate — it is the whole failure mode this crate
/// exists to prevent.
macro_rules! syscall_table {
    ($(
        $(#[$attr:meta])*
        $variant:ident => $konst:ident = $x86:literal, $aarch64:path;
    )*) => {
        /// x86_64 Linux numbers.
        ///
        /// From `arch/x86/entry/syscalls/syscall_64.tbl`. Kept in its own module
        /// rather than merged into `akuma_syscalls_linux::nr` so that neither
        /// table can be reached by accident: a caller has to name the
        /// architecture it means.
        pub mod x86_64 {
            $( pub const $konst: u64 = $x86; )*
            // `getcpu(2)`, hand-written and deliberately ROW-FREE (the pidfd
            // rule, D55): x86_64 is 309 (`arch/x86/entry/syscalls/syscall_64.tbl`;
            // musl's <sys/syscall.h> names it SYS_getcpu=309 — measured: the
            // image's jvmprobe issues `mov $0x135,%edi`). The asm-generic
            // table's 168 (`akuma_syscalls_linux::nr::GETCPU`) is the AARCH64
            // number — the two DO NOT agree for this pre-unified-number call,
            // and a `Syscall` row here would hijack 309 into glue's ENOSYS
            // before the amd64 match ever saw it (attempt-1's lesson). The
            // PHASE-2-GETCPU research artifact D55 claimed "168 agrees across
            // tables" — false; corrected in D58.
            pub const GETCPU: u64 = 309;
        }

        /// A syscall, named rather than numbered.
        #[derive(Copy, Clone, PartialEq, Eq, Debug)]
        #[non_exhaustive]
        pub enum Syscall {
            $( $(#[$attr])* $variant, )*
        }

        impl Syscall {
            /// Every syscall this table names, in table order.
            ///
            /// Generated from the same rows as the encodes and decodes, so an
            /// exhaustiveness test over it cannot go stale the way a
            /// hand-maintained list does.
            pub const ALL: &'static [Self] = &[ $( Self::$variant, )* ];

            /// Decode an x86_64 Linux syscall number.
            #[must_use]
            pub const fn from_x86_64(nr: u64) -> Option<Self> {
                Some(match nr {
                    $( $x86 => Self::$variant, )*
                    _ => return None,
                })
            }

            /// Decode an aarch64 (`asm-generic`) Linux syscall number.
            #[must_use]
            pub const fn from_aarch64(nr: u64) -> Option<Self> {
                Some(match nr {
                    $( $aarch64 => Self::$variant, )*
                    _ => return None,
                })
            }

            /// This syscall's x86_64 number.
            ///
            /// Infallible, and that is the invariant: a variant only exists here
            /// if it has a number on **both** architectures. The table enforces
            /// it — a row without both numbers does not parse.
            #[must_use]
            pub const fn to_x86_64(self) -> u64 {
                match self { $( Self::$variant => $x86, )* }
            }

            /// This syscall's aarch64 (`asm-generic`) number. Infallible; see
            /// [`Syscall::to_x86_64`].
            #[must_use]
            pub const fn to_aarch64(self) -> u64 {
                match self { $( Self::$variant => $aarch64, )* }
            }
        }
    };
}

syscall_table! {
    // ── I/O ────────────────────────────────────────────────────────────────
    Read       => READ       = 0,   nr::READ;
    Write      => WRITE      = 1,   nr::WRITE;
    Close      => CLOSE      = 3,   nr::CLOSE;
    Fstat      => FSTAT      = 5,   nr::FSTAT;
    Lseek      => LSEEK      = 8,   nr::LSEEK;
    Ioctl      => IOCTL      = 16,  nr::IOCTL;
    /// Positional read. Added 2026-09-07 for the amd64 port, which had no arm
    /// for it at all — `mmapsum`'s `read()` reference arm aborted at offset 0
    /// and every archive reader and `rustc` metadata load goes through it.
    Pread64    => PREAD64    = 17,  nr::PREAD64;
    /// Positional write — [`Pread64`]'s other half, and missing while that one
    /// was present, which is the shape of gap a table maintained by hand grows.
    ///
    /// Added 2026-09-12: **it is how SQLite writes.** `cargo`'s global cache is
    /// a SQLite database, so every in-guest `cargo` invocation opened with
    /// `disk I/O error / Error code 778` — `SQLITE_IOERR_WRITE`, an errno-free
    /// complaint from a library three layers above the missing number. cargo
    /// warns and carries on, so this cost no builds; it cost the *reading* of
    /// every build's output.
    Pwrite64   => PWRITE64   = 18,  nr::PWRITE64;
    /// Positional vectored write with flags. `pwritev2` is what a libc reaches
    /// for when it has both an offset and an iovec; glue serves it through the
    /// same `sys_pvec2` as `preadv2`.
    Pwritev2   => PWRITEV2   = 328, nr::PWRITEV2;
    /// Flush a descriptor's writes. The **next** wall after [`Pwrite64`], and
    /// the errno said so in as many words: with `pwrite` dispatched, cargo's
    /// SQLite complaint changed from `Error code 778` (`SQLITE_IOERR_WRITE`) to
    /// `1034` (`SQLITE_IOERR_FSYNC`) on the very next run.
    Fsync      => FSYNC      = 74,  nr::FSYNC;
    /// Data-only flush. Added with [`Fsync`] rather than after it: it is the
    /// same operation with a narrower contract, glue implements both, and
    /// which one SQLite issues is chosen at **runtime** by journal mode — so
    /// "a caller needs it" is already true of the caller that needed `fsync`.
    Fdatasync  => FDATASYNC  = 75,  nr::FDATASYNC;
    /// Flush every mounted filesystem to its device, device write caches
    /// included. x86_64 162, asm-generic 81. Added 2026-10-05 with a real
    /// handler on the same day `fsync` became one: until then **no kernel in
    /// this tree had any durability barrier at all** — `fsync` answered 0
    /// without flushing, `sync(2)` had no row on x86_64 (musl's `sync()`
    /// issues it), and nothing ever sent the USB disk's bridge a SCSI
    /// `SYNCHRONIZE CACHE`, so a `reboot -f` could lose acknowledged writes in
    /// the drive's own order
    /// (`docs/archive/AKUMA_AMD64_EXT2_CROSS_FILE_CORRUPTION.md` §11).
    Sync       => SYNC       = 162, nr::SYNC;
    /// Flush the filesystem holding `fd` (x86_64 306, asm-generic 267).
    /// `syncfs`'s whole point over `sync` is that it does not sweep every
    /// mount; glue resolves the fd to its filesystem and syncs exactly that
    /// one.
    Syncfs     => SYNCFS     = 306, nr::SYNCFS;
    /// Set a file's length through an open descriptor. Added 2026-09-12: it
    /// had a handler in `akuma-syscalls-glue` and a number in
    /// `akuma-syscalls-linux` and no row here, so `rust-lld` — which creates
    /// its output with open + `ftruncate` + `mmap` — died as
    /// `cannot open output file …: Function not implemented` and blamed
    /// itself. Nothing in the guest could link until this row existed.
    Ftruncate  => FTRUNCATE  = 77,  nr::FTRUNCATE;
    /// `truncate(path, length)`; x86_64 76, asm-generic 45. Added 2026-10-14:
    /// glue has always handled it, but with no row the amd64 kernel answered
    /// `ENOSYS` — found by `permprobe` on the metal, the first caller to ask.
    Truncate   => TRUNCATE   = 76,  nr::TRUNCATE;
    /// `fallocate(fd, mode, offset, len)`; x86_64 285, asm-generic 47. Added
    /// 2026-10-08: Chromium sizes its shared-memory files with it (82 calls per
    /// headless run, all `ENOSYS` before this) and falls back to `ftruncate`,
    /// so the miss was noise, not a failure. Glue had the arm all along.
    Fallocate  => FALLOCATE  = 285, nr::FALLOCATE;
    /// `posix_fadvise(fd, 0, 0, POSIX_FADV_RANDOM)`. parity-db calls it after
    /// opening every DB file and `try_io!`s the result — an ENOSYS aborts the
    /// whole open. x86_64 221, asm-generic 223 (`fadvise64`; 233 is `madvise`); added 2026-09-22
    /// when the amd64 writable-`MAP_SHARED` work first let parity-db get as
    /// far as its readahead hint. Advisory by Linux's own contract: the
    /// kernel's handler returns 0, since there is no readahead state to tune.
    Fadvise64  => FADVISE64  = 221, nr::FADVISE64;
    Readv      => READV      = 19,  nr::READV;
    Writev     => WRITEV     = 20,  nr::WRITEV;
    /// x86_64 32 is `dup` and asm-generic 32 is `flock`; the pair is one of the
    /// crossings `collisions_that_would_corrupt` pins.
    Dup        => DUP        = 32,  nr::DUP;
    Dup3       => DUP3       = 292, nr::DUP3;
    Pipe2      => PIPE2      = 293, nr::PIPE2;
    Fcntl      => FCNTL      = 72,  nr::FCNTL;
    /// x86_64 73 is `flock` and asm-generic 73 is `ppoll` — see [`Syscall::Ppoll`].
    Flock      => FLOCK      = 73,  nr::FLOCK;
    Getdents64 => GETDENTS64 = 217, nr::GETDENTS64;
    Getcwd     => GETCWD     = 79,  nr::GETCWD;
    Statfs     => STATFS     = 137, nr::STATFS;
    Fstatfs    => FSTATFS    = 138, nr::FSTATFS;
    /// x86_64 332, asm-generic 291. Arch-neutral wire struct (`struct statx` is
    /// 256 bytes with the same offsets on both), so unlike `fstat` it needs no
    /// converter — only a number. The amd64 kernel had no arm for it until 4b
    /// batch 3b; every `statx` returned `ENOSYS`, which a modern `stat(1)` and
    /// Rust `std::fs::metadata` both try before `newfstatat`.
    Statx      => STATX      = 332, nr::STATX;

    // ── paths: the `*at` family only ───────────────────────────────────────
    // The legacy non-`at` spellings are x86-only and stay as shims in the amd64
    // kernel; see the crate header, rule 2.
    Openat     => OPENAT     = 257, nr::OPENAT;
    Mkdirat    => MKDIRAT    = 258, nr::MKDIRAT;
    /// `mknodat(dirfd, path, mode, dev)`: FIFOs (what `mkfifo(3)` makes), regular files and
    /// socket nodes; device nodes are refused.
    Mknodat    => MKNODAT    = 259, nr::MKNODAT;
    /// `faccessat2(dirfd, path, mode, flags)` — Linux 5.8; what Bun and libuv call for `access`
    /// and `which`. Glue has had the arm for aarch64; amd64 answered `ENOSYS` (observed 16 times
    /// in one headless Claude Code run) and callers fell back.
    Faccessat2 => FACCESSAT2 = 439, nr::FACCESSAT2;
    /// `close_range(first, last, flags)` — Linux 5.9. With it `ENOSYS`, every child spawn
    /// walked the whole fd limit with `fcntl` (9111 `EBADF` calls in one Claude Code run).
    CloseRange => CLOSE_RANGE = 436, nr::CLOSE_RANGE;
    Sendfile   => SENDFILE   = 40,  nr::SENDFILE;
    Newfstatat => NEWFSTATAT = 262, nr::NEWFSTATAT;
    Unlinkat   => UNLINKAT   = 263, nr::UNLINKAT;
    Renameat   => RENAMEAT   = 264, nr::RENAMEAT;
    Symlinkat  => SYMLINKAT  = 266, nr::SYMLINKAT;
    Readlinkat => READLINKAT = 267, nr::READLINKAT;
    Faccessat  => FACCESSAT  = 269, nr::FACCESSAT;
    Utimensat  => UTIMENSAT  = 280, nr::UTIMENSAT;
    /// `chdir` — added 2026-09-12 after `busybox top` (`can't change directory
    /// to '/proc'`) and `git clone` both died on `ENOSYS`: the implementation
    /// (`akuma_syscalls_glue::fs::sys_chdir`) has been shared since before the
    /// amd64 port, but the number had no variant, so `from_x86_64(80)` answered
    /// `None` at the boundary. x86-only `chmod`(90) has no asm-generic twin and
    /// stays a shim, narrowing to [`Self::Fchmodat`] with `AT_FDCWD`.
    Chdir      => CHDIR      = 80,  nr::CHDIR;
    /// `fchdir` — added 2026-09-20 after `apk add`'s busybox/llama.cpp
    /// post-install hooks each died with `fchdir: Function not implemented`
    /// under Firecracker on amd64: the implementation
    /// (`akuma_syscalls_glue::fs::sys_fchdir`) was already wired into the
    /// dispatch table (`nr::FCHDIR`), same gap as [`Self::Chdir`] before it —
    /// the number just had no variant here, so `from_x86_64(81)` answered
    /// `None` before glue was ever reached.
    Fchdir     => FCHDIR     = 81,  nr::FCHDIR;
    /// x86_64 91, asm-generic 52. Same session as [`Self::Chdir`] — the arm was
    /// `ENOSYS` while glue's `sys_fchmod` and the ext2 mode bits behind it were
    /// real, and `git` chmods every file it writes.
    Fchmod     => FCHMOD     = 91,  nr::FCHMOD;
    /// x86_64 268, asm-generic 53. The neutral spelling `chmod`(90) shims to.
    Fchmodat   => FCHMODAT   = 268, nr::FCHMODAT;

    /// Hard link, `*at`-style. **`cargo` hardlinks build artifacts** into
    /// `target/`, which is what made this the first of the 2026-09-12 batch to
    /// be noticed: an `ENOSYS` here is a build that either copies instead
    /// (slower, silently) or fails, depending on the caller's fallback.
    Linkat     => LINKAT     = 265, nr::LINKAT;
    /// Change owner, `*at`-style. The x86-only `fchown`(93) shims to it in
    /// `crates/akuma-kernel-amd64/src/usermode.rs`, the same way `chmod`(90) shims to `fchmodat`.
    Fchownat   => FCHOWNAT   = 260, nr::FCHOWNAT;
    /// `fchown(fd, uid, gid)` — x86_64 93, asm-generic 55. A row since
    /// 2026-10-14; before it, x86_64 93 was shimmed onto `fchownat` with the fd
    /// as the dirfd and a NULL path, harmless only while `fchownat` returned 0.
    Fchown     => FCHOWN     = 93,  nr::FCHOWN;

    // ── mount ──────────────────────────────────────────────────────────────
    /// `mount(source, target, fstype, flags, data)`. Reaches
    /// `akuma-syscalls-glue::container::sys_mount`, gated by that crate's
    /// `sc-containers` feature — the same feature the three Akuma-private box
    /// syscalls (`REGISTER_BOX`/`KILL_BOX`/`REATTACH`, 316-318) and
    /// `MOUNT_IN_NS`(325) live behind, but those four have no row here: they
    /// have no meaning without a second "box" on the calling architecture, so
    /// only the two real Linux mount calls got an amd64 dispatch arm. See
    /// `docs/archive/AKUMA_AMD64_SC_CONTAINERS_MOUNT.md`. Plain arguments, no
    /// wire struct — unlike [`Syscall::EpollCtl`]'s `struct epoll_event`,
    /// nothing here needed an x86_64 packing check.
    Mount   => MOUNT   = 165, nr::MOUNT;
    /// `umount2(target, flags)`. Same gate and same doc as [`Syscall::Mount`].
    Umount2 => UMOUNT2 = 166, nr::UMOUNT2;
    /// `pivot_root(new_root, put_old)`. On Akuma it re-roots the caller's *private mount namespace* and mounts the
    /// old root nowhere (`docs/archive/BWRAP_ON_BOXES.md`); anyone who did not make such a namespace gets `EPERM`.
    PivotRoot => PIVOT_ROOT = 155, nr::PIVOT_ROOT;

    // ── readiness ──────────────────────────────────────────────────────────
    /// asm-generic has no `poll`(7) or `select`(23) — `ppoll` and `pselect6`
    /// are the only spellings — so the amd64 kernel's `7`/`23` arms are shims
    /// and this is the neutral name they narrow to.
    Ppoll      => PPOLL      = 271, nr::PPOLL;
    /// The `select` half of the same pair. Legitimately two-numbered — x86_64
    /// 270, asm-generic 72 — unlike `select`(23), which is x86-only and stays a
    /// shim.
    ///
    /// Nothing in the tree issues it on x86_64: musl's `select()`
    /// (`src/select/select.c`) compiles its `#ifdef SYS_select` branch on an
    /// architecture that has number 23, and only falls through to `pselect6` on
    /// one that does not — which is aarch64. Dispatched anyway because a program
    /// that calls it by hand got `ENOSYS` from a kernel that implements the call.
    Pselect6   => PSELECT6   = 270, nr::PSELECT6;

    // ── fd notification: epoll / eventfd ──────────────────────────────────
    /// `eventfd2(initval, flags)`. musl's `eventfd()` always issues this
    /// number (there is no separate `eventfd`(284) spelling to shim), and it
    /// is what a `mio`-based epoll reactor uses to interrupt a blocking
    /// `epoll_pwait` from another thread — crossterm's default input backend
    /// failed to construct at all on amd64 for want of this row and
    /// [`Self::EpollCreate1`] together.
    Eventfd2     => EVENTFD2     = 290, nr::EVENTFD2;
    /// `signalfd4(fd, mask, sizemask, flags)`: a descriptor that reads pending
    /// signals. bubblewrap's parent watches its child through one (its
    /// `SIGCHLD` loop), and falls back to the flagless `signalfd`(282), which
    /// has no asm-generic twin and so is not a row, when this answers `ENOSYS`.
    Signalfd4    => SIGNALFD4    = 289, nr::SIGNALFD4;
    /// `epoll_create1(flags)`. musl's `epoll_create(size)` narrows to this
    /// with `flags = 0` (size is advisory and discarded) rather than issuing
    /// a distinct number, so `epoll_create`(213) is the one legacy spelling
    /// that shims to it in `crates/akuma-kernel-amd64/src/usermode.rs`.
    EpollCreate1 => EPOLL_CREATE1 = 291, nr::EPOLL_CREATE1;
    EpollCtl     => EPOLL_CTL     = 233, nr::EPOLL_CTL;
    /// `epoll_pwait(epfd, events, maxevents, timeout, sigmask, sigsetsize)`.
    /// x86_64's legacy `epoll_wait`(232) has no asm-generic twin and narrows
    /// to this with a null sigmask, the same shape as [`Self::Ppoll`]'s
    /// `poll`(7)/`select`(23) shims.
    EpollPwait   => EPOLL_PWAIT   = 281, nr::EPOLL_PWAIT;

    // ── timers: timerfd ────────────────────────────────────────────────────
    /// `timerfd_create(clockid, flags)`.
    TimerfdCreate  => TIMERFD_CREATE  = 283, nr::TIMERFD_CREATE;
    /// `timerfd_settime(fd, flags, new_value, old_value)` — both pointers are
    /// `struct itimerspec`, the same 32-byte, natural-alignment layout on
    /// every architecture (unlike [`Self::EpollCtl`]'s `struct epoll_event`,
    /// `itimerspec` has no x86_64 packing wart to translate).
    TimerfdSettime => TIMERFD_SETTIME = 286, nr::TIMERFD_SETTIME;
    TimerfdGettime => TIMERFD_GETTIME = 287, nr::TIMERFD_GETTIME;

    // ── Linux native AIO ───────────────────────────────────────────────────
    /// `io_setup(nr_events, ctx_idp)`. x86_64 206, asm-generic **0** — the
    /// same number `Read` claims on x86_64 (`zero_means_different_things`),
    /// which is exactly the shape of crossing this table exists to prevent:
    /// the two rows never collide because each names a number in only one of
    /// the two literal positions.
    IoSetup     => IO_SETUP     = 206, nr::IO_SETUP;
    IoDestroy   => IO_DESTROY   = 207, nr::IO_DESTROY;
    /// `io_getevents` never writes a `struct io_event` in this kernel — the
    /// ring is always reported empty (`aio.rs`'s stub) — so unlike
    /// `epoll_event`/`itimerspec` there is no wire struct here to check for a
    /// cross-architecture layout difference; the buffer argument is
    /// validated but never dereferenced for its contents.
    IoGetevents => IO_GETEVENTS = 208, nr::IO_GETEVENTS;
    IoSubmit    => IO_SUBMIT    = 209, nr::IO_SUBMIT;
    IoCancel    => IO_CANCEL    = 210, nr::IO_CANCEL;

    // ── Extended attributes ────────────────────────────────────────────────
    /// The xattr family, x86_64 188-199, asm-generic 5-16. Glue answers all
    /// twelve `EOPNOTSUPP` (one range arm). Added 2026-12-02: without rows
    /// the amd64 kernel answered `ENOSYS`, which CPython's `shutil._copyxattr`
    /// does not tolerate (it does `ENOTSUP`/`ENODATA`/`EINVAL`), so every
    /// `copy2`/`copystat`/`copytree` failed and `pip` could not build an sdist
    /// (`docs/archive/PYTHON_PIP_XATTR_ENOSYS.md`).
    Setxattr     => SETXATTR     = 188, nr::SETXATTR;
    Lsetxattr    => LSETXATTR    = 189, nr::LSETXATTR;
    Fsetxattr    => FSETXATTR    = 190, nr::FSETXATTR;
    Getxattr     => GETXATTR     = 191, nr::GETXATTR;
    Lgetxattr    => LGETXATTR    = 192, nr::LGETXATTR;
    Fgetxattr    => FGETXATTR    = 193, nr::FGETXATTR;
    Listxattr    => LISTXATTR    = 194, nr::LISTXATTR;
    Llistxattr   => LLISTXATTR   = 195, nr::LLISTXATTR;
    Flistxattr   => FLISTXATTR   = 196, nr::FLISTXATTR;
    Removexattr  => REMOVEXATTR  = 197, nr::REMOVEXATTR;
    Lremovexattr => LREMOVEXATTR = 198, nr::LREMOVEXATTR;
    Fremovexattr => FREMOVEXATTR = 199, nr::FREMOVEXATTR;

    // ── System V message queues ────────────────────────────────────────────
    /// `msgget(key, flags)`. Only the message-queue quarter of SysV IPC has an
    /// `akuma-syscalls-glue` implementation (`akuma-syscalls-ipc`) — shared
    /// memory (`shmget`/`shmat`/`shmdt`/`shmctl`) and semaphores
    /// (`semget`/`semop`/`semctl`) have none, and are not in this table.
    MsgGet => MSGGET = 68, nr::MSGGET;
    MsgSnd => MSGSND = 69, nr::MSGSND;
    MsgRcv => MSGRCV = 70, nr::MSGRCV;
    /// `msgctl(msqid, cmd, buf)`. `buf`'s `struct msqid_ds` **is** the same
    /// layout on x86_64 and aarch64 — confirmed against musl's own
    /// `bits/msg.h`/`bits/ipc.h` for both targets, byte for byte identical —
    /// so unlike `epoll_event` this row needed no boundary translation either.
    MsgCtl => MSGCTL = 71, nr::MSGCTL;

    // ── memory ─────────────────────────────────────────────────────────────
    Mmap       => MMAP       = 9,   nr::MMAP;
    Mprotect   => MPROTECT   = 10,  nr::MPROTECT;
    Munmap     => MUNMAP     = 11,  nr::MUNMAP;
    Brk        => BRK        = 12,  nr::BRK;
    /// Added 2026-09-07 with [`Self::Pread64`]. The amd64 kernel answers the
    /// advice decode out of `akuma_syscalls_mem::madvise::action`, which is
    /// where `MADV_FREE`'s deliberate `EINVAL` lives.
    Madvise    => MADVISE    = 28,  nr::MADVISE;
    /// Added 2026-09-07. `akuma_syscalls_mem::mremap` holds the
    /// move-vs-expand decision both kernels build against.
    Mremap     => MREMAP     = 25,  nr::MREMAP;
    /// x86_64 26, asm-generic 227. amd64 routes 26 to its own `mm::sys_msync`
    /// before decoding; Taoxichuan dispatches it by this row (2026-11-01).
    Msync      => MSYNC      = 26,  nr::MSYNC;

    /// Process-wide memory barrier. `akuma-syscalls-mem` has decoded its
    /// command set since that crate existed; only the number was absent.
    Membarrier => MEMBARRIER = 324, nr::MEMBARRIER;
    /// An anonymous file: Firecracker's virtio-net ring buffer maps one twice. Amd64-native.
    MemfdCreate => MEMFD_CREATE = 319, nr::MEMFD_CREATE;

    // ── process lifecycle ──────────────────────────────────────────────────
    /// x86-only `fork`(57)/`vfork`(58) narrow to this with `CLONE_VM` clear;
    /// asm-generic has no number for either.
    Clone      => CLONE      = 56,  nr::CLONE;
    Execve     => EXECVE     = 59,  nr::EXECVE;
    Exit       => EXIT       = 60,  nr::EXIT;
    ExitGroup  => EXIT_GROUP = 231, nr::EXIT_GROUP;
    Wait4      => WAIT4      = 61,  nr::WAIT4;
    /// x86_64 247, asm-generic 95. Taoxichuan serves it through glue (2026-11-01);
    /// amd64 answers `ENOSYS`, as it did before the row.
    Waitid     => WAITID     = 247, nr::WAITID;
    SchedYield => SCHED_YIELD = 24, nr::SCHED_YIELD;
    /// x86_64 202 is `futex` and asm-generic 202 is `accept` — the crossing
    /// that would turn a park into a socket accept.
    Futex      => FUTEX      = 202, nr::FUTEX;
    SetTidAddress => SET_TID_ADDRESS = 218, nr::SET_TID_ADDRESS;
    SetRobustList => SET_ROBUST_LIST = 273, nr::SET_ROBUST_LIST;
    Prlimit64  => PRLIMIT64  = 302, nr::PRLIMIT64;
    /// musl reaches it only when `prlimit64` answers `ENOSYS`; a program that
    /// issues it by hand gets glue's `prlimit64(0, …)` answer.
    Getrlimit  => GETRLIMIT  = 97,  nr::GETRLIMIT;

    // ── identity ───────────────────────────────────────────────────────────
    // What these *return* on the amd64 target is a separate question from what
    // they are called: `getpid` answers a literal 1 and the uid/gid family
    // answers 0 there. Those are pinned decisions in `crates/akuma-kernel-amd64/src/usermode.rs`,
    // not properties of this table.
    Getpid     => GETPID     = 39,  nr::GETPID;
    Getppid    => GETPPID    = 110, nr::GETPPID;
    /// x86_64 186 is `gettid`; asm-generic 178. Rust's `std` prints it in a
    /// panic message, which is how its absence announced itself on amd64.
    Gettid     => GETTID     = 186, nr::GETTID;
    Getuid     => GETUID     = 102, nr::GETUID;
    Getgid     => GETGID     = 104, nr::GETGID;
    Geteuid    => GETEUID    = 107, nr::GETEUID;
    Getegid    => GETEGID    = 108, nr::GETEGID;
    Setuid     => SETUID     = 105, nr::SETUID;
    Setgid     => SETGID     = 106, nr::SETGID;
    /// The rest of the credential family, added 2026-10-14 when credentials
    /// became real (`docs/archive/UNIX_PERMISSIONS.md`). Before that they had
    /// no rows, so on amd64 `setpriv`'s `getresuid` and `gosu`'s `setgroups`
    /// answered `ENOSYS` while AArch64 answered them.
    Setreuid   => SETREUID   = 113, nr::SETREUID;
    Setregid   => SETREGID   = 114, nr::SETREGID;
    Setgroups  => SETGROUPS  = 116, nr::SETGROUPS;
    Setresuid  => SETRESUID  = 117, nr::SETRESUID;
    Getresuid  => GETRESUID  = 118, nr::GETRESUID;
    Setresgid  => SETRESGID  = 119, nr::SETRESGID;
    Getresgid  => GETRESGID  = 120, nr::GETRESGID;
    Setfsuid   => SETFSUID   = 122, nr::SETFSUID;
    Setfsgid   => SETFSGID   = 123, nr::SETFSGID;
    /// x86_64 115 is `getgroups`; asm-generic 158 — where x86_64 158 is
    /// `arch_prctl`, so this row is one of the pairs that makes the two-number
    /// shape earn itself. Added 2026-09-07 because `busybox id` on amd64 printed
    /// `uid=0 gid=0` and then `id: can't get groups`: the number had no variant,
    /// so it could not reach the `sys_getgroups` glue has had all along.
    Getgroups  => GETGROUPS  = 115, nr::GETGROUPS;
    Setpgid    => SETPGID    = 109, nr::SETPGID;
    Getpgid    => GETPGID    = 121, nr::GETPGID;
    Setsid     => SETSID     = 112, nr::SETSID;
    Getsid     => GETSID     = 124, nr::GETSID;
    /// x86_64 125/126; asm-generic 90/91. Added 2026-10-08: **Chromium's
    /// zygote child calls `capset` right after `fork`**, before it pings the
    /// browser (`sandbox/linux/services/credentials.cc`,
    /// `ForkAndDropCapabilitiesInChild`), inside a `CHECK`. With no row the
    /// amd64 kernel answered `ENOSYS`, the `CHECK` killed every child, and
    /// the browser logged "Did not receive ping from zygote child" twelve
    /// times, then "GPU process isn't usable". The `[sc!]` trace showed it
    /// as a bare `nr=126 -> -38`, and the `no row for` print never named it
    /// because its 32-number table was already full. Glue answers both: a
    /// no-op `capset` and a `capget` that negotiates the version and reports
    /// root's full set — this kernel has no capability model, so the set a
    /// program dropped is not what it reads back. Gate: `capprobe.c`.
    Capget     => CAPGET     = 125, nr::CAPGET;
    Capset     => CAPSET     = 126, nr::CAPSET;

    /// Per-process operations — thread names, `PR_SET_*`. Rust `std` sets a
    /// thread's name through it, so every spawned thread in every Rust program
    /// on this target was making a failing syscall.
    Prctl      => PRCTL      = 157, nr::PRCTL;
    /// Which CPUs this process may run on. **`rustc` sizes its codegen thread
    /// pool from it**, so `ENOSYS` here quietly makes every in-guest build
    /// single-threaded — a performance answer delivered as an error.
    SchedGetaffinity => SCHED_GETAFFINITY = 204, nr::SCHED_GETAFFINITY;
    /// Pin a thread to a set of cores (`taskset`, herd's `cpus =`). Handled natively on amd64.
    SchedSetaffinity => SCHED_SETAFFINITY = 203, nr::SCHED_SETAFFINITY;
    /// Scheduling policy and priority, the POSIX `sched_*` family. Akuma has one policy, `SCHED_OTHER`
    /// at priority 0: the setters accept and change nothing, the getters report that. musl's
    /// `pthread_getschedparam` calls the two getters; V8 (codex's code-mode host) logs a line for every
    /// `ENOSYS`.
    SchedSetparam => SCHED_SETPARAM = 142, nr::SCHED_SETPARAM;
    SchedGetparam => SCHED_GETPARAM = 143, nr::SCHED_GETPARAM;
    SchedSetscheduler => SCHED_SETSCHEDULER = 144, nr::SCHED_SETSCHEDULER;
    SchedGetscheduler => SCHED_GETSCHEDULER = 145, nr::SCHED_GETSCHEDULER;
    SchedGetPriorityMax => SCHED_GET_PRIORITY_MAX = 146, nr::SCHED_GET_PRIORITY_MAX;
    SchedGetPriorityMin => SCHED_GET_PRIORITY_MIN = 147, nr::SCHED_GET_PRIORITY_MIN;
    /// File-creation mask. musl reads it during start-up; glue answers the
    /// conventional `0o022` rather than tracking one.
    Umask      => UMASK      = 95,  nr::UMASK;

    // ── signals ────────────────────────────────────────────────────────────
    // Named here because both kernels dispatch the numbers. Every row below
    // has a **different** number on the two architectures, and three of the
    // crossings are live wrong answers rather than misses: x86_64 15
    // (`rt_sigreturn`) is asm-generic `nanosleep`, x86_64 128
    // (`rt_sigtimedwait`) is asm-generic `msgctl`, and x86_64 130
    // (`rt_sigsuspend`) is asm-generic `tkill`. A signal table is exactly where
    // a transposed number is least visible, because the caller is a libc
    // start-up path that ignores the result.
    RtSigaction   => RT_SIGACTION   = 13, nr::RT_SIGACTION;
    RtSigprocmask => RT_SIGPROCMASK = 14, nr::RT_SIGPROCMASK;
    /// x86_64 15, asm-generic 139. The amd64 kernel serves it locally (the
    /// register file it restores is `UserCtx`, not a `UserTrapFrame`); glue's
    /// row is `=> 0`, because on AArch64 `rt_sigreturn` is consumed inside the
    /// EL0 sync handler and never reaches the dispatcher.
    RtSigreturn   => RT_SIGRETURN   = 15, nr::RT_SIGRETURN;
    /// x86_64 130, asm-generic 133. Glue's, for all three kernels: it arms the
    /// restore-sigmask slot that each kernel's frame builder reads.
    RtSigsuspend  => RT_SIGSUSPEND  = 130, nr::RT_SIGSUSPEND;
    /// x86_64 127, asm-generic 136. No kernel served it until 2026-11-02.
    RtSigpending  => RT_SIGPENDING  = 127, nr::RT_SIGPENDING;
    /// x86_64 62, asm-generic 129. Akuma's private 302 is `nr::AKUMA_KILL`;
    /// until 2026-11-01 it was `nr::KILL` and this row named `nr::KILL_LINUX`.
    Kill          => KILL           = 62, nr::KILL;
    /// x86_64 131, asm-generic 132.
    Sigaltstack   => SIGALTSTACK    = 131, nr::SIGALTSTACK;
    /// x86_64 200, asm-generic 130.
    Tkill         => TKILL          = 200, nr::TKILL;
    /// x86_64 128, asm-generic 137. Added 2026-10-08: Chromium's crashpad
    /// client waits in it after asking its handler for a dump, and the
    /// missing row turned that wait into an immediate `ENOSYS`.
    RtSigtimedwait => RT_SIGTIMEDWAIT = 128, nr::RT_SIGTIMEDWAIT;
    /// x86_64 140/141, asm-generic 141/140 — the two are **swapped** between
    /// the tables, which is exactly the transposition a row per call exists to
    /// make impossible. Glue answers a fixed nice 0 (`getpriority`'s `20 -
    /// nice` encoding) and accepts `setpriority` without effect. Chromium calls
    /// `setpriority` for its utility processes (2026-10-08).
    Getpriority    => GETPRIORITY    = 140, nr::GETPRIORITY;
    Setpriority    => SETPRIORITY    = 141, nr::SETPRIORITY;
    /// x86_64 234, asm-generic 131. Note the two numbers are each the *other*
    /// architecture's number for a different signal call — 131 is `sigaltstack`
    /// on x86_64 and `tgkill` on asm-generic, 200 is `tkill` on x86_64 and
    /// `mount` on asm-generic.
    Tgkill        => TGKILL         = 234, nr::TGKILL;

    // ── sockets ────────────────────────────────────────────────────────────
    Socket     => SOCKET     = 41,  nr::SOCKET;
    Bind       => BIND       = 49,  nr::BIND;
    Listen     => LISTEN     = 50,  nr::LISTEN;
    Accept     => ACCEPT     = 43,  nr::ACCEPT;
    /// x86_64 288, asm-generic 242. `accept` with `SOCK_NONBLOCK|SOCK_CLOEXEC`
    /// in `flags`; mio (so every tokio server) accepts only through this one.
    /// Missing until 2026-09-23, so tokio's accepts got `ENOSYS` while smoltcp
    /// completed the handshakes — clients saw TCP connect and no HTTP answer.
    Accept4    => ACCEPT4    = 288, nr::ACCEPT4;
    Connect    => CONNECT    = 42,  nr::CONNECT;
    Sendto     => SENDTO     = 44,  nr::SENDTO;
    Recvfrom   => RECVFROM   = 45,  nr::RECVFROM;
    Sendmsg    => SENDMSG    = 46,  nr::SENDMSG;
    Recvmsg    => RECVMSG    = 47,  nr::RECVMSG;
    Sendmmsg   => SENDMMSG   = 307, nr::SENDMMSG;
    /// A connected pair of AF_UNIX endpoints. Added 2026-09-12 for the amd64
    /// port, where it was the last thing between the guest's `rustc` and a
    /// linked binary — and where it failed nowhere near the linker.
    ///
    /// Rust `std`'s `Command::spawn` declines `posix_spawnp` when the program
    /// has no slash *and* the command overrides `PATH` (spawnp searches the
    /// **caller's** `PATH`, which would be the wrong one). It forks instead,
    /// and the fork path opens a socketpair to carry the child's exec errno
    /// back to the parent — so an `ENOSYS` here surfaces as
    /// `could not exec the linker \`cc\`: Function not implemented`, before
    /// any exec is attempted and with nothing pointing at this syscall.
    /// `docs/archive/RUST_TOOLCHAIN_AMD64.md` § session 3.
    Socketpair => SOCKETPAIR = 53,  nr::SOCKETPAIR;
    Setsockopt => SETSOCKOPT = 54,  nr::SETSOCKOPT;
    Getsockopt => GETSOCKOPT = 55,  nr::GETSOCKOPT;
    Shutdown   => SHUTDOWN   = 48,  nr::SHUTDOWN;
    /// Both absent from this table until 2026-09-18, so amd64 answered
    /// `ENOSYS` while `akuma-syscalls-glue` had implemented them all along.
    /// c-ares calls them on its resolver socket, and a library that treats a
    /// syscall as infallible reads `ENOSYS` as "this kernel is broken" — which
    /// is part of why `curl`/`git` could not resolve a name that `nslookup`
    /// and `getaddrinfo` both resolved fine.
    Getsockname => GETSOCKNAME = 51,  nr::GETSOCKNAME;
    Getpeername => GETPEERNAME = 52,  nr::GETPEERNAME;

    // ── time ───────────────────────────────────────────────────────────────
    // `gettimeofday`(96), `settimeofday`(164) and `time`(201) are x86-only and
    // are absent by rule 2.
    // `alarm`(37) is x86-only too, and is the one absence with a consequence
    // worth naming: musl spells `alarm(3)` as `SYS_alarm` where the number
    // exists and as `setitimer` where it does not, so the aarch64 kernel
    // serves it through `Setitimer` below and this one needs a shim. See
    // `akuma_syscalls_glue::sys_alarm`.
    Nanosleep      => NANOSLEEP       = 35,  nr::NANOSLEEP;
    ClockGettime   => CLOCK_GETTIME   = 228, nr::CLOCK_GETTIME;
    ClockSettime   => CLOCK_SETTIME   = 227, nr::CLOCK_SETTIME;
    Adjtimex       => ADJTIMEX        = 159, nr::ADJTIMEX;
    // Added with C3 (2026-09-12). Every one of these had a working
    // implementation in `akuma-syscalls-time` and no number to reach it by on
    // this architecture, so each was an `ENOSYS` the other kernel does not
    // have. `clock_adjtime` is the widest crossing in the block — x86_64 305
    // against asm-generic 266 — and 305 is `akuma_syscalls_linux::nr::TIME`,
    // an Akuma-private number, which is exactly the wrong-arm-not-no-arm
    // failure this table exists to make impossible.
    ClockGetres    => CLOCK_GETRES    = 229, nr::CLOCK_GETRES;
    ClockNanosleep => CLOCK_NANOSLEEP = 230, nr::CLOCK_NANOSLEEP;
    ClockAdjtime   => CLOCK_ADJTIME   = 305, nr::CLOCK_ADJTIME;
    Setitimer      => SETITIMER       = 38,  nr::SETITIMER;
    Times          => TIMES           = 100, nr::TIMES;
    Getrusage      => GETRUSAGE       = 98,  nr::GETRUSAGE;

    // ── machine / misc ─────────────────────────────────────────────────────
    /// x86_64 63 is `uname` and asm-generic 63 is `read`. Of every crossing in
    /// this table this is the one that would be loudest and least explicable:
    /// a `uname` writing a `utsname` where a `read` was asked for.
    Uname      => UNAME      = 63,  nr::UNAME;
    /// `sethostname` / `setdomainname` — added 2026-10-15 after Gentoo's OpenRC
    /// `hostname` service failed on `ENOSYS` and took `netmount` with it. They
    /// were in neither table: no number, no variant, no handler. x86_64 170/171
    /// are asm-generic 161/162, where 161/162 here are unrelated on x86_64
    /// (`chroot`, `sync`) — the usual wrong-handler-not-no-handler shape.
    /// `chroot` — added 2026-10-15 (OpenSSH's privsep child calls it and died on
    /// `ENOSYS`). x86_64 161 is `chroot` and asm-generic 161 is `sethostname`;
    /// asm-generic 51 is `chroot` and x86_64 51 is `getsockname` — two numbers
    /// that each mean the other's neighbour, which is what this table is for.
    Chroot        => CHROOT        = 161, nr::CHROOT;
    Sethostname   => SETHOSTNAME   = 170, nr::SETHOSTNAME;
    Setdomainname => SETDOMAINNAME = 171, nr::SETDOMAINNAME;
    Sysinfo    => SYSINFO    = 99,  nr::SYSINFO;
    Syslog     => SYSLOG     = 103, nr::SYSLOG;
    Reboot     => REBOOT     = 169, nr::REBOOT;
    Seccomp    => SECCOMP    = 317, nr::SECCOMP;
    Getrandom  => GETRANDOM  = 318, nr::GETRANDOM;
}

/// The x86-only **legacy spellings** that are a modern call with fixed arguments.
///
/// The path calls `rename`, `mkdir`, `rmdir`, `link`, `unlink`, `symlink`,
/// `readlink`, `chmod`, `chown`, `lchown`, and the fd and process calls `open`,
/// `creat`, `stat`, `lstat`, `access`, `pipe`, `getpgrp`, `epoll_create`,
/// `epoll_wait`.
///
/// Each exists on x86_64, has no asm-generic twin (so [`Syscall`] cannot name
/// it - rule 2 above), and means exactly its modern call with `AT_FDCWD` in the
/// directory slots or a zero in the flag slot. Both x86_64 kernels (amd64 and
/// Taoxichuan) apply the fold first and then dispatch the modern call through
/// the same arm as its own spelling, so a legacy number cannot reach a
/// different body. Pure: no state, no user memory.
///
/// Not here, because they are not a fixed rewrite: `poll`, `select` (a
/// millisecond or `timeval` timeout, and `select` writes the time left back),
/// `dup2` (`dup3` refuses `old == new`), `fork`/`vfork`, the three clock calls,
/// and `arch_prctl`, which has no modern call at all.
///
/// Divergences the fold carries from the amd64 record
/// (`docs/archive/AKUMA_AMD64_4B_FOLD_BATCH1.md`): `symlink` (88) is
/// `symlinkat(target, AT_FDCWD, linkpath)` - the dirfd is the SECOND argument.
/// It once dispatched to `utimensat`, which returns 0 and creates nothing, so
/// `ln -s` reported success for months. `rmdir` is `unlinkat` with
/// `AT_REMOVEDIR`; `lchown` is `fchownat` with `AT_SYMLINK_NOFOLLOW`; `link`
/// does not follow the source (flags 0).
pub mod legacy {
    use super::Syscall;

    /// `AT_FDCWD` - the same value (-100) in both ABIs.
    pub const AT_FDCWD: u64 = (-100i64) as u64;
    /// `unlinkat` flag that makes it `rmdir`.
    pub const AT_REMOVEDIR: u64 = 0x200;
    /// `fchownat` flag that makes it `lchown`.
    pub const AT_SYMLINK_NOFOLLOW: u64 = 0x100;

    /// `open(2)`'s `O_CREAT | O_WRONLY | O_TRUNC`, which `creat` means. These
    /// three bits are the same on both ABIs (`open_flags` permutes four others).
    pub const CREAT_FLAGS: u64 = 0o100 | 0o1 | 0o1000;

    /// Every x86_64 number [`fold`] answers for.
    pub const NUMBERS: [u64; 20] =
        [2, 4, 6, 21, 22, 85, 111, 213, 232, 82, 83, 84, 86, 87, 88, 89, 90, 92, 94, 133];

    /// The `*at` call and arguments a legacy path syscall means, or `None`
    /// when `nr` is not one of [`NUMBERS`].
    #[must_use]
    pub const fn fold(nr: u64, a: [u64; 6]) -> Option<(Syscall, [u64; 6])> {
        let [a1, a2, a3, a4, ..] = a;
        Some(match nr {
            2 => (Syscall::Openat, [AT_FDCWD, a1, a2, a3, 0, 0]),
            4 => (Syscall::Newfstatat, [AT_FDCWD, a1, a2, 0, 0, 0]),
            6 => (Syscall::Newfstatat, [AT_FDCWD, a1, a2, AT_SYMLINK_NOFOLLOW, 0, 0]),
            21 => (Syscall::Faccessat, [AT_FDCWD, a1, a2, 0, 0, 0]),
            22 => (Syscall::Pipe2, [a1, 0, 0, 0, 0, 0]),
            85 => (Syscall::Openat, [AT_FDCWD, a1, CREAT_FLAGS, a2, 0, 0]),
            111 => (Syscall::Getpgid, [0; 6]),
            213 => (Syscall::EpollCreate1, [0; 6]),
            // `epoll_wait` is `epoll_pwait` with no signal mask.
            232 => (Syscall::EpollPwait, [a1, a2, a3, a4, 0, 0]),
            82 => (Syscall::Renameat, [AT_FDCWD, a1, AT_FDCWD, a2, 0, 0]),
            83 => (Syscall::Mkdirat, [AT_FDCWD, a1, a2, 0, 0, 0]),
            // `mknod(path, mode, dev)`: musl's `mkfifo` on x86_64.
            133 => (Syscall::Mknodat, [AT_FDCWD, a1, a2, a3, 0, 0]),
            84 => (Syscall::Unlinkat, [AT_FDCWD, a1, AT_REMOVEDIR, 0, 0, 0]),
            86 => (Syscall::Linkat, [AT_FDCWD, a1, AT_FDCWD, a2, 0, 0]),
            87 => (Syscall::Unlinkat, [AT_FDCWD, a1, 0, 0, 0, 0]),
            88 => (Syscall::Symlinkat, [a1, AT_FDCWD, a2, 0, 0, 0]),
            89 => (Syscall::Readlinkat, [AT_FDCWD, a1, a2, a3, 0, 0]),
            90 => (Syscall::Fchmodat, [AT_FDCWD, a1, a2, 0, 0, 0]),
            92 => (Syscall::Fchownat, [AT_FDCWD, a1, a2, a3, 0, 0]),
            94 => (Syscall::Fchownat, [AT_FDCWD, a1, a2, a3, AT_SYMLINK_NOFOLLOW, 0]),
            _ => return None,
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn every_legacy_number_is_x86_only() {
            for n in NUMBERS {
                assert!(Syscall::from_x86_64(n).is_none(), "{n} is also in the table");
                assert!(fold(n, [0; 6]).is_some(), "{n} has no fold");
            }
            assert!(fold(257, [0; 6]).is_none());
        }

        #[test]
        fn fd_spellings() {
            assert_eq!(fold(2, [5, 6, 7, 0, 0, 0]), Some((Syscall::Openat, [AT_FDCWD, 5, 6, 7, 0, 0])));
            assert_eq!(fold(85, [5, 7, 0, 0, 0, 0]).unwrap().1[..4], [AT_FDCWD, 5, CREAT_FLAGS, 7]);
            assert_eq!(fold(4, [5, 6, 9, 0, 0, 0]).unwrap().1[3], 0);
            assert_eq!(fold(6, [5, 6, 9, 0, 0, 0]).unwrap().1[3], AT_SYMLINK_NOFOLLOW);
            assert_eq!(fold(22, [5, 9, 0, 0, 0, 0]).unwrap().1[..2], [5, 0]);
            // The sigmask and its size are dropped, whatever the registers held.
            assert_eq!(fold(232, [1, 2, 3, 4, 5, 6]).unwrap().1, [1, 2, 3, 4, 0, 0]);
        }

        #[test]
        fn symlink_puts_the_dirfd_second() {
            let (c, a) = fold(88, [11, 22, 0, 0, 0, 0]).unwrap();
            assert_eq!(c, Syscall::Symlinkat);
            assert_eq!(&a[..3], &[11, AT_FDCWD, 22]);
        }

        #[test]
        fn flags_that_change_the_meaning() {
            assert_eq!(fold(84, [5, 0, 0, 0, 0, 0]).unwrap().1[2], AT_REMOVEDIR);
            assert_eq!(fold(94, [5, 1, 2, 0, 0, 0]).unwrap().1[4], AT_SYMLINK_NOFOLLOW);
            assert_eq!(fold(92, [5, 1, 2, 0, 0, 0]).unwrap().1[4], 0);
            assert_eq!(fold(89, [5, 6, 7, 0, 0, 0]).unwrap().1[..4], [AT_FDCWD, 5, 6, 7]);
        }
    }
}

/// `openat(2)`'s flag word, **on which architecture** — the second vocabulary
/// this crate translates, and the same failure mode as the first.
///
/// # The problem
///
/// [`Syscall`] above exists because a syscall *number* means different things on
/// the two architectures. So does an `open(2)` *flag bit*, and for a reason that
/// is easy to miss: aarch64 Linux keeps the **32-bit ARM** fcntl values rather
/// than the asm-generic ones x86-64 uses, and the difference is not a shift or
/// an offset — it is a **permutation of four bits**, so every one of them is a
/// valid flag on both sides and none of them is ever rejected.
///
/// Taken from the musl headers this tree's own userspace is built against
/// (Alpine's `musl-dev` for each architecture, `bits/fcntl.h`),
/// which is the right source for this question: what matters is not what a
/// kernel header says but what the libc in the guest actually passes.
///
/// | bit | aarch64 | x86_64 |
/// |---:|---|---|
/// | `0o40000`  | `O_DIRECTORY` | `O_DIRECT` |
/// | `0o100000` | `O_NOFOLLOW`  | `O_LARGEFILE` |
/// | `0o200000` | `O_DIRECT`    | `O_DIRECTORY` |
/// | `0o400000` | `O_LARGEFILE` | `O_NOFOLLOW` |
///
/// **Every other `O_*` bit is identical on the two architectures** —
/// `O_CREAT`, `O_EXCL`, `O_NOCTTY`, `O_TRUNC`, `O_APPEND`, `O_NONBLOCK`,
/// `O_DSYNC`, `O_ASYNC`, `O_NOATIME`, `O_CLOEXEC`, `O_PATH` and `__O_TMPFILE`
/// — which is exactly what makes this dangerous. A reader who spot-checks
/// `O_CREAT` and `O_CLOEXEC` concludes the encodings agree, and
/// `crates/akuma-kernel-amd64/src/fd.rs` said so in a comment for months
/// ("on x86_64 they happen to share the same numeric encoding").
///
/// # Why it is a *silent* wrong answer, twice over
///
/// The permutation is two transpositions, and both of them turn one real flag
/// into another real flag:
///
/// - **`O_DIRECTORY` ↔ `O_DIRECT`.** An x86_64 caller asking for
///   `O_DIRECTORY` (`0o200000`) read with the aarch64 table is asking for
///   `O_DIRECT` — a cache hint — so the "this had better be a directory"
///   check never runs. In the other direction an `O_DIRECT` read becomes
///   `O_DIRECTORY`, and an ordinary file open is refused as not-a-directory.
/// - **`O_NOFOLLOW` ↔ `O_LARGEFILE`.** musl passes `O_LARGEFILE` on nothing
///   and glibc passes it on almost everything, so this one reads as
///   "don't follow symlinks" on a caller that never asked.
///
/// And the compound flag inherits it: `O_TMPFILE` is
/// `__O_TMPFILE | O_DIRECTORY`, so it is `0o20040000` on aarch64 and
/// `0o20200000` on x86_64. `akuma-syscalls-glue`'s `sys_openat` **refuses**
/// `O_TMPFILE` on purpose — apk-tools 3 probes for it, and an open that
/// succeeds and then silently discards the bytes surfaced as
/// `UNTRUSTED signature` over a download that was fine
/// (`docs/archive/APK_OTMPFILE_DIR_FD.md`). Fed an untranslated x86_64 flag
/// word, that refusal **does not fire**: `0o20200000 & 0o20040000` is
/// `0o20000000`, not the mask, so the guard tests false and the bug comes
/// back — on the architecture that has never seen it.
///
/// # Where to apply it
///
/// Once, at the amd64 syscall boundary, exactly like [`Syscall::from_x86_64`]:
/// what a `KernelFile` stores and what `akuma-syscalls-glue` reads is then the
/// asm-generic encoding on both kernels, and no shared crate has to know which
/// architecture it is serving.
pub mod open_flags {
    /// The x86_64 (asm-generic) values of the four permuted bits.
    ///
    /// Literals, because this crate owns the x86_64 table — the same split as
    /// the syscall numbers above.
    pub mod x86_64 {
        pub const O_DIRECT: u32 = 0o40_000;
        pub const O_LARGEFILE: u32 = 0o100_000;
        pub const O_DIRECTORY: u32 = 0o200_000;
        pub const O_NOFOLLOW: u32 = 0o400_000;
        /// `__O_TMPFILE | O_DIRECTORY`, x86_64 encoding.
        pub const O_TMPFILE: u32 = 0o20_200_000;
    }

    /// The aarch64 (32-bit ARM) values of the same four bits.
    ///
    /// `O_DIRECTORY` and `O_NOFOLLOW` are *paths into* `akuma-syscalls-linux`,
    /// which owns the aarch64 table, so those two cannot drift. `O_DIRECT` and
    /// `O_LARGEFILE` are literals because that crate does not name them: its
    /// rule is that a constant appears when a caller needs it, and nothing in
    /// the AArch64 kernel reads either flag. They are needed **here** even so —
    /// a translation that passed them through unchanged would leave them
    /// meaning the other flag, which is the whole defect.
    pub mod aarch64 {
        pub use akuma_syscalls_linux::flags::open::{O_DIRECTORY, O_NOFOLLOW, O_TMPFILE};
        pub const O_DIRECT: u32 = 0o200_000;
        pub const O_LARGEFILE: u32 = 0o400_000;
    }

    /// The four bits that differ. Everything outside this mask is shared.
    const PERMUTED: u32 = 0o40_000 | 0o100_000 | 0o200_000 | 0o400_000;

    /// Re-encode an x86_64 `open(2)` flag word in the aarch64 encoding — the
    /// one every shared crate in this tree reads.
    #[must_use]
    pub const fn x86_64_to_aarch64(flags: u32) -> u32 {
        let mut out = flags & !PERMUTED;
        if flags & x86_64::O_DIRECT != 0 {
            out |= aarch64::O_DIRECT;
        }
        if flags & x86_64::O_LARGEFILE != 0 {
            out |= aarch64::O_LARGEFILE;
        }
        if flags & x86_64::O_DIRECTORY != 0 {
            out |= aarch64::O_DIRECTORY;
        }
        if flags & x86_64::O_NOFOLLOW != 0 {
            out |= aarch64::O_NOFOLLOW;
        }
        out
    }

    /// The inverse, for a value going back out to an x86_64 caller —
    /// `fcntl(F_GETFL)` is the one that matters.
    ///
    /// Written out rather than aliased to [`x86_64_to_aarch64`]. The two
    /// happen to be the same function today, because a permutation made of
    /// transpositions is its own inverse, and `translation_is_an_involution`
    /// pins that — but leaning on it silently would mean a future bit that is
    /// *not* self-inverse (a genuine renumbering rather than a swap) breaking
    /// one direction with nothing to say which.
    #[must_use]
    pub const fn aarch64_to_x86_64(flags: u32) -> u32 {
        let mut out = flags & !PERMUTED;
        if flags & aarch64::O_DIRECT != 0 {
            out |= x86_64::O_DIRECT;
        }
        if flags & aarch64::O_LARGEFILE != 0 {
            out |= x86_64::O_LARGEFILE;
        }
        if flags & aarch64::O_DIRECTORY != 0 {
            out |= x86_64::O_DIRECTORY;
        }
        if flags & aarch64::O_NOFOLLOW != 0 {
            out |= x86_64::O_NOFOLLOW;
        }
        out
    }
}

/// `struct stat`, on which architecture.
///
/// The third vocabulary this crate carries, after the syscall numbers and
/// `open(2)`'s flag word. `akuma_syscalls_linux::Stat` is the **aarch64**
/// (`asm-generic/stat.h`) layout — its own header says so, and every shared
/// crate that fills a `stat` fills that one. x86_64 predates `asm-generic` here
/// too: `struct stat` is 144 bytes rather than 128, `st_nlink` is 8 bytes at
/// offset 16 rather than 4 at offset 20, and `st_mode` lands at 24 rather than
/// 16 — so a buffer filled in the aarch64 layout and handed to an x86_64 `ls`
/// reads `st_mode` out of the middle of `st_nlink` and every field after it is
/// shifted.
///
/// The amd64 kernel used to carry this as a hand-rolled `encode_stat` writing
/// literal offsets into a `[u8; 144]`, beside a comment calling it "proposal
/// item 5 territory". This is that item: the layout with `offset_of!`
/// assertions, and a converter from the shared fill.
pub mod stat {
    use akuma_syscalls_linux::Stat as AsmGeneric;

    /// `struct stat` as x86_64 Linux defines it
    /// (`arch/x86/include/uapi/asm/stat.h`, 64-bit), 144 bytes.
    ///
    /// The `__pad0`/`__unused` fields are `pub` so the struct reads next to the
    /// C one — the same choice `akuma_syscalls_linux::Stat` makes.
    #[repr(C)]
    #[derive(Clone, Copy, Default, Debug)]
    #[allow(clippy::pub_underscore_fields)]
    pub struct X8664 {
        pub st_dev: u64,
        pub st_ino: u64,
        pub st_nlink: u64,
        pub st_mode: u32,
        pub st_uid: u32,
        pub st_gid: u32,
        pub __pad0: u32,
        pub st_rdev: u64,
        pub st_size: i64,
        pub st_blksize: i64,
        pub st_blocks: i64,
        pub st_atime: i64,
        pub st_atime_nsec: i64,
        pub st_mtime: i64,
        pub st_mtime_nsec: i64,
        pub st_ctime: i64,
        pub st_ctime_nsec: i64,
        pub __unused: [i64; 3],
    }
    akuma_pod::pod!(X8664 {
        st_dev: u64,
        st_ino: u64,
        st_nlink: u64,
        st_mode: u32,
        st_uid: u32,
        st_gid: u32,
        __pad0: u32,
        st_rdev: u64,
        st_size: i64,
        st_blksize: i64,
        st_blocks: i64,
        st_atime: i64,
        st_atime_nsec: i64,
        st_mtime: i64,
        st_mtime_nsec: i64,
        st_ctime: i64,
        st_ctime_nsec: i64,
        __unused: [i64; 3],
    });

    /// Re-lay a shared (aarch64) `struct stat` in the x86_64 layout.
    ///
    /// Field-by-field, not a reinterpret: the two structs disagree about
    /// `st_nlink`'s width and about the order of `st_rdev`/`st_mode`, so there
    /// is no cast that does this. Every field `akuma-syscalls-glue` actually
    /// fills is carried; the padding words stay zero, matching what the old
    /// `encode_stat` left them as.
    #[must_use]
    pub fn to_x86_64(s: &AsmGeneric) -> X8664 {
        X8664 {
            st_dev: s.st_dev,
            st_ino: s.st_ino,
            st_nlink: u64::from(s.st_nlink),
            st_mode: s.st_mode,
            st_uid: s.st_uid,
            st_gid: s.st_gid,
            __pad0: 0,
            st_rdev: s.st_rdev,
            st_size: s.st_size,
            st_blksize: i64::from(s.st_blksize),
            st_blocks: s.st_blocks,
            st_atime: s.st_atime,
            st_atime_nsec: s.st_atime_nsec,
            st_mtime: s.st_mtime,
            st_mtime_nsec: s.st_mtime_nsec,
            st_ctime: s.st_ctime,
            st_ctime_nsec: s.st_ctime_nsec,
            __unused: [0; 3],
        }
    }

    // The offsets the amd64 kernel's `encode_stat` spelled as literals
    // (`ST_INO`, `ST_NLINK`, `ST_MODE`, `ST_SIZE`, `ST_BLKSIZE`, `ST_BLOCKS`,
    // `ST_ATIME`, `ST_MTIME`, `ST_CTIME`). A layout change that moves one is a
    // build failure rather than an `ls` reading the wrong field.
    const _: () = assert!(core::mem::size_of::<X8664>() == 144);
    const _: () = assert!(core::mem::offset_of!(X8664, st_ino) == 8);
    const _: () = assert!(core::mem::offset_of!(X8664, st_nlink) == 16);
    const _: () = assert!(core::mem::offset_of!(X8664, st_mode) == 24);
    const _: () = assert!(core::mem::offset_of!(X8664, st_rdev) == 40);
    const _: () = assert!(core::mem::offset_of!(X8664, st_size) == 48);
    const _: () = assert!(core::mem::offset_of!(X8664, st_blksize) == 56);
    const _: () = assert!(core::mem::offset_of!(X8664, st_blocks) == 64);
    const _: () = assert!(core::mem::offset_of!(X8664, st_atime) == 72);
    const _: () = assert!(core::mem::offset_of!(X8664, st_mtime) == 88);
    const _: () = assert!(core::mem::offset_of!(X8664, st_ctime) == 104);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every variant the table names must survive a round trip on both
    /// architectures.
    ///
    /// `ALL` is generated from the same rows as the encodes and decodes, so this
    /// is exhaustive by construction — unlike the hand-written list it replaced,
    /// which could go stale silently.
    #[test]
    fn round_trip_on_both_architectures() {
        for &s in Syscall::ALL {
            let (x, a) = (s.to_x86_64(), s.to_aarch64());
            assert_eq!(Syscall::from_x86_64(x), Some(s), "x86_64 {x} -> {s:?}");
            assert_eq!(Syscall::from_aarch64(a), Some(s), "aarch64 {a} -> {s:?}");
        }
    }

    /// No two syscalls may share a number on either side.
    ///
    /// The `match` arms already make a duplicate an `unreachable_patterns`
    /// warning, but a warning is not a gate — and `to_*` would still happily
    /// encode both variants to the same number, so the round trip above would
    /// fail somewhere unhelpful. This says which two rows collided.
    #[test]
    fn every_number_is_claimed_once() {
        for (i, &a) in Syscall::ALL.iter().enumerate() {
            for &b in &Syscall::ALL[i + 1..] {
                assert_ne!(a.to_x86_64(), b.to_x86_64(), "x86_64: {a:?} vs {b:?}");
                assert_ne!(a.to_aarch64(), b.to_aarch64(), "aarch64: {a:?} vs {b:?}");
            }
        }
    }

    /// The two tables must actually differ, and differ *where Linux differs*.
    ///
    /// Modelled on `akuma-firecracker`'s `no_address_is_hardcoded`, and for the
    /// same reason: the failure this guards against is a second table that was
    /// copied from the first, which looks correct until it is used. If this ever
    /// The rows added for the in-guest `cargo`, pinned by **both** numbers.
    ///
    /// `syscall_table!` generates the decodes from one row, so the macro cannot
    /// let the two halves drift — but nothing stops a row from carrying a
    /// transposed digit, and the failure mode of that is the worst one this
    /// crate has: a call dispatched to the **wrong handler**, silently. x86_64
    /// `symlink`(88) once reached `sys_utimensat`, which returns 0, so `ln -s`
    /// reported success and created nothing for months
    /// (`docs/archive/AKUMA_AMD64_C1_DISPATCH_VOCABULARY.md`).
    ///
    /// Written out here rather than derived, because a test that computes the
    /// expected number the same way the table does agrees with itself. Every
    /// pair below was read off a running guest's `[syscall] no row for x86_64
    /// nr=…` line and checked against `asm-generic/unistd.h`.
    #[test]
    fn the_cargo_batch_carries_both_numbers() {
        for (call, x86, generic) in [
            (Syscall::Pwrite64, 18u64, 68u64),
            (Syscall::Umask, 95, 166),
            (Syscall::Prctl, 157, 167),
            (Syscall::Seccomp, 317, 277),
            (Syscall::SchedGetaffinity, 204, 123),
            (Syscall::SchedSetaffinity, 203, 122),
            (Syscall::SchedSetparam, 142, 118),
            (Syscall::SchedGetparam, 143, 121),
            (Syscall::SchedSetscheduler, 144, 119),
            (Syscall::SchedGetscheduler, 145, 120),
            (Syscall::SchedGetPriorityMax, 146, 125),
            (Syscall::SchedGetPriorityMin, 147, 126),
            (Syscall::Fchownat, 260, 54),
            (Syscall::Linkat, 265, 37),
            (Syscall::Membarrier, 324, 283),
            (Syscall::MemfdCreate, 319, 279),
            (Syscall::Pwritev2, 328, 287),
            (Syscall::Fsync, 74, 82),
            (Syscall::Fdatasync, 75, 83),
            (Syscall::Fadvise64, 221, 223),
            (Syscall::Accept4, 288, 242),
        ] {
            assert_eq!(
                Syscall::from_x86_64(x86),
                Some(call),
                "x86_64 {x86} must decode to {call:?}"
            );
            assert_eq!(call.to_x86_64(), x86, "{call:?} must encode back to {x86}");
            assert_eq!(
                call.to_aarch64(),
                generic,
                "{call:?} must reach glue as asm-generic {generic}"
            );
            assert_eq!(
                Syscall::from_aarch64(generic),
                Some(call),
                "asm-generic {generic} must decode to {call:?}"
            );
        }
    }

    /// The credential rows, pinned by both numbers for the same reason as the
    /// cargo batch above: a transposed digit here would send `setresuid` to
    /// `getresuid`'s handler, and a privilege drop that silently does not
    /// happen is the worst failure this family has.
    #[test]
    fn the_credential_rows_carry_both_numbers() {
        for (call, x86, generic) in [
            (Syscall::Setreuid, 113u64, 145u64),
            (Syscall::Setregid, 114, 143),
            (Syscall::Setgroups, 116, 159),
            (Syscall::Setresuid, 117, 147),
            (Syscall::Getresuid, 118, 148),
            (Syscall::Setresgid, 119, 149),
            (Syscall::Getresgid, 120, 150),
            (Syscall::Setfsuid, 122, 151),
            (Syscall::Setfsgid, 123, 152),
            (Syscall::Fchown, 93, 55),
            (Syscall::Truncate, 76, 45),
        ] {
            assert_eq!(Syscall::from_x86_64(x86), Some(call), "x86_64 {x86}");
            assert_eq!(call.to_x86_64(), x86);
            assert_eq!(call.to_aarch64(), generic, "{call:?} -> asm-generic {generic}");
            assert_eq!(Syscall::from_aarch64(generic), Some(call));
        }
    }

    /// The xattr rows: x86_64 188-199 against asm-generic 5-16, in the same
    /// order on both sides, so `listxattr` cannot land on `getxattr`'s number.
    #[test]
    fn the_xattr_rows_carry_both_numbers() {
        use Syscall::*;
        let rows = [
            Setxattr, Lsetxattr, Fsetxattr, Getxattr, Lgetxattr, Fgetxattr,
            Listxattr, Llistxattr, Flistxattr, Removexattr, Lremovexattr, Fremovexattr,
        ];
        for (i, call) in rows.into_iter().enumerate() {
            let (x86, generic) = (188 + i as u64, 5 + i as u64);
            assert_eq!(Syscall::from_x86_64(x86), Some(call), "x86_64 {x86}");
            assert_eq!(call.to_x86_64(), x86);
            assert_eq!(call.to_aarch64(), generic, "{call:?} -> asm-generic {generic}");
            assert_eq!(Syscall::from_aarch64(generic), Some(call));
        }
        assert_eq!(Syscall::Listxattr.to_x86_64(), 194);
    }

    /// passes trivially — because someone "unified" the numbering — the bug it
    /// exists to catch is already in the tree.
    #[test]
    fn tables_disagree_where_linux_does() {
        // From 424 (`pidfd_send_signal`) up Linux numbers every architecture alike, so
        // `faccessat2` (439) and `close_range` (436) are the same digit in both tables.
        // Below that line the tables were drawn independently and must all differ.
        let legacy = || Syscall::ALL.iter().filter(|s| s.to_x86_64() < 424);
        let differing = legacy().filter(|s| s.to_x86_64() != s.to_aarch64()).count();
        assert_eq!(
            differing,
            legacy().count(),
            "the two ABIs agree on some pre-424 syscall, which Linux does not"
        );
        for s in Syscall::ALL.iter().filter(|s| s.to_x86_64() >= 424) {
            assert_eq!(s.to_x86_64(), s.to_aarch64(), "{s:?}: the unified numbering must agree");
        }

        // Spot-checks against the kernel tables, so a mass edit cannot drift
        // both sides together.
        assert_eq!(Syscall::Read.to_x86_64(), 0);
        assert_eq!(Syscall::Read.to_aarch64(), 63);
        assert_eq!(Syscall::Exit.to_x86_64(), 60);
        assert_eq!(Syscall::Exit.to_aarch64(), 93);
        assert_eq!(Syscall::ExitGroup.to_x86_64(), 231);
        assert_eq!(Syscall::ExitGroup.to_aarch64(), 94);
    }

    /// The collision that makes using the wrong table *worse* than an error.
    ///
    /// Number 0 is `read` on x86_64 and `io_setup` under `asm-generic`. A
    /// dispatcher fed the wrong table does not fail to find a handler — it finds
    /// the wrong one, and a `read` that runs `io_setup` corrupts rather than
    /// crashes.
    #[test]
    fn zero_means_different_things() {
        assert_eq!(Syscall::from_x86_64(0), Some(Syscall::Read));
        assert_eq!(nr::IO_SETUP, 0);
        assert_ne!(Syscall::from_aarch64(0), Some(Syscall::Read));
    }

    /// The crossings that C1 exists to make impossible, spelled out.
    ///
    /// Each of these numbers is dispatched by the amd64 kernel meaning one call
    /// and by `akuma-syscalls-glue` meaning another. They are the reason the
    /// translation happens at the boundary in one place rather than being
    /// assumed to be unnecessary anywhere.
    #[test]
    fn collisions_that_would_corrupt() {
        // (number, what x86_64 means, what asm-generic means)
        let crossings = [
            (0u64, Syscall::Read, Syscall::from_aarch64(0)),
            (32, Syscall::Dup, Some(Syscall::Flock)),
            (43, Syscall::Accept, Some(Syscall::Statfs)),
            (63, Syscall::Uname, Some(Syscall::Read)),
            (73, Syscall::Flock, Some(Syscall::Ppoll)),
            (79, Syscall::Getcwd, Some(Syscall::Newfstatat)),
            (202, Syscall::Futex, Some(Syscall::Accept)),
        ];
        for (n, x, a) in crossings {
            assert_eq!(Syscall::from_x86_64(n), Some(x), "x86_64 {n}");
            assert_eq!(Syscall::from_aarch64(n), a, "aarch64 {n}");
            assert_ne!(Some(x), a, "{n} would not be a crossing at all");
        }
    }

    #[test]
    fn unknown_numbers_decode_to_none() {
        assert_eq!(Syscall::from_x86_64(u64::MAX), None);
        assert_eq!(Syscall::from_aarch64(u64::MAX), None);
        // 231 is exit_group on x86_64 and unassigned under asm-generic.
        assert_eq!(Syscall::from_x86_64(231), Some(Syscall::ExitGroup));
        assert_eq!(Syscall::from_aarch64(231), None);
    }

    /// The x86-only legacy spellings must stay *out* of the table.
    ///
    /// Rule 2 of the crate header. Each of these has no asm-generic number, so a
    /// row for it would have to invent one; the amd64 kernel narrows each to an
    /// `*at` call with `AT_FDCWD` instead. If one of these ever decodes, someone
    /// has given a legacy call a number it does not have on aarch64.
    #[test]
    fn x86_only_legacy_spellings_are_not_in_the_table() {
        // `open`, `stat`, `lstat`, `poll`, `access`, `pipe`, `select`, `dup2`,
        // `fork`, `vfork`, `rename`, `mkdir`, `rmdir`, `unlink`, `symlink`,
        // `readlink`, `gettimeofday`, `getpgrp`, `arch_prctl`, `settimeofday`,
        // `time`, `chmod`. (`chmod` has no asm-generic twin — `fchmod`/`fchmodat`
        // do — so it narrows to `fchmodat(AT_FDCWD, …)` in the amd64 kernel
        // rather than getting a row.) `epoll_create`(213) and `epoll_wait`(232)
        // joined the list with [`Syscall::EpollCreate1`]/[`Syscall::EpollPwait`]
        // — asm-generic only ever had the `1`/`p` spellings.
        for n in [
            2u64, 4, 6, 7, 21, 22, 23, 33, 57, 58, 82, 83, 84, 87, 88, 89, 90, 96, 111, 158, 164,
            201, 213, 232,
        ]
        {
            assert_eq!(
                Syscall::from_x86_64(n),
                None,
                "x86_64 {n} is a legacy spelling with no asm-generic twin"
            );
        }
    }

    /// The two numbers this widening had to add to `akuma-syscalls-linux`.
    ///
    /// Both are calls the AArch64 kernel does not dispatch, so nothing else in
    /// the tree would notice a wrong value.
    #[test]
    fn newly_named_asm_generic_numbers() {
        assert_eq!(Syscall::Syslog.to_aarch64(), 116);
        assert_eq!(Syscall::Getsid.to_aarch64(), 156);
    }

    /// `sethostname`/`setdomainname` (2026-10-15): x86_64 170/171, asm-generic
    /// 161/162 — and 170/171 on asm-generic are `setsid`-adjacent calls this
    /// table must never answer for.
    #[test]
    fn hostname_rows() {
        assert_eq!(Syscall::Sethostname.to_x86_64(), 170);
        assert_eq!(Syscall::Sethostname.to_aarch64(), 161);
        assert_eq!(Syscall::Setdomainname.to_x86_64(), 171);
        assert_eq!(Syscall::Setdomainname.to_aarch64(), 162);
        assert_eq!(Syscall::from_x86_64(170), Some(Syscall::Sethostname));
        assert_eq!(Syscall::from_aarch64(162), Some(Syscall::Setdomainname));
        assert_eq!(Syscall::Chroot.to_x86_64(), 161);
        assert_eq!(Syscall::Chroot.to_aarch64(), 51);
        assert_eq!(Syscall::from_x86_64(161), Some(Syscall::Chroot));
        assert_eq!(Syscall::from_aarch64(161), Some(Syscall::Sethostname));
        // x86_64 161 is `chroot`, 162 `sync`: neither may decode as a hostname call.
        assert_ne!(Syscall::from_x86_64(161), Some(Syscall::Sethostname));
        assert_ne!(Syscall::from_x86_64(162), Some(Syscall::Setdomainname));
    }

    /// The `chdir`/`fchmod`/`fchmodat` rows of 2026-09-12 — the calls whose
    /// implementations pre-dated their numbers on amd64
    /// (`docs/archive/RUST_TOOLCHAIN_AMD64.md`).
    #[test]
    fn cwd_and_mode_rows() {
        assert_eq!(Syscall::Chdir.to_x86_64(), 80);
        assert_eq!(Syscall::Chdir.to_aarch64(), nr::CHDIR);
        assert_eq!(Syscall::Fchdir.to_x86_64(), 81);
        assert_eq!(Syscall::Fchdir.to_aarch64(), nr::FCHDIR);
        assert_eq!(Syscall::Fchmod.to_x86_64(), 91);
        assert_eq!(Syscall::Fchmod.to_aarch64(), nr::FCHMOD);
        assert_eq!(Syscall::Fchmodat.to_x86_64(), 268);
        assert_eq!(Syscall::Fchmodat.to_aarch64(), nr::FCHMODAT);
    }

    // ── the open(2) flag vocabulary ──────────────────────────────────────

    /// The four permuted bits round trip, and the translation is total.
    ///
    /// `PERMUTED` is private, so this walks every bit of the word instead:
    /// a translation that dropped a bit, or invented one, fails here.
    #[test]
    fn every_bit_survives_a_round_trip() {
        for bit in 0..32 {
            let x = 1u32 << bit;
            let a = open_flags::x86_64_to_aarch64(x);
            assert_eq!(a.count_ones(), 1, "x86_64 bit {bit} did not map to one bit");
            assert_eq!(
                open_flags::aarch64_to_x86_64(a),
                x,
                "x86_64 bit {bit} did not round trip"
            );
        }
    }

    /// Only four bits move. This is the claim the module's table makes, and it
    /// is the one a reader is most likely to assume without checking — the
    /// comment in `crates/akuma-kernel-amd64/src/fd.rs` asserted the *opposite* ("they happen to
    /// share the same numeric encoding") for months.
    #[test]
    fn exactly_four_bits_are_permuted() {
        let mut moved = [0u32; 32];
        let mut n = 0;
        for bit in 0..32u32 {
            let x = 1u32 << bit;
            if open_flags::x86_64_to_aarch64(x) != x {
                moved[n] = x;
                n += 1;
            }
        }
        assert_eq!(
            &moved[..n],
            &[0o40_000, 0o100_000, 0o200_000, 0o400_000],
            "the permuted set is not the four bits the table names"
        );
    }

    /// A permutation made of transpositions is its own inverse. Pinned rather
    /// than relied on — see [`open_flags::aarch64_to_x86_64`].
    #[test]
    fn translation_is_an_involution() {
        for bit in 0..32u32 {
            let x = 1u32 << bit;
            assert_eq!(
                open_flags::x86_64_to_aarch64(x),
                open_flags::aarch64_to_x86_64(x),
                "bit {bit}"
            );
        }
    }

    /// The aarch64 half must agree with the crate that owns the aarch64 table.
    ///
    /// Two of the four are re-exports and cannot drift; the other two are
    /// literals here, so this is the check that they were read off the same
    /// header as their neighbours.
    #[test]
    fn aarch64_values_match_the_asm_generic_crate() {
        use akuma_syscalls_linux::flags::open as linux;
        assert_eq!(open_flags::aarch64::O_DIRECTORY, linux::O_DIRECTORY);
        assert_eq!(open_flags::aarch64::O_NOFOLLOW, linux::O_NOFOLLOW);
        assert_eq!(open_flags::aarch64::O_TMPFILE, linux::O_TMPFILE);
        // The two this crate declares itself, against the ARM fcntl block they
        // came out of: `O_DIRECT` and `O_LARGEFILE` are the *other* halves of
        // the two transpositions, so each must equal the x86_64 value of its
        // partner.
        assert_eq!(open_flags::aarch64::O_DIRECT, open_flags::x86_64::O_DIRECTORY);
        assert_eq!(open_flags::aarch64::O_LARGEFILE, open_flags::x86_64::O_NOFOLLOW);
    }

    /// **The silent failure this module exists to prevent.**
    ///
    /// `akuma-syscalls-glue`'s `sys_openat` refuses `O_TMPFILE` on purpose:
    /// apk-tools 3 probes for it, and an open that succeeds and then discards
    /// the bytes surfaced as `UNTRUSTED signature` over a good download
    /// (`docs/archive/APK_OTMPFILE_DIR_FD.md`). Fed the x86_64 encoding
    /// untranslated, that guard tests false — so the assertion that matters is
    /// the *negative* one.
    #[test]
    fn untranslated_o_tmpfile_defeats_the_guard() {
        let asked = open_flags::x86_64::O_TMPFILE;
        let guard = akuma_syscalls_linux::flags::open::O_TMPFILE;

        // What the bug looks like: the flag is set, and the guard says no.
        assert_ne!(asked & guard, guard, "this is the defect, not the fix");

        // And what the translation restores.
        assert_eq!(
            open_flags::x86_64_to_aarch64(asked) & guard,
            guard,
            "translated, the refusal fires"
        );
    }

    /// The other transposition, which is worse than a missed refusal because it
    /// **invents** a flag the caller did not pass.
    ///
    /// An x86_64 `O_DIRECTORY` read with the aarch64 table is `O_DIRECT`, and
    /// an x86_64 `O_DIRECT` is `O_DIRECTORY` — so a plain file open acquires a
    /// "must be a directory" requirement it never asked for. Both directions
    /// are real flags, which is why nothing rejects either one.
    #[test]
    fn o_directory_and_o_direct_are_each_other() {
        use akuma_syscalls_linux::flags::open as linux;
        assert_eq!(open_flags::x86_64::O_DIRECTORY, open_flags::aarch64::O_DIRECT);
        assert_eq!(open_flags::x86_64::O_DIRECT, linux::O_DIRECTORY);
        assert_eq!(
            open_flags::x86_64_to_aarch64(open_flags::x86_64::O_DIRECTORY),
            linux::O_DIRECTORY
        );
    }

    /// The bits a spot-check would look at, which is why the permutation hides.
    #[test]
    fn the_common_bits_really_are_common() {
        use akuma_syscalls_linux::flags::open as linux;
        for f in [
            linux::O_CREAT,
            linux::O_EXCL,
            linux::O_NOCTTY,
            linux::O_TRUNC,
            linux::O_APPEND,
            linux::O_NONBLOCK,
            linux::O_CLOEXEC,
            linux::O_PATH,
            linux::O_ACCMODE,
        ] {
            assert_eq!(open_flags::x86_64_to_aarch64(f), f, "0o{f:o} should not move");
        }
    }

    /// The fields an x86_64 `ls -l` and `apk` read must land where the kernel's
    /// old hand-rolled `encode_stat` wrote them, and the converter must carry
    /// each one across the width change on `st_nlink`.
    #[test]
    fn stat_x86_64_layout_and_conversion() {
        use akuma_syscalls_linux::Stat as G;
        let g = G {
            st_dev: 0,
            st_ino: 42,
            st_mode: 0o100_644,
            st_nlink: 3,
            st_size: 123_456,
            st_blksize: 4096,
            st_blocks: 241,
            st_atime: 111,
            st_mtime: 222,
            st_ctime: 333,
            st_rdev: 0,
            ..Default::default()
        };
        let x = stat::to_x86_64(&g);
        assert_eq!(x.st_ino, 42);
        assert_eq!(x.st_nlink, 3);
        assert_eq!(core::mem::size_of_val(&x.st_nlink), 8);
        assert_eq!(x.st_mode, 0o100_644);
        assert_eq!(x.st_size, 123_456);
        assert_eq!(x.st_blocks, 241);
        assert_eq!(x.st_mtime, 222);
        // Offset *and* width on the field a 64-bit `ls` reads for the size.
        assert_eq!(core::mem::offset_of!(stat::X8664, st_size), 48);
        assert_eq!(core::mem::size_of_val(&x.st_size), 8);
    }
}
