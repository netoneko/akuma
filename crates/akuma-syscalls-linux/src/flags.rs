//! The flag and bitfield tables: `O_*`, `AT_*`, `F_*`, `MAP_*`, `PROT_*`,
//! `MADV_*`, `MREMAP_*`, `EPOLL*` and `POLL*`.
//!
//! Every one of these was a function-local `const` in the syscall layer before
//! 2026-08-27 — 35 of them across `fs.rs`, `mem.rs`, `net.rs`, `poll.rs`,
//! `proc.rs` and `pidfd.rs`, several defined more than once and two of them
//! (`O_NONBLOCK`, `O_CLOEXEC`) at two different widths in two files.
//!
//! # The arm64 `O_*` values are not the asm-generic ones
//!
//! This is the trap in the whole file. aarch64 Linux keeps the **32-bit ARM**
//! fcntl values, not the asm-generic ones x86-64 and riscv use. The difference
//! that matters here is `O_DIRECTORY`: `0o40000` on arm/arm64, `0o200000`
//! elsewhere. musl, glibc and Go all pass the arm64 encoding on this target, so
//! that is what these constants are — see [`open::O_TMPFILE`], whose value is
//! `__O_TMPFILE | O_DIRECTORY` and therefore inherits the same split.

/// `openat(2)` flags, arm64 encoding.
///
/// The canonical home for these. `akuma_exec::process::open_flags` re-exports
/// this module rather than declaring its own copy — it used to hold the
/// definition, which put the file-open ABI inside the process/exec crate and
/// left `src/syscall/fs.rs` and `src/syscall/pidfd.rs` redeclaring the two bits
/// it was missing.
pub mod open {
    pub const O_RDONLY: u32 = 0;
    pub const O_WRONLY: u32 = 1;
    pub const O_RDWR: u32 = 2;
    /// The low two bits, which are an enum rather than flags.
    pub const O_ACCMODE: u32 = 3;
    pub const O_CREAT: u32 = 0o100;
    pub const O_EXCL: u32 = 0o200;
    pub const O_NOCTTY: u32 = 0o400;
    pub const O_TRUNC: u32 = 0o1000;
    pub const O_APPEND: u32 = 0o2000;
    pub const O_NONBLOCK: u32 = 0o4000;
    /// **arm64 value.** `0o200000` on x86-64 — see the module docs.
    pub const O_DIRECTORY: u32 = 0o40000;
    pub const O_NOFOLLOW: u32 = 0o100000;
    pub const O_CLOEXEC: u32 = 0o2000000;
    pub const O_PATH: u32 = 0o10000000;
    /// `__O_TMPFILE | O_DIRECTORY`, in the **arm64** encoding.
    ///
    /// arm64 keeps the 32-bit ARM fcntl values (`O_DIRECTORY = 0o40000`),
    /// *not* the asm-generic ones x86/riscv use (`0o200000`); this is what
    /// musl, glibc and Go all pass on this target. The kernel does not
    /// implement tmpfiles;
    /// `sys_openat` rejects the flag so portable callers (apk-tools 3's atomic
    /// writes) take their `.tmp` + `renameat` fallback instead of writing into
    /// a directory fd.
    pub const O_TMPFILE: u32 = 0o20040000;

    /// Whether a descriptor opened with `flags` may be read.
    ///
    /// Access mode `O_RDONLY` or `O_RDWR`, and not `O_PATH`. Linux answers
    /// `read`/`pread` on any other descriptor with `EBADF`; mode 3 (neither
    /// read nor write) is not readable either.
    #[must_use]
    pub const fn may_read(flags: u32) -> bool {
        flags & O_PATH == 0 && matches!(flags & O_ACCMODE, O_RDONLY | O_RDWR)
    }

    /// Whether a descriptor opened with `flags` may be written.
    ///
    /// Access mode `O_WRONLY` or `O_RDWR`, and not `O_PATH`. Otherwise
    /// `write`/`pwrite` is `EBADF`, as on Linux.
    #[must_use]
    pub const fn may_write(flags: u32) -> bool {
        flags & O_PATH == 0 && matches!(flags & O_ACCMODE, O_WRONLY | O_RDWR)
    }
}

