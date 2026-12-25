//! Which syscalls a signal may interrupt, and which an `SA_RESTART` handler restarts.
//!
//! Two questions, both keyed on the asm-generic number (an amd64 kernel asks with the number its
//! call folds to) and, for `fcntl` and `futex`, the operation in the second argument:
//!
//! - [`interruptible_at_entry`]: may a syscall answer `EINTR` *before it runs*, because a signal
//!   was posted to the thread between its last return to user mode and this entry? Only a call
//!   that waits. Everything else runs: Linux never fails `close`, `fstat` or `mmap` with `EINTR`,
//!   and callers do not retry them (`docs/archive/SIGNAL_RESTART_AND_ENTRY_EINTR.md`).
//! - [`restarts_after_handler`]: when a call that ended in `EINTR` is about to enter a handler,
//!   is it re-issued after the handler returns instead? Only when the handler has `SA_RESTART`
//!   and the call is on `signal(7)`'s restartable list ("Interruption of system calls and
//!   library functions by signal handlers"). The waits that list never restarts (`epoll_wait`,
//!   `poll`, `select`, `nanosleep`, `sigsuspend`, `sigtimedwait`, SysV IPC) answer `EINTR` either way.
//!
//! The source for both lists is that man page, not any kernel's code.

use akuma_syscalls_linux::nr;

/// `fcntl`'s blocking lock commands: `F_SETLKW` and `F_OFD_SETLKW`.
const F_SETLKW: u64 = 7;
const F_OFD_SETLKW: u64 = 38;

/// `futex` operations that wait: `FUTEX_WAIT`, `FUTEX_LOCK_PI`, `FUTEX_WAIT_BITSET`,
/// `FUTEX_WAIT_REQUEUE_PI`, `FUTEX_LOCK_PI2`. The command is the low seven bits (bit 7 is
/// `FUTEX_PRIVATE_FLAG`, bit 8 `FUTEX_CLOCK_REALTIME`).
const fn futex_waits(op: u64) -> bool {
    matches!(op & 0x7f, 0 | 6 | 9 | 11 | 13)
}

/// The calls `signal(7)` restarts after an `SA_RESTART` handler: I/O on slow devices (pipes,
/// terminals, sockets), opening a FIFO, the `wait` family, the socket calls, `flock` and the
/// blocking `fcntl` locks, `futex` waits and `getrandom`.
#[must_use]
const fn on_restart_list(nr: u64, arg1: u64) -> bool {
    match nr {
        nr::READ | nr::READV | nr::PREAD64 | nr::PREADV | nr::PREADV2 | nr::WRITE | nr::WRITEV
        | nr::PWRITE64 | nr::PWRITEV | nr::PWRITEV2 | nr::IOCTL | nr::OPENAT | nr::WAIT4 | nr::WAITID
        | nr::ACCEPT | nr::ACCEPT4 | nr::CONNECT | nr::RECVFROM | nr::RECVMSG | nr::SENDTO
        | nr::SENDMSG | nr::SENDMMSG | nr::FLOCK | nr::GETRANDOM => true,
        nr::FCNTL => arg1 == F_SETLKW || arg1 == F_OFD_SETLKW,
        nr::FUTEX => futex_waits(arg1),
        _ => false,
    }
}

/// May `nr` answer `EINTR` at entry when the thread's interrupt flag is up? See the module docs.
///
/// The read/write, socket, wait, lock and futex-wait calls that can block, plus the waits that are
/// never restarted. **Not** `rt_sigsuspend`/`rt_sigtimedwait` (they wait on the pending set
/// themselves, and an entry `EINTR` would return before the suspend mask is installed), not
/// `ioctl` and not `openat` (almost always on something that does not block), and not
/// `getrandom`.
#[must_use]
pub const fn interruptible_at_entry(nr: u64, arg1: u64) -> bool {
    match nr {
        nr::IOCTL | nr::OPENAT | nr::GETRANDOM => false,
        nr::EPOLL_PWAIT | nr::EPOLL_PWAIT2 | nr::PPOLL | nr::PSELECT6 | nr::NANOSLEEP
        | nr::CLOCK_NANOSLEEP | nr::MSGRCV | nr::MSGSND | nr::IO_GETEVENTS => true,
        _ => on_restart_list(nr, arg1),
    }
}

