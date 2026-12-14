//! The thread ids userspace sees, and the one place they are translated.
//!
//! Inside the kernel a thread is its **slot** (`threading::current_thread_id()`): every per-thread array is indexed
//! by it. Its `Process` also has a **pid** from the process counter, and a process's main thread's pid is the
//! process id. Which of the two a user tid is depends on the `linux-tid` feature:
//!
//! - **off** (the default): a user tid is the slot. `gettid()` never equals `getpid()`, even on the main thread.
//! - **on**: a user tid is the thread's own `Process::pid`, as on Linux. `getpid()` is the thread-group id
//!   (`read_current_pid`), so exactly the main thread has `gettid() == getpid()`. winit refuses to create an
//!   event loop off the main thread and tests that with raw syscalls, and SpiderMonkey picks its stack bounds on
//!   the same test: a tid that is the *group* id makes every thread look like the main one ("Over recursed" in
//!   Servo's script thread). `/proc/<pid>/task/` already lists threads by pid.
//!
//! Every syscall that hands a tid out (`gettid`, `set_tid_address`, `clone`'s return and its `*_SETTID` writes,
//! the PI-futex owner word) goes through [`current`] or [`of`], and every one that takes a tid in (`tkill`,
//! `tgkill`) goes through [`slot`]. A new tid-carrying syscall must too, or the two namespaces mix again.
//! `docs/reference/subsystems/syscalls/proc.md` § "TID vs PID".

use super::Pid;

/// Whether user tids are pids (the `linux-tid` feature).
pub const LINUX_TID: bool = cfg!(feature = "linux-tid");

/// The tid userspace sees for the calling thread. A thread with no process (a kernel thread) keeps its slot.
/// `current_pid` is the thread's own pid; `read_current_pid` is its group's, which is `getpid`.
pub fn current() -> u32 {
    if LINUX_TID && let Some(pid) = super::current_pid() {
        return pid;
    }
    crate::threading::current_thread_id() as u32
}

/// The tid userspace sees for the thread in slot `slot` whose `Process::pid` is `pid`.
pub fn of(slot: usize, pid: Pid) -> u32 {
    if LINUX_TID { pid } else { slot as u32 }
}

/// The slot a tid from userspace names, or `None` when no live thread has it.
pub fn slot(tid: u32) -> Option<usize> {
    if LINUX_TID { super::table::thread_for_pid(tid) } else { Some(tid as usize) }
}