/// `*at(2)` `flags` bits and the `AT_FDCWD` sentinel.
pub mod at {
    /// `AT_FDCWD` as the raw `i32` a `dirfd` argument carries.
    pub const AT_FDCWD: i32 = -100;
    pub const AT_SYMLINK_NOFOLLOW: u32 = 0x100;
    pub const AT_REMOVEDIR: u32 = 0x200;
    pub const AT_SYMLINK_FOLLOW: u32 = 0x400;
    pub const AT_NO_AUTOMOUNT: u32 = 0x800;
    pub const AT_EMPTY_PATH: u32 = 0x1000;
}

/// `utimensat(2)` sentinel values for `timespec.tv_nsec`.
///
/// They occupy the `tv_nsec` field, not a flags word, which is why they are
/// `i64`: `Timespec::tv_nsec` is signed on this ABI. Both are just under
/// `1 << 30`, so they can never collide with a real nanosecond value (< 1e9).
pub mod utimensat {
    /// Set this timestamp to the current time, ignoring `tv_sec`.
    pub const UTIME_NOW: i64 = (1 << 30) - 1;
    /// Leave this timestamp unchanged, ignoring `tv_sec`.
    pub const UTIME_OMIT: i64 = (1 << 30) - 2;
}

/// `fcntl(2)` commands.
pub mod fcntl {
    pub const F_DUPFD: u32 = 0;
    pub const F_GETFD: u32 = 1;
    pub const F_SETFD: u32 = 2;
    pub const F_GETFL: u32 = 3;
    pub const F_SETFL: u32 = 4;
    pub const F_GETLK: u32 = 5;
    pub const F_SETLK: u32 = 6;
    pub const F_SETLKW: u32 = 7;
    pub const F_SETOWN: u32 = 8;
    pub const F_GETOWN: u32 = 9;
    pub const F_DUPFD_CLOEXEC: u32 = 1030;
    /// Set a pipe's capacity (`arg` bytes); returns the capacity granted. The same number on x86_64.
    pub const F_SETPIPE_SZ: u32 = 1031;
    /// Read a pipe's capacity in bytes.
    pub const F_GETPIPE_SZ: u32 = 1032;
    /// The smallest pipe `F_SETPIPE_SZ` grants: one page. A smaller request is rounded up to it.
    pub const PIPE_MIN_SIZE: usize = 4096;
    /// The largest pipe `F_SETPIPE_SZ` grants, the default `/proc/sys/fs/pipe-max-size` (1 MiB).
    /// Unlike Linux, uid 0 gets no more: a pipe's buffer is kernel heap.
    pub const PIPE_MAX_SIZE: usize = 1024 * 1024;

    /// What `F_SETPIPE_SZ` grants for `arg`, or `None` for `EPERM`.
    ///
    /// `arg` (an `int`) is rounded up to whole pages, at least one; past [`PIPE_MAX_SIZE`] (a
    /// negative `int` included) is `EPERM`, per fcntl(2). `fcntl` returns the granted size, so a
    /// caller learns the rounding.
    #[must_use]
    pub const fn pipe_size(arg: u64) -> Option<usize> {
        let want = arg as u32 as usize;
        if want > PIPE_MAX_SIZE {
            return None;
        }
        let pages = want.div_ceil(PIPE_MIN_SIZE);
        Some(if pages == 0 { PIPE_MIN_SIZE } else { pages * PIPE_MIN_SIZE })
    }
    /// Add file seals (`arg` is a set of [`seal`] bits). Only a sealable memfd has any.
    pub const F_ADD_SEALS: u32 = 1033;
    /// Read the file's seals.
    pub const F_GET_SEALS: u32 = 1034;
    /// The one `F_SETFD` bit that exists.
    pub const FD_CLOEXEC: u32 = 1;