/// Is a call that ended in `EINTR` re-issued after the handler it is entering returns?
#[must_use]
pub const fn restarts_after_handler(nr: u64, arg1: u64, sa_restart: bool) -> bool {
    sa_restart && on_restart_list(nr, arg1)
}

/// `SA_RESTART`, the same bit on x86_64 and AArch64.
pub const SA_RESTART: u64 = 0x1000_0000;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_that_cannot_block_never_answer_eintr_at_entry() {
        for n in [
            nr::CLOSE, nr::FSTAT, nr::LSEEK, nr::MMAP, nr::MUNMAP, nr::BRK, nr::CLOCK_GETTIME,
            nr::GETPID, nr::DUP3, nr::PIPE2, nr::EPOLL_CTL, nr::GETDENTS64, nr::UMASK, nr::PRCTL,
            nr::SET_ROBUST_LIST, nr::MPROTECT, nr::MADVISE, nr::KILL, nr::RT_SIGPROCMASK,
            nr::RT_SIGSUSPEND, nr::RT_SIGTIMEDWAIT, nr::IOCTL, nr::OPENAT, nr::GETRANDOM,
        ] {
            assert!(!interruptible_at_entry(n, 0), "nr {n}");
        }
        // fcntl and futex: only the waiting operations.
        assert!(!interruptible_at_entry(nr::FCNTL, 3)); // F_GETFL
        assert!(interruptible_at_entry(nr::FCNTL, F_SETLKW));
        assert!(!interruptible_at_entry(nr::FUTEX, 1 | 128)); // FUTEX_WAKE_PRIVATE
        assert!(interruptible_at_entry(nr::FUTEX, 128)); // FUTEX_WAIT_PRIVATE
        assert!(interruptible_at_entry(nr::FUTEX, 9 | 256)); // WAIT_BITSET | CLOCK_REALTIME
    }

    #[test]
    fn waits_answer_eintr_at_entry() {
        for n in [
            nr::READ, nr::WRITE, nr::READV, nr::RECVFROM, nr::SENDMSG, nr::ACCEPT4, nr::CONNECT,
            nr::WAIT4, nr::WAITID, nr::FLOCK, nr::EPOLL_PWAIT, nr::PPOLL, nr::PSELECT6,
            nr::NANOSLEEP, nr::CLOCK_NANOSLEEP,
        ] {
            assert!(interruptible_at_entry(n, 0), "nr {n}");
        }
    }

    #[test]
    fn sa_restart_restarts_only_the_signal7_list() {
        for n in [nr::READ, nr::WRITE, nr::WAIT4, nr::ACCEPT4, nr::RECVMSG, nr::FLOCK, nr::OPENAT, nr::IOCTL] {
            assert!(restarts_after_handler(n, 0, true), "nr {n}");
            assert!(!restarts_after_handler(n, 0, false), "nr {n} without SA_RESTART");
        }
        assert!(restarts_after_handler(nr::FUTEX, 0, true));
        assert!(!restarts_after_handler(nr::FUTEX, 1, true), "FUTEX_WAKE does not wait");
        // signal(7): never restarted, whatever the handler's flags.
        for n in [
            nr::EPOLL_PWAIT, nr::PPOLL, nr::PSELECT6, nr::NANOSLEEP, nr::CLOCK_NANOSLEEP,
            nr::RT_SIGSUSPEND, nr::RT_SIGTIMEDWAIT, nr::MSGRCV, nr::IO_GETEVENTS,
        ] {
            assert!(!restarts_after_handler(n, 0, true), "nr {n}");
        }
    }
}