    /// File seal bits (`F_ADD_SEALS`/`F_GET_SEALS`).
    pub mod seal {
        /// No further seal may be added.
        pub const F_SEAL_SEAL: u32 = 0x01;
        /// The file may not shrink.
        pub const F_SEAL_SHRINK: u32 = 0x02;
        /// The file may not grow.
        pub const F_SEAL_GROW: u32 = 0x04;
        /// The contents may not be written (nor mapped shared-writable).
        pub const F_SEAL_WRITE: u32 = 0x08;
        /// Like `F_SEAL_WRITE`, except that writable mappings made before it stay writable.
        pub const F_SEAL_FUTURE_WRITE: u32 = 0x10;
        /// The mode's execute bits may not change.
        pub const F_SEAL_EXEC: u32 = 0x20;
        /// Every seal bit Linux defines.
        pub const ALL: u32 = F_SEAL_SEAL | F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_WRITE | F_SEAL_FUTURE_WRITE | F_SEAL_EXEC;
    }

    /// `struct flock::l_type` values (`F_RDLCK`, `F_WRLCK`, `F_UNLCK`).
    pub const F_RDLCK: i16 = 0;
    pub const F_WRLCK: i16 = 1;
    pub const F_UNLCK: i16 = 2;

    /// What `fcntl(F_GETFL)` reports for a regular file opened with `open_flags`.
    ///
    /// The access mode and `O_APPEND` it was opened with, plus `O_NONBLOCK` if
    /// `F_SETFL` has set it since. Every other `open(2)` flag (`O_CREAT`,
    /// `O_EXCL`, `O_TRUNC`, ...) acts once at open time and is not part of the
    /// file status flags.
    ///
    /// The access mode matters to callers: GNU `ar` (BFD's `bfd_fdopen`) asks
    /// `F_GETFL` about the `mkstemp` fd it is about to write and fails with
    /// "invalid operation" if it reads back `O_RDONLY`. This used to return
    /// `O_NONBLOCK` or `0`, i.e. every fd claimed to be read-only.
    #[must_use]
    pub const fn getfl_status(open_flags: u32, nonblock: bool) -> u32 {
        use super::open::{O_ACCMODE, O_APPEND, O_NONBLOCK};
        (open_flags & (O_ACCMODE | O_APPEND)) | if nonblock { O_NONBLOCK } else { 0 }
    }
}

/// `memfd_create(2)` `flags`.
pub mod memfd {
    pub const MFD_CLOEXEC: u32 = 0x01;
    /// The memfd accepts seals; without it the memfd starts sealed with `F_SEAL_SEAL`.
    pub const MFD_ALLOW_SEALING: u32 = 0x02;
    pub const MFD_HUGETLB: u32 = 0x04;
    /// Not executable, sealed so (`F_SEAL_EXEC`); implies `MFD_ALLOW_SEALING`.
    pub const MFD_NOEXEC_SEAL: u32 = 0x08;
    pub const MFD_EXEC: u32 = 0x10;
}

/// `fallocate(2)` `mode` bits this kernel reads.
pub mod falloc {
    pub const FALLOC_FL_KEEP_SIZE: i32 = 0x01;
    pub const FALLOC_FL_PUNCH_HOLE: i32 = 0x02;
}

/// `mmap(2)` `flags`. Values match Linux aarch64.
pub mod map {
    pub const MAP_SHARED: u32 = 0x01;
    pub const MAP_PRIVATE: u32 = 0x02;
    pub const MAP_FIXED: u32 = 0x10;
    pub const MAP_ANONYMOUS: u32 = 0x20;
    pub const MAP_NORESERVE: u32 = 0x4000;
    pub const MAP_POPULATE: u32 = 0x8000;
    /// Hint-only on Linux; ignored here.
    pub const MAP_STACK: u32 = 0x20000;
    pub const MAP_FIXED_NOREPLACE: u32 = 0x100000;
}

/// `mmap(2)`/`mprotect(2)` `prot`.
pub mod prot {
    pub const PROT_NONE: u32 = 0;
    pub const PROT_READ: u32 = 0x1;
    pub const PROT_WRITE: u32 = 0x2;
    pub const PROT_EXEC: u32 = 0x4;
}

/// `mremap(2)` `flags`.
pub mod mremap {
    pub const MREMAP_MAYMOVE: u32 = 1;
    pub const MREMAP_FIXED: u32 = 2;
}

/// `madvise(2)` `advice`. Only the three this kernel acts on are named; the
/// rest are accepted as no-ops by the syscall, not by this table.
pub mod madvise {
    pub const MADV_NORMAL: i32 = 0;
    pub const MADV_WILLNEED: i32 = 3;
    pub const MADV_DONTNEED: i32 = 4;
    pub const MADV_FREE: i32 = 8;
}

/// `poll(2)` / `ppoll(2)` event bits, as they appear in `pollfd.events`.
pub mod poll {
    pub const POLLIN: i16 = 0x001;
    pub const POLLPRI: i16 = 0x002;
    pub const POLLOUT: i16 = 0x004;
    pub const POLLERR: i16 = 0x008;
    pub const POLLHUP: i16 = 0x010;
    pub const POLLNVAL: i16 = 0x020;
    pub const POLLRDHUP: i16 = 0x2000;
}

/// `epoll` event bits, `epoll_ctl` operations, and `epoll_create1` flags.
pub mod epoll {
    pub const EPOLLIN: u32 = 0x001;
    pub const EPOLLPRI: u32 = 0x002;
    pub const EPOLLOUT: u32 = 0x004;
    pub const EPOLLERR: u32 = 0x008;
    pub const EPOLLHUP: u32 = 0x010;
    pub const EPOLLRDHUP: u32 = 0x2000;
    pub const EPOLLONESHOT: u32 = 1 << 30;
    pub const EPOLLET: u32 = 1 << 31;

    /// The bits this kernel actually reports back.
    ///
    /// `EPOLLET`/`EPOLLONESHOT` are *registration* bits, not readiness bits,
    /// which is why they are excluded: masking a returned `revents` with this
    /// must never let one through.
    pub const EPOLL_EVENT_MASK: u32 = EPOLLIN | EPOLLOUT | EPOLLERR | EPOLLHUP | EPOLLRDHUP;

    pub const EPOLL_CTL_ADD: i32 = 1;
    pub const EPOLL_CTL_DEL: i32 = 2;
    pub const EPOLL_CTL_MOD: i32 = 3;

    /// `EPOLL_CLOEXEC` — the same bit as `O_CLOEXEC`, which is the whole
    /// definition of it in Linux.
    pub const EPOLL_CLOEXEC: u32 = 0o2000000;
}

/// `futex(2)` operations and bitfields — `<linux/futex.h>`.
///
/// These were function-local `const`s inside `sys_futex` until 2026-08-29, one
/// of the last such blocks left after the flag sweep above. They move here for
/// the same reason as the rest, plus one specific to this family: the futex
/// *logic* now lives in `akuma-syscalls-sync`, a crate that cannot see the bin
/// crate's privates, so leaving the opcodes in `src/syscall/sync.rs` would have
/// meant a second copy — the exact duplication this crate exists to end.
///
/// The two flag bits are ORed into the `op` argument and must be masked off
/// before the command is matched; [`cmd_of`] and [`is_private`] are the two
/// halves of that split, spelled once here so no caller re-derives them.
pub mod futex {
    pub const FUTEX_WAIT: i32 = 0;
    pub const FUTEX_WAKE: i32 = 1;
    /// Removed from Linux in 2.6.26 and unimplemented here — kept named so a
    /// `2` in a log is identifiable rather than mysterious.
    pub const FUTEX_FD: i32 = 2;
    pub const FUTEX_REQUEUE: i32 = 3;
    pub const FUTEX_CMP_REQUEUE: i32 = 4;
    pub const FUTEX_WAKE_OP: i32 = 5;
    pub const FUTEX_LOCK_PI: i32 = 6;
    pub const FUTEX_UNLOCK_PI: i32 = 7;
    pub const FUTEX_TRYLOCK_PI: i32 = 8;
    pub const FUTEX_WAIT_BITSET: i32 = 9;
    pub const FUTEX_WAKE_BITSET: i32 = 10;
    pub const FUTEX_WAIT_REQUEUE_PI: i32 = 11;
    pub const FUTEX_CMP_REQUEUE_PI: i32 = 12;
    /// `FUTEX_LOCK_PI` whose timeout is `CLOCK_MONOTONIC` unless
    /// `FUTEX_CLOCK_REALTIME` is set (Linux 5.14).
    pub const FUTEX_LOCK_PI2: i32 = 13;

    /// Scopes the futex to one address space.
    ///
    /// **Not** the same question as which key namespace Akuma uses — see
    /// `akuma_syscalls_sync::key`, which documents why Linux keys anonymous
    /// memory by address space whether or not this bit is set.
    pub const FUTEX_PRIVATE_FLAG: i32 = 128;
    /// Selects `CLOCK_REALTIME` for the timeout of `FUTEX_WAIT_BITSET`
    /// (and `FUTEX_WAIT_REQUEUE_PI`). Ignored for plain `FUTEX_WAIT`, whose
    /// timeout is relative and therefore clock-agnostic.
    pub const FUTEX_CLOCK_REALTIME: i32 = 256;

    /// The bitset a plain `FUTEX_WAIT`/`FUTEX_WAKE` behaves as, i.e. "any".
    pub const FUTEX_BITSET_MATCH_ANY: u32 = 0xFFFF_FFFF;

    /// The command, with both flag bits removed.
    #[must_use]
    pub const fn cmd_of(op: i32) -> i32 {
        op & !(FUTEX_PRIVATE_FLAG | FUTEX_CLOCK_REALTIME)
    }

    /// Whether `op` carries [`FUTEX_PRIVATE_FLAG`].
    #[must_use]
    pub const fn is_private(op: i32) -> bool {
        (op & FUTEX_PRIVATE_FLAG) != 0
    }

    /// Whether `op` carries [`FUTEX_CLOCK_REALTIME`].
    #[must_use]
    pub const fn is_realtime(op: i32) -> bool {
        (op & FUTEX_CLOCK_REALTIME) != 0
    }

    /// `FUTEX_WAKE_OP`'s `val3` encoding:
    /// `{ shift[31], op[30:28], cmp[27:24], oparg[23:12], cmparg[11:0] }`.
    pub mod wake_op {
        pub const FUTEX_OP_SET: u32 = 0;
        pub const FUTEX_OP_ADD: u32 = 1;
        pub const FUTEX_OP_OR: u32 = 2;
        pub const FUTEX_OP_ANDN: u32 = 3;
        pub const FUTEX_OP_XOR: u32 = 4;
        /// ORed into the op nibble: `oparg` is used as `1 << oparg`.
        pub const FUTEX_OP_OPARG_SHIFT: u32 = 8;

        pub const FUTEX_OP_CMP_EQ: u32 = 0;
        pub const FUTEX_OP_CMP_NE: u32 = 1;
        pub const FUTEX_OP_CMP_LT: u32 = 2;
        pub const FUTEX_OP_CMP_LE: u32 = 3;
        pub const FUTEX_OP_CMP_GT: u32 = 4;
        pub const FUTEX_OP_CMP_GE: u32 = 5;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one value in this file that is a target-specific trap. If somebody
    /// "corrects" `O_DIRECTORY` to the asm-generic `0o200000`, `O_TMPFILE`
    /// stops matching what musl sends and `sys_openat` stops rejecting it — so
    /// apk-tools 3 writes into a directory fd instead of taking its fallback.
    #[test]
    fn o_directory_is_the_arm64_value_and_o_tmpfile_contains_it() {
        assert_eq!(open::O_DIRECTORY, 0o40000);
        assert_ne!(open::O_DIRECTORY, 0o200000, "that is the x86-64/riscv value");
        assert_eq!(open::O_TMPFILE & open::O_DIRECTORY, open::O_DIRECTORY);
        assert_eq!(open::O_TMPFILE, 0o20000000 | open::O_DIRECTORY);
    }

    /// `O_CLOEXEC` and `EPOLL_CLOEXEC` are the same bit — `epoll_create1` reuses
    /// it verbatim. Two spellings of one value is fine; two *different* values
    /// would mean `epoll_create1(EPOLL_CLOEXEC)` silently produced an
    /// inheritable fd.
    #[test]
    fn epoll_cloexec_is_o_cloexec() {
        assert_eq!(epoll::EPOLL_CLOEXEC, open::O_CLOEXEC);
    }

    /// `O_NONBLOCK` is `0o4000` = `0x800`. Both spellings appeared in the tree
    /// (`0o4000` nowhere, `0x800` in `fs.rs`, `pidfd.rs` and as a bare literal
    /// in `sys_openat`'s pipe branch); this pins them as one number.
    #[test]
    fn o_nonblock_is_0x800() {
        assert_eq!(open::O_NONBLOCK, 0x800);
    }

    /// `F_SETPIPE_SZ` rounds up to whole pages, grants at least one, and refuses past 1 MiB,
    /// including a negative `int` arriving sign-extended in the 64-bit register.
    #[test]
    fn pipe_size_rounds_to_pages_and_caps_at_one_mib() {
        use fcntl::{PIPE_MAX_SIZE, pipe_size};
        assert_eq!(pipe_size(0), Some(4096));
        assert_eq!(pipe_size(1), Some(4096));
        assert_eq!(pipe_size(4096), Some(4096));
        assert_eq!(pipe_size(16 * 1024), Some(16 * 1024));
        assert_eq!(pipe_size(16 * 1024 + 1), Some(20 * 1024));
        assert_eq!(pipe_size(PIPE_MAX_SIZE as u64), Some(PIPE_MAX_SIZE));
        assert_eq!(pipe_size(PIPE_MAX_SIZE as u64 + 1), None);
        assert_eq!(pipe_size((-1i64) as u64), None);
        assert_eq!(pipe_size(1 << 32 | 8192), Some(8192), "only the low 32 bits are the int");
    }

    /// `F_GETFL` reports the access mode and `O_APPEND`, and nothing that only
    /// acts at open time; `O_NONBLOCK` comes from the descriptor's own state.
    #[test]
    fn getfl_reports_access_mode_and_append_only() {
        use fcntl::getfl_status;
        assert_eq!(getfl_status(open::O_RDONLY, false), open::O_RDONLY);
        assert_eq!(getfl_status(open::O_WRONLY, false), open::O_WRONLY);
        assert_eq!(getfl_status(open::O_RDWR, false), open::O_RDWR);
        // `mkstemp`'s open: O_RDWR|O_CREAT|O_EXCL|O_CLOEXEC reads back O_RDWR.
        let mkstemp = open::O_RDWR | open::O_CREAT | open::O_EXCL | open::O_CLOEXEC;
        assert_eq!(getfl_status(mkstemp, false), open::O_RDWR);
        assert_eq!(
            getfl_status(open::O_WRONLY | open::O_APPEND | open::O_TRUNC, false),
            open::O_WRONLY | open::O_APPEND
        );
        assert_eq!(getfl_status(open::O_RDONLY, true), open::O_NONBLOCK);
        assert_eq!(getfl_status(open::O_RDWR, true), open::O_RDWR | open::O_NONBLOCK);
    }

    /// The access mode is an enum in the low two bits, not a flag set: nothing
    /// else in the table may collide with it.
    #[test]
    fn open_flags_clear_the_access_mode_bits() {
        for f in [
            open::O_CREAT, open::O_EXCL, open::O_NOCTTY, open::O_TRUNC,
            open::O_APPEND, open::O_NONBLOCK, open::O_DIRECTORY,
            open::O_NOFOLLOW, open::O_CLOEXEC, open::O_PATH,
        ] {
            assert_eq!(f & open::O_ACCMODE, 0, "flag {f:#o} collides with O_ACCMODE");
        }
        assert_eq!(open::O_RDWR & open::O_ACCMODE, open::O_RDWR);
    }

    /// The access mode decides read and write permission; the other open flags do not,
    /// except `O_PATH`, which grants neither.
    #[test]
    fn access_mode_grants_read_and_write() {
        use open::{may_read, may_write, O_CLOEXEC, O_CREAT, O_PATH, O_RDONLY, O_RDWR, O_WRONLY};
        assert!(may_read(O_RDONLY) && !may_write(O_RDONLY));
        assert!(!may_read(O_WRONLY) && may_write(O_WRONLY));
        assert!(may_read(O_RDWR) && may_write(O_RDWR));
        assert!(!may_read(3) && !may_write(3), "mode 3 is neither");
        assert!(may_write(O_WRONLY | O_CREAT | O_CLOEXEC) && !may_read(O_WRONLY | O_CREAT | O_CLOEXEC));
        assert!(!may_read(O_PATH) && !may_write(O_PATH | O_RDWR));
    }

    /// No two `mmap` flags may share a bit, and none may be zero — a zero flag
    /// is silently always-set under `flags & F != 0`.
    #[test]
    fn map_flags_are_distinct_nonzero_bits() {
        let all = [
            map::MAP_SHARED, map::MAP_PRIVATE, map::MAP_FIXED, map::MAP_ANONYMOUS,
            map::MAP_NORESERVE, map::MAP_POPULATE, map::MAP_STACK,
            map::MAP_FIXED_NOREPLACE,
        ];
        let mut seen = 0u32;
        for f in all {
            assert_ne!(f, 0);
            assert_eq!(f.count_ones(), 1, "{f:#x} is not a single bit");
            assert_eq!(seen & f, 0, "{f:#x} collides with an earlier MAP_ flag");
            seen |= f;
        }
    }

    /// `PROT_NONE` is genuinely zero, so `prot & PROT_NONE != 0` is always
    /// false — it must be tested with `prot == PROT_NONE`. Stated as a test
    /// because it is the one member of the `prot` table that does not behave
    /// like the others.
    #[test]
    fn prot_none_is_zero_and_the_rest_are_distinct_bits() {
        assert_eq!(prot::PROT_NONE, 0);
        assert_eq!(prot::PROT_READ | prot::PROT_WRITE | prot::PROT_EXEC, 0x7);
    }

    /// `EPOLL_EVENT_MASK` must not admit the registration-only bits.
    #[test]
    fn epoll_event_mask_excludes_registration_bits() {
        assert_eq!(epoll::EPOLL_EVENT_MASK & epoll::EPOLLET, 0);
        assert_eq!(epoll::EPOLL_EVENT_MASK & epoll::EPOLLONESHOT, 0);
        assert_eq!(epoll::EPOLL_EVENT_MASK, 0x201D);
    }

    /// `poll` and `epoll` agree on the low five bits — that is what lets
    /// `sys_ppoll` and `sys_epoll_pwait` share a readiness source.
    #[test]
    fn poll_and_epoll_share_the_low_bits() {
        assert_eq!(u32::from(poll::POLLIN.cast_unsigned()), epoll::EPOLLIN);
        assert_eq!(u32::from(poll::POLLOUT.cast_unsigned()), epoll::EPOLLOUT);
        assert_eq!(u32::from(poll::POLLERR.cast_unsigned()), epoll::EPOLLERR);
        assert_eq!(u32::from(poll::POLLHUP.cast_unsigned()), epoll::EPOLLHUP);
        assert_eq!(u32::from(poll::POLLRDHUP.cast_unsigned()), epoll::EPOLLRDHUP);
    }

    /// The `AT_*` bits are a flag set on top of `AT_FDCWD`, which is a
    /// *sentinel fd*, not a flag — it lives in a different argument.
    #[test]
    fn at_flags_are_distinct_bits_and_fdcwd_is_not_one() {
        assert_eq!(at::AT_FDCWD, -100);
        // `<sys/stat.h>`: both sentinels sit just under 1<<30, above every legal
        // nanosecond value, which is what makes them unambiguous in `tv_nsec`.
        assert_eq!(utimensat::UTIME_NOW, 0x3fff_ffff);
        assert_eq!(utimensat::UTIME_OMIT, 0x3fff_fffe);
        assert!(utimensat::UTIME_OMIT > 999_999_999);
        let all = [
            at::AT_SYMLINK_NOFOLLOW, at::AT_REMOVEDIR, at::AT_SYMLINK_FOLLOW,
            at::AT_NO_AUTOMOUNT, at::AT_EMPTY_PATH,
        ];
        let mut seen = 0u32;
        for f in all {
            assert_eq!(f.count_ones(), 1);
            assert_eq!(seen & f, 0);
            seen |= f;
        }
    }
}

/// `openat2(2)`: `struct open_how` and the `RESOLVE_*` flags.
pub mod openat2 {
    /// `struct open_how`, the `openat2(2)` argument block.
    ///
    /// Versioned by its size, like `clone_args`: a caller passes `sizeof` from its own headers, the kernel reads the
    /// fields it knows and requires every byte beyond them to be zero (`E2BIG` otherwise).
    #[repr(C)]
    #[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
    pub struct OpenHow {
        /// The `open(2)` flag word, widened to 64 bits; a set upper half is `EINVAL`.
        pub flags: u64,
        pub mode: u64,
        pub resolve: u64,
    }
    akuma_pod::pod!(OpenHow { flags: u64, mode: u64, resolve: u64 });

    /// `OPEN_HOW_SIZE_VER0`: the smallest `size` accepted.
    pub const OPEN_HOW_SIZE_VER0: usize = 24;
    /// The largest `size` read before refusing with `E2BIG` (Linux: one page).
    pub const OPEN_HOW_SIZE_MAX: usize = 4096;

    pub const RESOLVE_NO_XDEV: u64 = 0x01;
    pub const RESOLVE_NO_MAGICLINKS: u64 = 0x02;
    pub const RESOLVE_NO_SYMLINKS: u64 = 0x04;
    pub const RESOLVE_BENEATH: u64 = 0x08;
    pub const RESOLVE_IN_ROOT: u64 = 0x10;
    pub const RESOLVE_CACHED: u64 = 0x20;
    /// Every flag Linux defines; any other bit is `EINVAL`.
    pub const RESOLVE_ALL: u64 = 0x3f;

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn open_how_is_three_words() {
            assert_eq!(core::mem::size_of::<OpenHow>(), OPEN_HOW_SIZE_VER0);
            assert_eq!(core::mem::offset_of!(OpenHow, flags), 0);
            assert_eq!(core::mem::offset_of!(OpenHow, mode), 8);
            assert_eq!(core::mem::offset_of!(OpenHow, resolve), 16);
        }
    }
}

/// `mount_setattr(2)`: `struct mount_attr` and the `MOUNT_ATTR_*` bits.
pub mod mount_attr {
    /// `struct mount_attr`, the `mount_setattr(2)` argument block.
    ///
    /// Versioned by size like `open_how`: unknown trailing bytes must be zero.
    #[repr(C)]
    #[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
    pub struct MountAttr {
        pub attr_set: u64,
        pub attr_clr: u64,
        pub propagation: u64,
        pub userns_fd: u64,
    }
    akuma_pod::pod!(MountAttr { attr_set: u64, attr_clr: u64, propagation: u64, userns_fd: u64 });

    /// `MOUNT_ATTR_SIZE_VER0`: the smallest `size` accepted.
    pub const MOUNT_ATTR_SIZE_VER0: usize = 32;

    pub const MOUNT_ATTR_RDONLY: u64 = 0x1;
    pub const MOUNT_ATTR_NOSUID: u64 = 0x2;
    pub const MOUNT_ATTR_NODEV: u64 = 0x4;
    pub const MOUNT_ATTR_NOEXEC: u64 = 0x8;
    /// The access-time field (`RELATIME` 0, `NOATIME` 0x10, `STRICTATIME` 0x20).
    pub const MOUNT_ATTR__ATIME: u64 = 0x70;
    pub const MOUNT_ATTR_NODIRATIME: u64 = 0x80;
    pub const MOUNT_ATTR_IDMAP: u64 = 0x10_0000;
    pub const MOUNT_ATTR_NOSYMFOLLOW: u64 = 0x20_0000;
    /// Every bit Linux defines; any other is `EINVAL`.
    pub const MOUNT_ATTR_ALL: u64 = MOUNT_ATTR_RDONLY
        | MOUNT_ATTR_NOSUID
        | MOUNT_ATTR_NODEV
        | MOUNT_ATTR_NOEXEC
        | MOUNT_ATTR__ATIME
        | MOUNT_ATTR_NODIRATIME
        | MOUNT_ATTR_IDMAP
        | MOUNT_ATTR_NOSYMFOLLOW;

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn mount_attr_is_four_words() {
            assert_eq!(core::mem::size_of::<MountAttr>(), MOUNT_ATTR_SIZE_VER0);
            assert_eq!(core::mem::offset_of!(MountAttr, propagation), 16);
        }
    }
}
