use super::*;
// Used only by the box syscalls, which are `akuma-native`'s: a platform kernel builds glue without it (and the workspace
// denies `unused_imports`).
#[cfg(feature = "akuma-native")]
use akuma_exec::process::box_access::{BoxId, CallerBox, SpawnBox};

// Maps child PID → the parent thread's generation-tagged WakeHandle for processes
// created with CLONE_VFORK. The parent blocks after fork until the child calls
// execve (success) or exits. Without this, both parent and child run the Go
// runtime concurrently in the same address space, causing memory corruption.
// A WakeHandle rather than a bare tid: the parent registers itself (live by
// definition), and if it is killed and its slot recycled before the child ever
// execs, the eventual vfork_complete wakes nobody instead of the new occupant.
static VFORK_WAITERS: Spinlock<BTreeMap<u32, akuma_exec::threading::WakeHandle>> =
    Spinlock::new(BTreeMap::new());

/// Mark the child channel as exited so `pidfd_can_read` and `find_exited_child`
/// return immediately, AND raise SIGCHLD on the parent.  Called from
/// `sys_exit` / `sys_exit_group` — before `return_to_kernel` runs — so the
/// parent's epoll + pidfd / wait4 path sees the exit without a 10ms polling
/// delay, and a parent parked in `sigsuspend` (busybox ash `wait`) is woken.
/// `set_exited` is idempotent; the second call from `return_to_kernel` is a
/// no-op for SIGCHLD purposes (the `has_exited` guard in `publish_child_exit`
/// suppresses the duplicate signal).
fn notify_child_channel_exited(pid: u32, code: i32) {
    akuma_exec::process::publish_child_exit(pid, code);
}

/// Public wrapper for crash paths in exceptions.rs that need to notify the
/// parent before `return_to_kernel` runs.  Idempotent — the second call from
/// `return_to_kernel::remove_channel` is harmless.
pub fn notify_child_channel_exited_pub(pid: u32, code: i32) {
    notify_child_channel_exited(pid, code);
}

/// Wake the vfork parent (if any) of the given child PID.
/// Called from do_execve (on successful image replacement), sys_exit_group/sys_exit,
/// and fault exit paths in exceptions.rs.
pub fn vfork_complete(child_pid: u32) {
    let parent = akuma_primitives::irq::with_irqs_disabled(|| {
        VFORK_WAITERS.lock().remove(&child_pid)
    });
    if let Some(handle) = parent {
        akuma_exec::threading::wake_by_handle(handle);
    }
}

/// Number of entries currently in VFORK_WAITERS.  Used only by kernel tests.
#[cfg(kernel_tests)]
pub fn vfork_waiters_len() -> usize {
    akuma_primitives::irq::with_irqs_disabled(|| VFORK_WAITERS.lock().len())
}

/// Kernel test helper: insert a fake pending vfork for `child_pid`, invoke
/// `vfork_complete`, and return whether the entry was cleanly removed.
#[cfg(kernel_tests)]
pub fn test_vfork_complete_mechanism(child_pid: u32) -> bool {
    akuma_primitives::irq::with_irqs_disabled(|| {
        VFORK_WAITERS.lock().insert(child_pid, akuma_exec::threading::current_wake_handle());
    });
    vfork_complete(child_pid);
    let still_present = akuma_primitives::irq::with_irqs_disabled(|| {
        VFORK_WAITERS.lock().contains_key(&child_pid)
    });
    !still_present
}

/// Kernel test helper: insert a fake vfork entry without invoking vfork_complete.
#[cfg(kernel_tests)]
pub fn vfork_waiters_insert_for_test(child_pid: u32) {
    VFORK_WAITERS.lock().insert(child_pid, akuma_exec::threading::current_wake_handle());
}

/// Kernel test helper: check whether a child PID is still in VFORK_WAITERS.
#[cfg(kernel_tests)]
pub fn vfork_waiters_contains_for_test(child_pid: u32) -> bool {
    VFORK_WAITERS.lock().contains_key(&child_pid)
}

/// Linux `wait*status`: normal exit is `(code & 0xff) << 8` (WIFEXITED / WEXITSTATUS).
/// Negative `code` is treated as stopped-by-signal: low 7 bits = signal number.
pub fn encode_wait_status(code: i32) -> u32 {
    akuma_syscalls_proc::exit::wait_status(code)
}

#[cfg(feature = "akuma-native")]
pub(super) fn sys_set_tpidr_el0(address: u64) -> u64 {
    akuma_cpu::sysreg::set_tpidr_el0(address);
    0
}

pub(super) fn sys_setpgid(pid: u32, pgid: u32) -> u64 {
    let target_pid = if pid == 0 {
        match akuma_exec::process::read_current_pid() { Some(p) => p, None => return ESRCH }
    } else {
        pid
    };

    let target_pgid = if pgid == 0 { target_pid } else { pgid };

    if let Some(old_pgid) = akuma_exec::process::with_process(target_pid, |p| {
        let old = p.pgid.get();
        p.pgid.set(target_pgid);
        old
    }) {
        if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
            akuma_primitives::safe_print!(128, "[syscall] setpgid(pid={}, pgid={}): old={}, new={}\n", target_pid, pgid, old_pgid, target_pgid);
        }
        0
    } else {
        // Linux: setpgid(2) returns ESRCH for a pid that is not a child of the
        // caller or the caller itself (no such process). ENOENT here was wrong
        // — userspace expects "no such process".
        ESRCH
    }
}

pub(super) fn sys_getpgid(pid: u32) -> u64 {
    let target_pid = if pid == 0 {
        match akuma_exec::process::read_current_pid() {
            Some(p) => p,
            // Caller has no registered process; matches Linux behavior of
            // returning ESRCH for an unknown pid rather than a bogus TID/PGID.
            None => return ESRCH,
        }
    } else {
        pid
    };

    if let Some(proc) = akuma_exec::process::lookup_process_shared(target_pid) {
        if akuma_config::SYSCALL_DEBUG_INFO_ENABLED && pid == 0 {
            akuma_primitives::safe_print!(128, "[syscall] getpgid(0) for PID {}: returning PGID {}\n", target_pid, proc.pgid.get());
        }
        u64::from(proc.pgid.get())
    } else {
        if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
            akuma_primitives::safe_print!(128, "[syscall] getpgid({}) not found: ESRCH\n", target_pid);
        }
        ESRCH
    }
}

pub(super) fn sys_setsid() -> u64 {
    if let Some(pid) = akuma_exec::process::with_current_process(|p| {
        p.pgid.set(p.pid);
        // A new session has no controlling terminal (`super::pty`).
        p.ctty.store(0, core::sync::atomic::Ordering::Relaxed);
        p.pid
    }) {
        u64::from(pid)
    } else {
        // Per setsid(2): EPERM if the calling process is already a process
        // group leader. Here the caller has no current process at all, so
        // ESRCH is the most accurate Linux-compatible code.
        ESRCH
    }
}

/// One `utsname` field. The Linux ABI is six of these, NUL-padded.
const UTS_FIELD_LEN: usize = akuma_syscalls_linux::uts::FIELD_LEN;
/// The whole `struct utsname`: 390 bytes, of which ~30 are ever non-zero. That
/// is the ABI's shape, not this kernel's — Linux's `new_utsname` is the same
/// size and copies the same 390 bytes.
const UTS_LEN: usize = UTS_FIELD_LEN * 6;

/// Write one NUL-padded field into a `utsname` image at compile time.
///
/// A `const fn` taking and returning the array rather than a `&mut` one,
/// because that is what `static` initialization can use. Hand-rolled byte loop
/// because `copy_from_slice` is not `const`.
const fn uts_field(mut buf: [u8; UTS_LEN], index: usize, value: &[u8]) -> [u8; UTS_LEN] {
    let start = index * UTS_FIELD_LEN;
    // Leave at least one byte for the terminator, exactly as the runtime
    // version did — a field that filled all 65 bytes would come back unterminated.
    let max = UTS_FIELD_LEN - 1;
    let len = if value.len() < max { value.len() } else { max };
    let mut i = 0;
    while i < len {
        buf[start + i] = value[i];
        i += 1;
    }
    buf
}

/// The answer `uname(2)` gives, built once at compile time and copied out
/// verbatim.
///
/// Every field is a compile-time constant — two literals, `CARGO_PKG_VERSION`,
/// and the `<git-sha>-<profile>` identity `build.rs` embeds — so there has
/// never been anything to compute per call. It used to be assembled anyway:
/// a 390-byte stack memset plus six `copy_from_slice`s on every `uname`, and
/// then a second 390-byte pass into userspace. That is ~780 bytes moved and a
/// 390-byte stack frame to deliver ~30 bytes of static text.
///
/// As a `static` it lives in `.rodata` and the syscall is one `copy_to_user`,
/// which is what Linux does (it copies straight out of `init_uts_ns.name`).
///
/// `release` is [`crate::version::UNAME_RELEASE`] (from [`crate::version::RELEASE`]) — **not** `env!("CARGO_PKG_VERSION")`,
/// which it was until 2026-09-11 and which expands to *this crate's* version, so
/// both kernels reported `0.1.0` (the glue crate) as the kernel release from the
/// moment `src/syscall/` became a crate. `version` carries the build
/// identity [`crate::version::BUILD_ID`] (the commit, e.g. `a1b2c3d4`, plus the
/// profile on a non-release build) — enough for `uname -a` to say which commit is running. See
/// docs/archive/UNAME.md. sysname/release/version/machine are build facts and
/// stay baked into `.rodata`; `nodename` and `domainname` are the two fields
/// userspace can write (`sethostname`/`setdomainname`, wired 2026-10-15), so
/// `sys_uname` overlays them from [`NODENAME`]/[`DOMAINNAME`] once set.
/// The `machine` field, derived from the architecture actually being compiled.
///
/// It was the literal `b"aarch64"` until 2026-09-07, which was true while this
/// crate had one consumer. C1 gives it a second: the amd64 kernel folds its own
/// `uname` arm into `handle_syscall` here, and a kernel reporting `aarch64` from
/// `uname -m` on an x86_64 machine is a wrong answer that nothing would refuse —
/// `busybox uname -a` prints it, build systems branch on it, and `./configure`
/// picks a target triple from it.
///
/// `if cfg!` rather than `#[cfg]` on two items deliberately: both arms are
/// type-checked in every build, so the one this target does not take cannot rot.
const UTS_MACHINE: &[u8] = if cfg!(target_arch = "aarch64") {
    b"aarch64"
} else if cfg!(target_arch = "x86_64") {
    b"x86_64"
} else {
    // A third architecture has no answer here yet. `unknown` is what Linux
    // itself writes when it has none, and is at least not a lie about which
    // machine this is.
    b"unknown"
};

static UTSNAME: [u8; UTS_LEN] = {
    let b = [0u8; UTS_LEN];
    let b = uts_field(b, 0, b"Akuma");
    let b = uts_field(b, 1, b"akuma");
    let b = uts_field(b, 2, crate::version::UNAME_RELEASE.as_bytes());
    let b = uts_field(b, 3, crate::version::BUILD_ID.as_bytes());
    let b = uts_field(b, 4, UTS_MACHINE);
    uts_field(b, 5, b"(none)")
};

/// `nodename` and `domainname` once `sethostname`/`setdomainname` has run.
/// `None` until then, so the common case stays one `copy_to_user` of the
/// `.rodata` image and an untouched box pays two uncontended lock reads. Fixed
/// 65-byte values: nothing here allocates.
static NODENAME: Spinlock<Option<akuma_syscalls_linux::uts::Field>> = Spinlock::new(None);
static DOMAINNAME: Spinlock<Option<akuma_syscalls_linux::uts::Field>> = Spinlock::new(None);

/// A kernel's own `uname` identity: `sysname`, the default `nodename`, `release`, `version`.
///
/// `machine` stays the compiled architecture's. Glue answers `Akuma` for a kernel that sets none - the AArch64 kernel and amd64 - and one that does gets its own
/// name back: Taoxichuan said `Linux`/`taoxichuan` until its `uname` arm moved here
/// (`74962ae5`), and then reported Akuma's. A field longer than 64 bytes is cut.
/// Fields are whole `utsname` fields, so a kernel can assemble one at run time with no
/// allocation ([`uts_join`]).
#[derive(Clone, Copy, Debug)]
pub struct UtsIdentity {
    pub sysname: akuma_syscalls_linux::uts::Field,
    pub nodename: akuma_syscalls_linux::uts::Field,
    pub release: akuma_syscalls_linux::uts::Field,
    pub version: akuma_syscalls_linux::uts::Field,
}

static IDENTITY: Spinlock<Option<UtsIdentity>> = Spinlock::new(None);

/// Register this kernel's [`UtsIdentity`] (once, at init). `sethostname` still overrides
/// the nodename afterwards.
pub fn set_uts_identity(id: UtsIdentity) {
    *IDENTITY.lock() = Some(id);
}

/// One `utsname` field from `parts` joined end to end, cut at 64 bytes (no allocation).
#[must_use]
pub fn uts_join(parts: &[&str]) -> akuma_syscalls_linux::uts::Field {
    let mut buf = [0u8; akuma_syscalls_linux::uts::NAME_MAX];
    let mut n = 0;
    for b in parts.iter().flat_map(|p| p.bytes()) {
        if n == buf.len() {
            break;
        }
        buf[n] = b;
        n += 1;
    }
    let mut f = akuma_syscalls_linux::uts::Field::empty();
    let _ = f.set(&buf[..n]);
    f
}

pub(super) fn sys_uname(buf: u64) -> u64 {
    if !validate_user_ptr(buf, UTS_LEN) { return EFAULT; }
    if copy_to_user(buf, &UTSNAME).is_err() {
        return EFAULT;
    }
    // A kernel's own identity over glue's defaults, field by field (whole 65-byte fields,
    // so a shorter name leaves no tail of the default).
    let id = *IDENTITY.lock();
    if let Some(id) = id {
        for (index, name) in [(0usize, id.sysname), (1, id.nodename), (2, id.release), (3, id.version)] {
            if copy_to_user(buf + (index * UTS_FIELD_LEN) as u64, name.as_bytes()).is_err() {
                return EFAULT;
            }
        }
    }
    // A box's own release (`SET_BOX_OPTION`), over the kernel's: decided under the registry lock, written after it.
    let (caller_box, _) = super::caller_box_and_pid();
    let release = match akuma_exec::process::box_uname_release(caller_box) {
        akuma_exec::process::UnameRelease::Inherit => None,
        akuma_exec::process::UnameRelease::Akuma => Some(crate::version::RELEASE),
        akuma_exec::process::UnameRelease::Linux => Some(crate::version::LINUX_COMPAT_RELEASE),
    };
    if let Some(release) = release
        && copy_to_user(buf + (2 * UTS_FIELD_LEN) as u64, uts_join(&[release]).as_bytes()).is_err()
    {
        return EFAULT;
    }
    // Overlay the two writable fields. Copied out under the lock and written
    // after it drops: `copy_to_user` can fault.
    for (index, cell) in [(1usize, &NODENAME), (5, &DOMAINNAME)] {
        let field = *cell.lock();
        if let Some(f) = field
            && copy_to_user(buf + (index * UTS_FIELD_LEN) as u64, f.as_bytes()).is_err()
        {
            return EFAULT;
        }
    }
    0
}

/// `sethostname(name, len)` / `setdomainname(name, len)` (`domain` selects).
///
/// The name is machine-wide, so only host root can set it. Check privilege,
/// then length, then copy the exact bytes supplied by the caller.
pub(super) fn sys_sethostname(name: u64, len: u64, domain: bool) -> u64 {
    if !akuma_exec::process::caller_is_host_root() {
        return EPERM;
    }
    if len > akuma_syscalls_linux::uts::NAME_MAX as u64 {
        return EINVAL;
    }
    let len = len as usize;
    let mut bytes = [0u8; akuma_syscalls_linux::uts::NAME_MAX];
    if len > 0 && (!validate_user_ptr(name, len) || copy_from_user(&mut bytes[..len], name).is_err()) {
        return EFAULT;
    }
    let cell = if domain { &DOMAINNAME } else { &NODENAME };
    let mut guard = cell.lock();
    let field = guard.get_or_insert(akuma_syscalls_linux::uts::Field::empty());
    match field.set(&bytes[..len]) {
        Ok(()) => 0,
        Err(akuma_syscalls_linux::uts::TooLong) => EINVAL,
    }
}

/// set_tid_address(2) — record the clear_child_tid futex address and return the
/// caller's **TID**.
///
/// Returning the PID here is not harmless bookkeeping: musl's `__init_tp` caches
/// this value in the initial thread's `pthread_self()->tid`, and every later
/// `raise`/`pthread_kill`/`abort` passes it to `tkill`, which indexes the
/// per-thread arrays by kernel thread slot. A PID sent a self-signal to whatever
/// unrelated thread happened to occupy that slot. Same namespace rule as
/// `clone_thread`'s CLONE_PARENT_SETTID write and `gettid()`.
pub(super) fn sys_set_tid_address(tidptr: u64) -> u64 {
    akuma_exec::process::with_current_process(|p| {
        p.clear_child_tid.store(tidptr, core::sync::atomic::Ordering::Relaxed);
    });
    u64::from(akuma_exec::process::user_tid::current())
}

pub(super) fn sys_set_robust_list(head: u64, len: usize) -> u64 {
    if len != 24 { return EINVAL; }
    if akuma_exec::process::with_current_process(|p| {
        p.robust_list_head.set(head);
        p.robust_list_len.set(len);
    }).is_some() {
        return 0;
    }
    ENOSYS
}

pub(super) fn sys_exit(code: i32) -> u64 {
    if let Some(proc) = akuma_exec::process::current_process_shared() {
        if akuma_config::FUTEX_DBG_ENABLED {
            akuma_primitives::tprint!(96, "[exit93] tid={} pid={} tgid={}\n",
                akuma_exec::threading::current_thread_id(), proc.pid, proc.tgid);
        }
        if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
            let elapsed_us = akuma_primitives::clock::uptime_us().saturating_sub(proc.start_time_us);
            let secs = elapsed_us / 1_000_000;
            let frac = (elapsed_us % 1_000_000) / 10_000;
            akuma_primitives::tprint!(128, "[exit] tid={} pid={} name={} code={} after {}.{:02}s\n",
                akuma_exec::threading::current_thread_id(), proc.pid, proc.image.lock().name, code, secs, frac);
        }
        let pid = proc.pid;
        let proc_tid = proc.thread_id.get();
        akuma_exec::process::with_current_process(|p| {
            p.exited.store(true, core::sync::atomic::Ordering::Relaxed);
            p.exit_code.store(code, core::sync::atomic::Ordering::Relaxed);
            p.state.store(akuma_exec::process::ProcessState::Zombie(code));
        });
        if akuma_config::PROC_SYSCALL_LOG_ENABLED {
            crate::log::mark_exited(pid);
        }
        // Close all fds NOW so the SharedFdTable is empty before the thread
        // terminates.  on_thread_cleanup → unregister_process → Box drop runs
        // in scheduler context; if close_all runs there, it can deadlock.
        //
        // CLONE_THREAD (pthread) siblings share the parent's Arc<FdTable>.
        // Calling close_all() here would drain the shared table and close
        // every pipe and socket visible to the entire thread group — observed
        // as git's sideband thread destroying all of fetch-pack's pipes on
        // exit, so git-index-pack never receives pack data.  On Linux,
        // sys_exit() for a non-leader thread must NOT close the shared FD
        // table; only sys_exit_group() (or the last thread) does that.
        if proc.tgid == proc.pid {
            // Writable MAP_SHARED file mappings get `munmap`'s treatment before
            // teardown: written back, and released from the shared table.
            super::mem::release_shared_write_mappings(proc);
            proc.fds.close_all();
        }
        // CLONE_CHILD_CLEARTID: write 0 to the TID address and wake any
        // pthread_join waiters.  This must happen here, while the user address
        // space is still active, because return_to_kernel is never reached from
        // the sys_exit path (the thread loops in yield_now instead of returning
        // through the normal EL0→EL1→EL0 trampoline).
        let tid_addr = proc.clear_child_tid.load(core::sync::atomic::Ordering::Relaxed);
        if tid_addr != 0 {
            let mapped = akuma_exec::mmu::is_current_user_page_mapped(tid_addr as usize);
            if akuma_config::FUTEX_DBG_ENABLED {
                akuma_primitives::tprint!(160, "[cct-exit] pid={} tgid={} tid_addr={:#x} mapped={} (sys_exit)\n",
                    pid, proc.tgid, tid_addr, mapped);
            }
            if mapped {
                // Through the folded user-copy API, not a raw store: a raw
                // `ptr::write` to a user VA has no fixup, so a page that went away
                // (or is mapped read-only) between the check above and the store
                // takes an unrecoverable EL1 fault. `Prefault::No` keeps the
                // Linux behaviour of never faulting a page in for this write —
                // `mapped` is what decides whether it happens at all.
                let _ = write_user_val_with(tid_addr, &0u32, Prefault::No);
            }
            crate::futex_wake(proc.tgid, tid_addr as usize, i32::MAX);
        }

        notify_child_channel_exited(pid, code);
        vfork_complete(pid);

        // Terminate the calling thread — exit() must never return to EL0.
        // Only do this if the calling thread IS the process's own thread.
        let tid = akuma_exec::threading::current_thread_id();
        if proc_tid == Some(tid) {
            if let Some(io_ch) = akuma_exec::process::get_channel(tid) {
                io_ch.set_exited(code);
            }
            // Do NOT unregister_process — leave as zombie for wait4.
            akuma_exec::threading::mark_thread_terminated(tid);
            drain_retired_before_parking();
            loop { akuma_exec::threading::yield_now(); }
        }
    }
    code as u64
}

/// Pressure-driven reclaim of RETIRED processes, from the terminal park of `sys_exit`
/// and `sys_exit_group`.
///
/// This is `process::reclaim`'s teardown drain site for the path userspace actually
/// takes. `return_to_kernel` has the same call, but a process that calls `exit_group`
/// (every musl `exit()`, i.e. nearly every clean exit) never gets there: it marks its
/// own thread terminated and parks in the `yield_now` loop below, so without this the
/// most common process exit in the system collected nothing.
///
/// Safe here for the same reasons as the `return_to_kernel` site: fds are already
/// closed, the thread group is torn down, the parent has been notified, no lifecycle
/// guard is held (neither exit path takes one), and the only lock we hold is the BKL —
/// which sits above every drop-path lock in the order, exactly like the `netpoll_maint`
/// collector's context. The calling process is still an ACTIVE zombie awaiting `wait4`,
/// not RETIRED, so this can never free the address space we are standing on.
#[inline]
fn drain_retired_before_parking() {
    akuma_exec::process::reclaim::drain_retired_if_requested();
}

/// Public wrapper for sys_exit_group, callable from exception handlers.
/// Used when a fatal signal (SIGSEGV) in a clone_thread needs to kill
/// the entire thread group.
pub fn sys_exit_group_pub(code: i32) -> ! {
    sys_exit_group(code);
    // sys_exit_group should not return for the calling thread, but if it does
    // (e.g., called from a kernel helper thread), fall through to return_to_kernel.
    akuma_exec::process::return_to_kernel(code);
}

/// Terminate the calling thread for a synchronous seccomp kill.
pub fn sys_exit_thread_pub(code: i32) -> ! {
    use akuma_exec::{process, threading};

    if let Some(proc) = process::current_process_shared()
        && proc.tgid == proc.pid
    {
        // The leader owns the address space. Remain in the kernel while
        // workers use it, then run normal group teardown once they have left.
        let tid = threading::current_thread_id();
        const SIGKILL_PENDING: u64 = 1 << 8;
        let mut survivors = process::live_group_threads(proc.tgid);
        let code = if survivors == 0 { code } else { 0 };
        while survivors != 0
            && threading::pending_signals_raw(tid) & SIGKILL_PENDING == 0
            && !proc.signal_actions.group_exiting()
        {
            threading::sleep_us(10_000);
            survivors = process::live_group_threads(proc.tgid);
        }
        let code = if threading::pending_signals_raw(tid) & SIGKILL_PENDING != 0 { -9 } else { code };
        sys_exit_group_pub(code)
    }
    sys_exit(code);
    akuma_exec::process::return_to_kernel(code);
}

pub(super) fn sys_exit_group(code: i32) -> u64 {
    if let Some(proc) = akuma_exec::process::current_process_shared() {
        // One teardown per group. A sibling already claimed it: that sibling's
        // `kill_thread_group` is (or will be) waiting for this thread to die, so
        // die here, the way a posted deferred kill ends a thread at its EL0
        // boundary. Running a second teardown would make the two wait on each
        // other for the full 2 s grace (`SharedSignalTable::claim_group_exit`).
        if !proc.signal_actions.claim_group_exit() {
            akuma_exec::threading::mark_thread_terminated(akuma_exec::threading::current_thread_id());
            loop {
                akuma_exec::threading::yield_now();
            }
        }
        if akuma_config::FUTEX_DBG_ENABLED {
            akuma_primitives::tprint!(96, "[exit94] tid={} pid={} tgid={}\n",
                akuma_exec::threading::current_thread_id(), proc.pid, proc.tgid);
        }
        if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
            let elapsed_us = akuma_primitives::clock::uptime_us().saturating_sub(proc.start_time_us);
            let secs = elapsed_us / 1_000_000;
            let frac = (elapsed_us % 1_000_000) / 10_000;
            akuma_primitives::tprint!(128, "[exit_group] pid={} name={} code={} after {}.{:02}s\n",
                proc.pid, proc.image.lock().name, code, secs, frac);
        }
        // Gated 2026-08-29. It was unconditional for the reason below, and that
        // reason has aged out: the J4 investigation is archived, while the line
        // fires once per process exit — 262 in a plain boot-suite run, thousands
        // in an in-VM build, at ~160 bytes and ~2.4 us/byte. Turn
        // `syscall-debug-info` on to get it back for a rerun of that hunt.
        //
        // Was: unconditional (not gated by SYSCALL_DEBUG_NET_ENABLED): correlates with
        // the `[syscall] execve(path=..., args=...)` line by pid to answer "did the
        // linker's own exit_group report success" for the truncated-linker-output
        // investigation — see
        // docs/archive/J4_WRITE_PERM_FAULT_AND_HALF_WRITTEN_LINKER_OUTPUT.md §4.
        if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
            akuma_primitives::tprint!(160, "[PROC-EXIT] pid={} tgid={} name={} code={}\n",
                proc.pid, proc.tgid, proc.image.lock().name, code);
        }
        let pid = proc.pid;
        let tgid = proc.tgid;
        let proc_tid = proc.thread_id.get();
        let l0_phys = proc.address_space.l0_phys();
        // Marked exited here as well as in `finish_process` (the same values, so
        // the second store changes nothing): from this point the siblings that
        // `kill_thread_group` ends count this table as having no live leader in
        // `cleanup_process_fds`, as they always have. A pinned difference from
        // amd64, which marks only in `finish_process` (`proposals/AKUMA_ONE_EXIT.md`).
        akuma_exec::process::with_current_process(|p| {
            p.exited.store(true, core::sync::atomic::Ordering::Relaxed);
            p.exit_code.store(code, core::sync::atomic::Ordering::Relaxed);
            p.state.store(akuma_exec::process::ProcessState::Zombie(code));
        });
        if akuma_config::PROC_SYSCALL_LOG_ENABLED {
            crate::log::mark_exited(pid);
        }
        // Writable MAP_SHARED file mappings: written back and released while the
        // address space is still intact (kill_thread_group below tears it down).
        if let Some(p) = akuma_exec::process::lookup_process_shared(tgid) {
            super::mem::release_shared_write_mappings(p);
        }
        // Every pid of the group, before `kill_thread_group` retires the siblings'
        // rows: a child records the *forking thread's* pid as its parent, so each
        // member is a possible parent `finish_process` must reparent for.
        let members = crate::exit::group_members(proc);
        // Reap sibling threads BEFORE notifying the parent.
        //
        // ORDERING IS LOAD-BEARING: notify_child_channel_exited() wakes the parent's
        // wait4, which on a single core can immediately preempt us and reap THIS
        // process (unregister_process), terminating the calling thread before it
        // ever reaches kill_thread_group. Any sibling worker parked in FUTEX_WAIT
        // (e.g. rustc's rayon pool) would then be orphaned — never terminated, never
        // woken — hanging forever and keeping the process alive so the build driver
        // (cargo) blocks indefinitely. This was the in-VM self-host deadlock
        // (docs §7g). Killing the thread group first guarantees every sibling is
        // terminated + woken regardless of when the parent runs.
        akuma_exec::process::kill_thread_group(pid, l0_phys, code);
        // The rest is both kernels' one sequence (`exit::finish_process`): close
        // the fds, mark the zombie, reparent the group's children to init, publish
        // the exit (the leader's channel too when `tgid != pid`), complete a vfork.
        //
        // ORDERING IS LOAD-BEARING, for the same reason as kill_thread_group above:
        // the fds close before the publish. The publish wakes the parent's wait4,
        // which can reap this process on the peer core at once; `unregister_process`
        // then calls `mark_thread_terminated` on *this* thread, so a reap that lands
        // mid-syscall would stop us before we released our own fds — in
        // `yes | head -n 1`, `head`'s pipe read end held forever and `yes` never got
        // EPIPE (`test_sigpipe_terminate_no_deadlock`). Orphans are reparented in
        // both views of parenthood; until 2026-09-23 nothing on this route did,
        // and an orphan stayed a zombie for the life of the boot
        // (`docs/archive/AKUMA_AMD64_TRAP_ENTRY_DIRECTION_FLAG.md`). This route never
        // reaches `return_to_kernel`'s teardown, so it has to happen here.
        crate::exit::finish_process(proc, &members, code);

        // Terminate the calling thread — exit_group() must never return to EL0.
        // Only do this if the calling thread IS the process's own thread;
        // kernel helpers must NOT be terminated.
        let tid = akuma_exec::threading::current_thread_id();
        if proc_tid == Some(tid) {
            if let Some(io_ch) = akuma_exec::process::get_channel(tid) {
                io_ch.set_exited(code);
            }
            akuma_exec::threading::mark_thread_terminated(tid);
            drain_retired_before_parking();
            // Yield to trigger scheduler. Once terminated, we should never run again.
            loop { akuma_exec::threading::yield_now(); }
        }
    }
    code as u64
}

/// `clone(CLONE_VM | CLONE_THREAD | ...)`: one more thread of the caller's group.
///
/// Asm-generic argument order. Every kernel's thread arm; the flags are already
/// validated (`akuma_syscalls_proc::clone::decode`).
///
/// The child inherits the caller's signal mask and, without `CLONE_SETTLS`, its
/// TLS base (both in `akuma_exec::process::clone_thread`). A thread-slot or
/// process-table limit is `EAGAIN`, which `pthread_create` reports as such; a
/// zero stack is `EINVAL` (Linux would run the child on the caller's stack, which
/// is never what a caller of this arm meant); being out of memory is `ENOMEM`.
/// Run a process- or thread-creating `f`, waiting out a full table.
///
/// An exited thread holds its thread slot for the cleanup cooldown and then its
/// process row for the reclaim cooldown, 10 ms each, so a create/join loop
/// (`thrchurn`, `futextest` step 6) can have all 248 slots or all 256 rows held
/// by threads that have already exited. Linux does not fail `pthread_create`
/// for that, and the capacity comes back on its own; so a refusal for either
/// table ([`PROCESS_TABLE_FULL`](akuma_exec::process::PROCESS_TABLE_FULL),
/// [`NO_FREE_USER_SLOTS`](akuma_exec::threading::NO_FREE_USER_SLOTS)) parks
/// 1 ms and tries again, for up to 100 ms, before it reaches the caller as an
/// error. Any other error returns at once.
///
/// **Collect before claiming.** The drain at the top of each attempt is what
/// returns RETIRED rows (and, on AArch64, their ASIDs) to the table; the drain
/// sites are otherwise on exit and reap paths, which a churning workload
/// outruns. Syscall entry holds no address-space, region or lifecycle lock, only
/// the BKL, which is the context the other drain sites run in; and a row is
/// dropped only past its cooldown, so this never frees the caller's own.
/// A refused reservation requests the drain, so the retry is the one that
/// collects.
pub fn retry_while_full<T>(mut f: impl FnMut() -> Result<T, &'static str>) -> Result<T, &'static str> {
    const PARK_US: u64 = 1_000;
    const BUDGET_US: u64 = 100_000;
    let start = akuma_primitives::clock::uptime_us();
    loop {
        akuma_exec::process::reclaim::drain_retired_if_requested();
        match f() {
            Err(e)
                if (e == akuma_exec::process::PROCESS_TABLE_FULL
                    || e == akuma_exec::threading::NO_FREE_USER_SLOTS)
                    && akuma_primitives::clock::uptime_us().saturating_sub(start) < BUDGET_US =>
            {
                let now = akuma_primitives::clock::uptime_us();
                akuma_exec::threading::schedule_blocking(now + PARK_US);
            }
            r => return r,
        }
    }
}

pub fn clone_thread(flags: u64, stack: u64, parent_tid: u64, tls: u64, child_tid: u64) -> u64 {
    match retry_while_full(|| akuma_exec::process::clone_thread(stack, tls, UserAddr::new(parent_tid), UserAddr::new(child_tid), flags)) {
        Ok(tid) => {
            if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
                akuma_primitives::tprint!(64, "[clone] new thread TID={}\n", tid);
            }
            u64::from(tid)
        }
        Err(e) => {
            akuma_primitives::safe_print!(128, "[syscall] clone_thread failed: {}\n", e);
            if e.contains("stack must be non-zero") {
                EINVAL
            } else if e.contains("memory") || e.contains("address space") {
                ENOMEM
            } else {
                EAGAIN
            }
        }
    }
}

pub(super) fn sys_clone(flags: u64, stack: u64, parent_tid: u64, tls: u64, child_tid: u64) -> u64 {
    sys_clone_pidfd(flags, stack, parent_tid, tls, child_tid, UserAddr::new(0))
}

/// Internal clone implementation that optionally writes a pidfd to `pidfd_out_ptr`.
/// `pidfd_out_ptr = 0` means no pidfd requested (used by sys_clone).
pub(super) fn sys_clone_pidfd(flags: u64, stack: u64, parent_tid: u64, tls: u64, child_tid: u64, pidfd_out_ptr: UserAddr) -> u64 {
    let pidfd_out_ptr = pidfd_out_ptr.get();
    use akuma_syscalls_linux::proc::clone_flags::{CLONE_THREAD, CLONE_VFORK, CLONE_VM};
    #[cfg(feature = "sc-pidfd")]
    use akuma_syscalls_linux::proc::clone_flags::CLONE_PIDFD;
    // pidfd_out_ptr is only consumed by the CLONE_PIDFD block below, which is
    // gated out when pidfd support is compiled away.
    #[cfg(not(feature = "sc-pidfd"))]
    let _ = pidfd_out_ptr;

    if akuma_config::SYSCALL_DEBUG_INFO_ENABLED || akuma_config::SYSCALL_DEBUG_NET_ENABLED {
        let tid = akuma_exec::threading::current_thread_id();
        let pid = akuma_exec::process::read_current_pid().unwrap_or(0);
        akuma_primitives::tprint!(128, "[clone] tid={} pid={} flags=0x{:x} stack=0x{:x}\n", tid, pid, flags, stack);
    }

    // Bits 32+ are unused by any valid clone flag.  Garbage values like
    // -ENOSYS (0xffffffffffffffda) or -EAGAIN (0xfffffffffffffff5) have them
    // set and coincidentally match CLONE_THREAD|CLONE_VM, causing an infinite
    // error→retry loop.  Reject early.
    if flags >> 32 != 0 {
        return ENOSYS;
    }

    // Linux's two `EINVAL` combinations: `CLONE_THREAD` without `CLONE_SIGHAND`,
    // `CLONE_SIGHAND` without `CLONE_VM`. The rule is the shared decode's, which
    // the x86 kernels already asked; this arm made a thread of the first and
    // answered `ENOSYS` for the second (`userspace/probes/forktest/c_stress/cloneflags.c`).
    if akuma_syscalls_proc::clone::decode(flags, stack).is_err() {
        return EINVAL;
    }

    if flags & CLONE_THREAD != 0 && flags & CLONE_VM != 0 {
        return clone_thread(flags, stack, parent_tid, tls, child_tid);
    }

    // Route to fork_process for known fork-like flag combinations:
    //   - CLONE_VFORK (with or without CLONE_VM / SIGCHLD)
    //   - SIGCHLD (0x11) in the low 8 bits (standard fork)
    //
    // Other flag combos (including flags=0) return ENOSYS.  Go's runtime
    // may accidentally call clone(0) due to register-state leakage in the
    // vfork child; returning ENOSYS allows Go's error handling to continue
    // to the next syscall.  Routing clone(0) to fork_process creates a
    // fork bomb: each fork child runs the Go scheduler → newosproc → clone.
    if flags & CLONE_VFORK != 0 || flags & 0xFF == 0x11 {
        let parent_proc = match akuma_exec::process::current_process_shared() {
            Some(p) => p,
            None => return ESRCH,
        };

        // `CLONE_NEWNS`: the child is born into a private mount namespace (`private_ns`). A vfork child shares its
        // parent's address space and view until it execs, so the two cannot be combined.
        #[cfg(feature = "sc-private-ns")]
        let into = match super::private_ns::clone_namespace(flags) {
            Ok(into) => into,
            Err(errno) => return errno,
        };
        #[cfg(feature = "sc-private-ns")]
        if into.is_some() && flags & CLONE_VFORK != 0 {
            return EINVAL;
        }
        #[cfg(not(feature = "sc-private-ns"))]
        let into: Option<(u64, alloc::sync::Arc<akuma_isolation::Namespace>)> = None;

        let child_pid = akuma_exec::process::allocate_pid();

        if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
            akuma_primitives::safe_print!(128, "[syscall] clone: forking PID {} -> {} (flags=0x{:x})\n", parent_proc.pid, child_pid, flags);
        }

        // CLONE_VFORK: register the parent TID in VFORK_WAITERS *before* fork_process
        // marks the child thread READY.  If we insert after fork_process returns, there
        // is a race window where the child can exec, call vfork_complete (which removes
        // the entry), and find nothing — leaving the parent blocked forever.
        if flags & CLONE_VFORK != 0 {
            akuma_primitives::irq::with_irqs_disabled(|| {
                VFORK_WAITERS.lock().insert(child_pid, akuma_exec::threading::current_wake_handle());
            });
        }

        // vfork fast-path (docs/COW_OPTIMIZATIONS.md Fix B): a CLONE_VFORK child
        // shares the parent's address space instead of replicating it.  Only
        // safe for CLONE_VFORK (the parent blocks below until the child
        // execs/_exits) — plain SIGCHLD fork (0x11) runs concurrently and must
        // use the full copy.  Gated by config so it can be toggled off.
        let use_vfork_fastpath = flags & CLONE_VFORK != 0
            && akuma_exec::runtime::config().vfork_fastpath_enabled;
        let fork_result = retry_while_full(|| {
            if use_vfork_fastpath {
                akuma_exec::process::vfork_process(child_pid, UserAddr::new(stack))
            } else {
                akuma_exec::process::fork_process_into(child_pid, UserAddr::new(stack), into.clone())
            }
        });
        match fork_result {
            Ok(new_pid) => {
                // POSIX/Linux: a fork() child inherits the parent's signal mask. Only the
                // CLONE_THREAD path above seeded it, so a forked child started with mask 0
                // — everything UNBLOCKED — while `claim_free_slot`/`scrub_thread_slot`
                // deliberately zero the slot's mask on reuse.
                //
                // That gap is load-bearing for `Command::spawn`: the runtime blocks every
                // signal in the parent immediately before forking precisely so the child
                // cannot take one in the pre-exec window, where its handler state and
                // sigaltstack are not yet valid (`[signal] sig N needs sigaltstack but slot
                // M has none — re-pending`). Starting that child fully unblocked reopens
                // exactly the window the caller paid a syscall to close.
                let parent_mask = akuma_exec::threading::thread_signal_mask();
                if let Some(Some(child_tid)) =
                    akuma_exec::process::with_process(new_pid, |p| p.thread_id.get())
                {
                    akuma_exec::threading::seed_thread_signal_mask(child_tid, parent_mask);
                }
                // CLONE_PIDFD: atomically create a pidfd for the child and write the fd number
                // back to the caller. Go 1.22+ uses this to get the pidfd in a single syscall.
                #[cfg(feature = "sc-pidfd")]
                if flags & CLONE_PIDFD != 0 && pidfd_out_ptr != 0
                    && validate_user_ptr(pidfd_out_ptr, 4) {
                        let pidfd_fd = super::pidfd::sys_pidfd_open(new_pid, 0 /* no flags */);
                        if (pidfd_fd as i64) >= 0 {
                            // Linux clone3 with CLONE_PIDFD always sets O_CLOEXEC.
                            if let Some(proc) = akuma_exec::process::current_process_shared() {
                                proc.set_cloexec(pidfd_fd as u32);
                            }
                            let fd_i32 = pidfd_fd as i32;
                            let _ = write_user_val(pidfd_out_ptr, &fd_i32);
                            akuma_primitives::tprint!(96, "[clone] CLONE_PIDFD: child={} pidfd={}\n", new_pid, pidfd_fd);
                        }
                    }
                // CLONE_VFORK: block parent until child calls execve or exits.
                // Without this, both parent and child run the Go runtime concurrently
                // in the same address space, corrupting each other's state.
                // Note: VFORK_WAITERS was already populated above, before fork_process.
                if flags & CLONE_VFORK != 0 {
                    // Loop to absorb spurious wakeups caused by signal delivery.
                    // pend_signal_for_thread() calls wake() which sets the sticky
                    // WOKEN_STATES flag, making schedule_blocking() return even though
                    // the child hasn't called execve/exit yet.  Re-block until
                    // vfork_complete() removes the VFORK_WAITERS entry.
                    loop {
                        akuma_exec::threading::park_indefinitely();
                        let still_pending = akuma_primitives::irq::with_irqs_disabled(|| {
                            VFORK_WAITERS.lock().contains_key(&new_pid)
                        });
                        if !still_pending { break; }
                    }
                }
                return u64::from(new_pid);
            },
            Err(e) => {
                // Fork failed: clean up the VFORK_WAITERS entry we pre-inserted.
                if flags & CLONE_VFORK != 0 {
                    akuma_primitives::irq::with_irqs_disabled(|| {
                        VFORK_WAITERS.lock().remove(&child_pid);
                    });
                }
                akuma_primitives::safe_print!(128, "[syscall] clone: fork failed: {}\n", e);
                return ENOMEM;
            }
        }
    }

    if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
        akuma_primitives::safe_print!(128, "[syscall] clone: flags=0x{:x} not supported, returning ENOSYS\n", flags);
    }
    ENOSYS
}

pub(super) fn sys_clone3(cl_args_ptr: UserAddr, size: usize) -> u64 {
    let cl_args_ptr = cl_args_ptr.get();
    // `struct clone_args` is `akuma_syscalls_linux::CloneArgs` since
    // 2026-08-27, reached here through `use super::*`. The short-copy contract
    // that makes its field order unchangeable has a host test there.
    let struct_size = size.min(core::mem::size_of::<CloneArgs>());
    let mut cl_args = CloneArgs::default();
    if copy_from_user(
        &mut as_user_bytes_mut(core::slice::from_mut(&mut cl_args))[..struct_size],
        cl_args_ptr,
    )
    .is_err()
    {
        return EFAULT;
    }

    let flags = cl_args.flags | cl_args.exit_signal;
    let stack = if cl_args.stack != 0 {
        cl_args.stack + cl_args.stack_size
    } else {
        0
    };

    if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
        akuma_primitives::tprint!(128, "[syscall] clone3(flags=0x{:x}, stack=0x{:x})\n", flags, stack);
    }

    // Pass the pidfd pointer through so CLONE_PIDFD can write the fd number back
    // to the caller's clone_args.pidfd field.
    sys_clone_pidfd(flags, stack, cl_args.parent_tid, cl_args.tls, cl_args.child_tid, UserAddr::new(cl_args.pidfd))
}

#[cfg(feature = "exec")]
pub(super) fn sys_execve(path_ptr: UserAddr, argv_ptr: UserAddr, envp_ptr: UserAddr) -> u64 {
    let path_ptr = path_ptr.get();
    let argv_ptr = argv_ptr.get();
    let envp_ptr = envp_ptr.get();
    // Linux bounds the bytes (`ARG_MAX`) and each string (`MAX_ARG_STRLEN`),
    // never the count: the counts here are only a sanity bound, and the real
    // byte limit is the stack builder's refusal (`E2BIG`) once the strings
    // and their pointer arrays do not fit the eager stack.
    let req = match super::execve::read_request(UserAddr::new(path_ptr), UserAddr::new(argv_ptr), UserAddr::new(envp_ptr), EXEC_MAX_STRINGS, EXEC_MAX_STRINGS, &mut native_arg_budget()) {
        Ok(r) => r,
        Err(e) => return e.ret(),
    };
    // Gated 2026-08-30: once per `execve` at up to 2048 bytes, a `cargo build`
    // prints a full rustc/ld command line per compilation unit. Turn
    // `syscall-debug-info` on to get it back (`scripts/bkl_smp_regimen/
    // analyze_workload.py` needs it); 2048 so a linker's `-o <output>` survives
    // (`docs/archive/J4_WRITE_PERM_FAULT_AND_HALF_WRITTEN_LINKER_OUTPUT.md` §4.5).
    if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
        let pid = akuma_exec::process::read_current_pid().unwrap_or(0);
        akuma_primitives::tprint!(2048, "[syscall] execve(path=\"{}\", args={}) PID {}\n", req.path, ArgvDisplay(&req.argv), pid);
    }
    do_execve(req)
}

/// The most argv (and, separately, envp) entries `execve` and `spawn` read;
/// see [`sys_execve`].
#[cfg(feature = "exec")]
const EXEC_MAX_STRINGS: usize = 1 << 20;

/// `execve`'s and `spawn`'s argument budget: `MAX_ARG_STRLEN` per string and
/// the user stack in all. The stack builder's `E2BIG` is the real limit; this
/// one stops the copy out of user memory before it gets that far.
#[cfg(feature = "exec")]
fn native_arg_budget() -> akuma_syscalls_proc::exec::Budget {
    let stack = akuma_exec::runtime::config().user_stack_size;
    akuma_syscalls_proc::exec::Budget::new(usize::MAX, akuma_config::MAX_ARG_STRLEN, stack)
}

/// A string from user memory as UTF-8, without a copy when it already is.
#[cfg(feature = "exec")]
fn utf8_lossy_owned(b: Vec<u8>) -> String {
    String::from_utf8(b).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// An argv as the debug line prints it, `["a", "b"]`, without building it on the heap.
#[cfg(feature = "exec")]
struct ArgvDisplay<'a>(&'a [Vec<u8>]);

#[cfg(feature = "exec")]
impl core::fmt::Display for ArgvDisplay<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("[")?;
        for (i, a) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{:?}", core::str::from_utf8(a).unwrap_or("<non-utf8>"))?;
        }
        f.write_str("]")
    }
}

/// `execve` once its arguments are in the kernel: the shared
/// [`super::execve::run`] over this kernel's [`NativeExec`].
#[cfg(feature = "exec")]
pub fn do_execve(req: super::execve::Request) -> u64 {
    super::execve::run(&NativeExec, req)
}

/// The AArch64 kernel's half of `execve`.
///
/// A file the heap can take is read whole and loaded from memory; one it
/// cannot (`FsError::Internal` from the read) is loaded from its path, its
/// segments demand-paged. The new image starts with an `eret` from inside the
/// syscall, so [`ExecArch::enter`](super::execve::ExecArch::enter) never returns.
#[cfg(feature = "exec")]
struct NativeExec;

#[cfg(feature = "exec")]
enum NativeImage {
    /// The whole file.
    Bytes(Vec<u8>),
    /// Too big to read whole: loaded from the path. No head, so no `#!` check.
    Path { size: usize },
}

#[cfg(feature = "exec")]
impl super::execve::ExecArch for NativeExec {
    type Image = NativeImage;
    type Loaded = akuma_exec::process::LoadedExec;

    fn read(&self, path: &str) -> Result<NativeImage, Errno> {
        // M5c hold-shortening: the BKL is DROPPED around the whole-file read so
        // peer cores can enter the kernel while this core waits on disk
        // (execve's dominant BKL-held window). Safe: nothing has touched the
        // process yet, and the read goes only through the VFS/ext2/block locks.
        // The dropped-window ledger keeps the window BKL-free across timer
        // ticks; the syscall wrapper's leave_kernel still balances it.
        #[cfg(kernel_bkl_smp)]
        let dropped = akuma_bkl::policy::exec_bkl_drop_enabled();
        #[cfg(kernel_bkl_smp)]
        if dropped { akuma_exec::bkl::dropped_window_open(); }
        let read = akuma_vfs_glue::fs::read_file(path);
        #[cfg(kernel_bkl_smp)]
        if dropped { akuma_exec::bkl::dropped_window_close(); }
        match read {
            Ok(data) => Ok(NativeImage::Bytes(data)),
            Err(akuma_vfs_glue::FsError::Internal) => match akuma_vfs_glue::file_size(path) {
                Ok(size) => Ok(NativeImage::Path { size: size as usize }),
                Err(e) => {
                    akuma_primitives::safe_print!(128, "[syscall] execve: failed to stat {}\n", path);
                    Err(super::fs::fs_error_to_errno(e))
                }
            },
            // A PATH search misses once per entry, so a miss is the normal case
            // and is not printed.
            Err(e) => Err(super::fs::fs_error_to_errno(e)),
        }
    }

    fn head<'a>(&self, image: &'a NativeImage) -> &'a [u8] {
        match image {
            NativeImage::Bytes(d) => d,
            NativeImage::Path { .. } => &[],
        }
    }

    fn load(&self, image: NativeImage, path: &str, argv: &[Vec<u8>], envp: &[Vec<u8>]) -> Result<Self::Loaded, Errno> {
        let r = match image {
            // The whole-file buffer is freed as this arm ends, success or not:
            // a heap buffer still owned when `enter` `eret`s is leaked (~1.1 MB
            // per `busybox sh` exec once ratcheted the heap into the OOM wall).
            NativeImage::Bytes(data) => akuma_exec::process::load_exec_bytes(&data, argv, envp),
            NativeImage::Path { size } => akuma_exec::process::load_exec_path(path, size, argv, envp),
        };
        r.map_err(|e| {
            akuma_primitives::safe_print!(128, "[syscall] execve: load failed for {}: {}\n", path, e);
            // A "Failed to load ELF: ..." string means the binary is malformed
            // (no PT_LOAD, bad magic) — Linux's `ENOEXEC`. "do not fit" is the
            // stack builder refusing argv/envp.
            if e.contains("do not fit") {
                Errno::E2BIG
            } else if e.contains("Failed to load ELF") {
                Errno::ENOEXEC
            } else {
                Errno::ENOMEM
            }
        })
    }

    fn stop_siblings(&self) {
        if let Some(p) = akuma_exec::process::current_process_shared() {
            p.kill_exec_siblings();
        }
    }

    fn with_target(&self, f: impl FnOnce(&akuma_exec::process::Process) -> u64) -> u64 {
        // Resolves the pid from this thread and checks the BKL, discharging
        // `with_process_exclusive`'s two mechanical clauses in the crate that
        // owns `Process`. `None`: the process vanished.
        akuma_exec::process::with_own_process_exclusive(f).unwrap_or(ESRCH)
    }

    fn install(&self, proc: &akuma_exec::process::Process, loaded: Self::Loaded) -> Result<(), Errno> {
        proc.install_loaded(loaded, &[]).map_err(|e| {
            akuma_primitives::safe_print!(128, "[syscall] execve: install failed: {}\n", e);
            Errno::ENOMEM
        })
    }

    fn enter(&self, proc: &akuma_exec::process::Process) -> u64 {
        proc.address_space.activate();
        // Never returns. The `_checked` form refuses a context whose SPSR does
        // not target EL0.
        let ctx = proc.image.lock().context;
        akuma_exec::process::enter_user_mode_checked(&ctx);
    }
}

/// Fill `wait4`'s `rusage` for the child being reaped: its CPU time as `ru_utime`
/// (see [`akuma_syscalls_linux::Rusage`]), everything else 0. A bad pointer is
/// ignored — the caller already got a zeroed attempt at entry and Linux does not
/// fail the reap over it either.
fn report_child_rusage(rusage_ptr: UserAddr, cpu_time_us: u64) {
    let rusage_ptr = rusage_ptr.get();
    if rusage_ptr != 0 {
        let _ = write_user_val(rusage_ptr, &akuma_syscalls_linux::Rusage::with_cpu_time_us(cpu_time_us));
    }
}

/// Collect an exited child: its wait status to `status_ptr`, its rusage, and the
/// reap (lazy regions, registration, child channel). Every reaping path in this
/// file ends here: `wait4`'s four and `waitpid` (303).
///
/// **Report before reaping, and refuse to reap if the report failed.** The zombie
/// is the only remaining copy of the exit status: reaping after a failed copy
/// destroys it and hands the caller a pid as though it had been reported. Linux
/// returns `EFAULT` here and leaves the child reapable, and so does this.
///
/// The CPU time is the child channel's, recorded when the exit was published:
/// the thread slot it ran on may be recycled by now.
fn reap_exited(pid: u32, ch: &akuma_exec::process::ProcessChannel, status_ptr: UserAddr, rusage_ptr: UserAddr) -> u64 {
    let status_ptr = status_ptr.get();
    let rusage_ptr = rusage_ptr.get();
    let code = ch.exit_code();
    if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
        let st = encode_wait_status(code);
        akuma_primitives::safe_print!(128, "[syscall] wait4: PID {} exit_code={} wait_status=0x{:08x}\n", pid, code, st);
    }
    if status_ptr != 0 && write_user_val(status_ptr, &encode_wait_status(code)).is_err() {
        return EFAULT;
    }
    report_child_rusage(UserAddr::new(rusage_ptr), ch.cpu_time_us());
    akuma_exec::process::clear_lazy_regions(pid);
    let _ = akuma_exec::process::unregister_process(pid);
    akuma_exec::process::reap_child_channel(pid);
    u64::from(pid)
}

pub(super) fn sys_wait4(pid: i32, status_ptr: UserAddr, options: i32, rusage_ptr: UserAddr) -> u64 {
    let status_ptr = status_ptr.get();
    let rusage_ptr = rusage_ptr.get();
    if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
        akuma_primitives::safe_print!(128, "[syscall] wait4(pid={}, options=0x{:x})\n", pid, options);
    }

    const RUSAGE_SIZE: usize = 144;
    if rusage_ptr != 0 {
        let zero = [0u8; RUSAGE_SIZE];
        let _ = copy_to_user(rusage_ptr, &zero);
    }

    let wnohang = options & 1 != 0;

    let current_pid = match akuma_exec::process::read_current_pid() {
        Some(p) => p,
        None => return ECHILD,
    };

    let waiter_tid = akuma_exec::threading::current_thread_id();
    // Children belong to the thread group (the registry records the group, see `register_child_channel`),
    // so every lookup below is by group: any thread may wait for what any thread of its process forked.
    let waiter_tgid = akuma_exec::process::current_process_shared().map_or(current_pid, |pr| pr.tgid);

    if pid > 0 {
        let p = pid as u32;
        // Waiting on a process that is not our child (thread-group-wise) must
        // fail with ECHILD, not block — see is_child_of_group.
        if !akuma_exec::process::is_child_of_group(p, waiter_tgid) {
            return ECHILD;
        }
        if let Some(ch) = akuma_exec::process::get_child_channel(p) {
            loop {
                if ch.has_exited() {
                    return reap_exited(p, &ch, UserAddr::new(status_ptr), UserAddr::new(rusage_ptr));
                }

                if wnohang {
                    return 0;
                }
                // Register as a poller so set_exited() wakes us instead of busy-spinning.
                ch.add_poller(waiter_tid);
                // Double-check after registering to avoid missed wakeup race.
                if ch.has_exited() {
                    return reap_exited(p, &ch, UserAddr::new(status_ptr), UserAddr::new(rusage_ptr));
                }
                // Tested *before* blocking so that on wake the loop re-runs
                // has_exited() first: a reapable child outranks EINTR. SIGCHLD
                // pends exactly when a child exits, so the two race by design,
                // and Linux hands back the child.
                if akuma_exec::process::should_interrupt_blocking_syscall() {
                    return EINTR;
                }
                akuma_exec::threading::park_indefinitely();
            }
        }
    } else if pid == -1 || pid == 0 {
        if !akuma_exec::process::has_children(waiter_tgid) {
            if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
                akuma_primitives::safe_print!(128, "[syscall] wait4: no children for PID {}\n", current_pid);
            }
            return ECHILD;
        }

        loop {
            if let Some((child_pid, ch)) = akuma_exec::process::find_exited_child(waiter_tgid) {
                return reap_exited(child_pid, &ch, UserAddr::new(status_ptr), UserAddr::new(rusage_ptr));
            }

            if wnohang {
                return 0;
            }
            // Register as poller on ALL children so any exit wakes us immediately.
            akuma_exec::process::add_poller_to_all_children(waiter_tgid, waiter_tid);
            // Double-check after registering to avoid missed-wakeup race.
            if let Some((child_pid, ch)) = akuma_exec::process::find_exited_child(waiter_tgid) {
                return reap_exited(child_pid, &ch, UserAddr::new(status_ptr), UserAddr::new(rusage_ptr));
            }
            // Before blocking, so a child that became reapable while we slept is
            // returned ahead of EINTR (see the pid>0 arm).
            if akuma_exec::process::should_interrupt_blocking_syscall() {
                return EINTR;
            }
            akuma_exec::threading::park_indefinitely();
        }
    }

    if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
        akuma_primitives::safe_print!(128, "[syscall] wait4: no child found for PID {}\n", pid);
    }
    ECHILD
}

pub(super) fn sys_waitid(idtype: u32, id: u32, infop: u64, options: i32) -> u64 {
    use akuma_syscalls_linux::proc::wait_idtype::{P_ALL, P_PID};
    #[cfg(feature = "sc-pidfd")]
    use akuma_syscalls_linux::proc::wait_idtype::P_PIDFD;
    use akuma_syscalls_linux::proc::wait_options::{WNOHANG, WNOWAIT};
    use akuma_syscalls_linux::signal::cld::{CLD_EXITED, CLD_KILLED};
    use akuma_syscalls_linux::signal::{SIGCHLD, SIGINFO_SIZE};

    if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
        akuma_primitives::safe_print!(128, "[syscall] waitid(idtype={}, id={}, options=0x{:x})\n", idtype, id, options);
    }

    // Zero siginfo buffer before any early return so Go sees clean data.
    if infop != 0 {
        let zero = [0u8; SIGINFO_SIZE];
        if copy_to_user(infop, &zero).is_err() {
            return EFAULT;
        }
    }

    let wnohang = (options & WNOHANG) != 0;

    let current_pid = match akuma_exec::process::read_current_pid() {
        Some(p) => p,
        None => return ECHILD,
    };

    let waiter_tid = akuma_exec::threading::current_thread_id();
    // Waits may come from any thread of a multithreaded parent (Go M's), so
    // parentage is checked against the caller's thread group.
    let waiter_tgid = akuma_exec::process::current_process_shared().map_or(current_pid, |p| p.tgid);
    let result: Option<(u32, i32)> = match idtype {
        P_PID => {
            if !akuma_exec::process::is_child_of_group(id, waiter_tgid) {
                return ECHILD;
            }
            if let Some(ch) = akuma_exec::process::get_child_channel(id) {
                loop {
                    if ch.has_exited() {
                        break Some((id, ch.exit_code()));
                    }
                    if wnohang { break None; }
                    ch.add_poller(waiter_tid);
                    if ch.has_exited() { break Some((id, ch.exit_code())); }
                    // Before blocking: on wake the loop re-tests has_exited()
                    // first, so a reapable child outranks EINTR.
                    if akuma_exec::process::should_interrupt_blocking_syscall() { return EINTR; }
                    akuma_exec::threading::park_indefinitely();
                }
            } else {
                return ECHILD;
            }
        }
        P_ALL => {
            if !akuma_exec::process::has_children(current_pid) {
                return ECHILD;
            }
            loop {
                if let Some((cpid, ch)) = akuma_exec::process::find_exited_child(current_pid) {
                    break Some((cpid, ch.exit_code()));
                }
                if wnohang { break None; }
                akuma_exec::process::add_poller_to_all_children(current_pid, waiter_tid);
                if let Some((cpid, ch)) = akuma_exec::process::find_exited_child(current_pid) {
                    break Some((cpid, ch.exit_code()));
                }
                // Before blocking: on wake the loop re-tests find_exited_child()
                // first, so a reapable child outranks EINTR.
                if akuma_exec::process::should_interrupt_blocking_syscall() { return EINTR; }
                akuma_exec::threading::park_indefinitely();
            }
        }
        #[cfg(feature = "sc-pidfd")]
        P_PIDFD => {
            // `id` is the fd number of a pidfd; resolve it to a target PID.
            let target_pid = if let Some(proc) = akuma_exec::process::current_process_shared() {
                match proc.get_fd(id) {
                    Some(akuma_exec::process::FileDescriptor::PidFd(pidfd_id)) => {
                        match super::pidfd::pidfd_get_pid(pidfd_id) {
                            Some(p) => p,
                            None => return ECHILD,
                        }
                    }
                    _ => return EBADF,
                }
            } else {
                return ECHILD;
            };
            // A pidfd can reference any live process (e.g. Go's os/exec probe opens
            // a pidfd of ITSELF), but waitid on one that is not our child must
            // fail with ECHILD, exactly like Linux — blocking would deadlock the
            // prober against its own exit.
            if !akuma_exec::process::is_child_of_group(target_pid, waiter_tgid) {
                return ECHILD;
            }
            if let Some(ch) = akuma_exec::process::get_child_channel(target_pid) {
                loop {
                    if ch.has_exited() {
                        break Some((target_pid, ch.exit_code()));
                    }
                    if wnohang { break None; }
                    ch.add_poller(waiter_tid);
                    if ch.has_exited() { break Some((target_pid, ch.exit_code())); }
                    // Before blocking: on wake the loop re-tests has_exited()
                    // first, so a reapable child outranks EINTR.
                    if akuma_exec::process::should_interrupt_blocking_syscall() { return EINTR; }
                    akuma_exec::threading::park_indefinitely();
                }
            } else {
                return ECHILD;
            }
        }
        _ => return EINVAL,
    };

    if let Some((child_pid, code)) = result {
        if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
            akuma_primitives::safe_print!(128, "[syscall] waitid: PID {} exited with code {}\n", child_pid, code);
        }
        if infop != 0 {
            // siginfo_t layout for SIGCHLD (AArch64 LP64 Linux):
            //   0: si_signo (u32), 4: si_errno (u32), 8: si_code (i32),
            //  12: __pad0 (u32) — aligns the _sifields union to 8 bytes,
            //  16: si_pid (u32), 20: si_uid (u32), 24: si_status (i32).
            // The union (containing `void *si_addr` / `clock_t si_utime`) is
            // 8-byte aligned, so si_pid starts at offset 16, NOT 12. musl agrees
            // (`__pad[128 - 2*sizeof(int) - sizeof(long)]`); the kernel's own
            // signal frame writes `si_addr` at offset 16 too.
            let (si_code, si_status) = if code < 0 { (CLD_KILLED, -code) } else { (CLD_EXITED, code) };
            let info = SigChld { si_signo: SIGCHLD, si_errno: 0, si_code, __pad0: 0,
                                 si_pid: child_pid, si_uid: 0, si_status };
            // Same rule as wait4 above: the reap below is irreversible, so a failed
            // siginfo copy must not consume the zombie.
            if write_user_val(infop, &info).is_err() {
                return EFAULT;
            }
        }
        if (options & WNOWAIT) == 0 {
            // Reap the zombie (unless WNOWAIT says "don't consume")
            akuma_exec::process::clear_lazy_regions(child_pid);
            let _ = akuma_exec::process::unregister_process(child_pid);
            akuma_exec::process::reap_child_channel(child_pid);
        }
        0
    } else {
        // WNOHANG with no exited child: return 0, si_pid stays 0
        0
    }
}

/// Process IDs take precedence over thread slots, as in amd64 affinity.
pub(super) fn task_visible(id: u32) -> bool {
    use akuma_exec::process::{caller_can_see_process, lookup_process_shared, pid_for_thread};
    id == 0
        || lookup_process_shared(id)
            .or_else(|| pid_for_thread(id as usize).and_then(lookup_process_shared))
            .is_some_and(caller_can_see_process)
}

pub(super) fn sys_prlimit64(pid: u32, resource: u32, _new_rlim: u64, old_rlim: u64) -> u64 {
    if !task_visible(pid) {
        return ESRCH;
    }
    if old_rlim != 0 {
        use akuma_syscalls_linux::proc::rlimit::RLIM_INFINITY;
        let (cur, max) = match resource {
            3 => {
                let stack_size = akuma_exec::runtime::config().user_stack_size as u64;
                (stack_size, stack_size)
            },
            7 => (
                akuma_syscalls_linux::proc::rlimit::NOFILE_LIMIT,
                akuma_syscalls_linux::proc::rlimit::NOFILE_LIMIT,
            ),
            _ => (RLIM_INFINITY, RLIM_INFINITY),
        };
        let rlim = Rlimit { rlim_cur: cur, rlim_max: max };
        if write_user_val(old_rlim, &rlim).is_err() {
            return EFAULT;
        }
    }
    0
}

pub(super) fn sys_sysinfo(info_ptr: UserAddr) -> u64 {
    let info_ptr = info_ptr.get() as usize;
    // This used to be a `[u8; 112]` filled by five `core::ptr::write(ptr.add(N))`
    // calls under a comment listing the AArch64 offsets. The comment was
    // correct and nothing checked that it stayed correct; the offsets are
    // `akuma_syscalls_linux::Sysinfo`'s now, asserted there. Every field the
    // old code left at zero still is — `Default` zeroes the struct exactly as
    // the array did.
    if !validate_user_ptr(info_ptr as u64, core::mem::size_of::<Sysinfo>()) { return EFAULT; }
    let info = Sysinfo {
        uptime: (akuma_primitives::clock::uptime_us() / 1_000_000).cast_signed(),
        totalram: akuma_exec::pmm::total_count() as u64 * 4096,
        freeram: akuma_exec::pmm::free_count() as u64 * 4096,
        // Registered processes, what `ps` lists (amd64's answer before the fold;
        // this was a literal 1).
        procs: u16::try_from(akuma_exec::process::process_count()).unwrap_or(u16::MAX),
        mem_unit: 1,
        ..Sysinfo::default()
    };
    if write_user_val(info_ptr as u64, &info).is_err() {
        return EFAULT;
    }
    0
}

pub(super) fn sys_getpid() -> u64 {
    // Linux's getpid(2) cannot fail; we return ESRCH only as a defensive
    // sentinel for kernel paths where no current PID has been registered.
    akuma_exec::process::read_current_pid().map_or(ESRCH, u64::from)
}

/// `core_init` (syscall nr::CORE_INIT): activated a parked secondary core in the
/// removed one-kernel-per-core multikernel (docs/archive/TRIM_FAT_MULTIKERNEL.md).
/// herd (`userspace/herd`) still calls this to try pinning a service to a
/// secondary core and already treats `ENOSYS` as the expected result under
/// shared-kernel SMP, so this stub stays for ABI compatibility.
#[cfg(feature = "akuma-native")]
pub(super) fn sys_core_init(core_idx: usize, init_program_ptr: UserAddr) -> u64 {
    let init_program_ptr = init_program_ptr.get();
    let _ = (core_idx, init_program_ptr);
    ENOSYS
}

pub(super) fn sys_getppid() -> u64 {
    if let Some(proc) = akuma_exec::process::current_process_shared() {
        // `parent_pid` is the *forking thread's* pid (wait4 and orphan reaping key on it), but Linux's
        // `getppid` is the parent's thread-group id. A child forked from a worker thread saw the
        // thread's pid, so codex's post-`PR_SET_PDEATHSIG` check (`getppid() != parent's getpid()`)
        // raised SIGTERM on every command it spawned from a tokio worker.
        let ppid = proc.parent_pid.get();
        let tgid = akuma_exec::process::lookup_process_shared(ppid).map_or(ppid, |p| p.tgid);
        u64::from(tgid)
    } else {
        ESRCH
    }
}


/// `capset(hdr, data)`: accepted, with one effect. A call that empties both the effective and the permitted set
/// (`bwrap --cap-drop ALL`, which codex then checks with `capget`) is remembered: `capget` reports no capabilities
/// from then on. Anything else is an accepted no-op, as before: privilege-dropping wrappers treat a failure here as
/// fatal (`docs/archive/DEVBOX_ISSUES.md` Issue 15). Uid 0 keeps its file permission overrides either way.
pub(super) fn sys_capset(hdr_ptr: UserAddr, data_ptr: UserAddr) -> u64 {
    const CAP_V1: u32 = 0x1998_0330;
    const CAP_V2: u32 = 0x2007_1026;
    const CAP_V3: u32 = 0x2008_0522;
    let (hdr_ptr, data_ptr) = (hdr_ptr.get(), data_ptr.get());
    if hdr_ptr == 0 || data_ptr == 0 || !validate_user_ptr(hdr_ptr, 8) {
        return 0;
    }
    let mut version: u32 = 0;
    if read_user_into(&mut version, hdr_ptr).is_err() {
        return EFAULT;
    }
    let slots = match version {
        CAP_V1 => 1,
        CAP_V2 | CAP_V3 => 2,
        _ => return 0,
    };
    // `{effective, permitted, inheritable}` per 32-bit slot.
    let mut words = [0u32; 6];
    // Only as many bytes as the version's layout has: a v1 buffer may end at a page boundary.
    let read = if slots == 1 {
        let mut one = [0u32; 3];
        let r = read_user_into(&mut one, data_ptr);
        words[..3].copy_from_slice(&one);
        r
    } else {
        read_user_into(&mut words, data_ptr)
    };
    if read.is_err() {
        return EFAULT;
    }
    let emptied = (0..slots).all(|s| words[s * 3] == 0 && words[s * 3 + 1] == 0);
    if emptied && let Some(proc) = akuma_exec::process::current_process_shared() {
        proc.creds.update(akuma_isolation::creds::Creds::drop_capabilities);
    }
    0
}

/// `capget`: report a full-root capability set, with real version negotiation.
///
/// The old stub zeroed 24 bytes of `data` and returned 0 for any input. Both
/// halves of that were wrong in ways that broke libcap-ng:
///
///  * **No version negotiation.** Linux's `capget` rejects an unknown
///    `hdr.version` by writing the version it *does* support back into the header
///    and returning EINVAL. That is a probe, not an error — libcap-ng calls
///    `capget` with version 0 precisely to be told which layout to use. Blindly
///    returning 0 told it "version 0 is fine", so every later call used a layout
///    the kernel never agreed to.
///  * **Zero capabilities.** Reporting an empty set makes a privilege-dropping
///    wrapper believe it has nothing to preserve across a uid change, while
///    `/proc/<pid>/status` says the opposite (`CapEff: 000001ffffffffff`). Two
///    sources of truth that disagree is worse than either answer alone.
///
/// Root gets "all capabilities" and anything else gets none, matching what
/// procfs reports — there is no finer capability model to answer from.
pub(super) fn sys_capget(hdr_ptr: UserAddr, data_ptr: UserAddr) -> u64 {
    let hdr_ptr = hdr_ptr.get();
    let data_ptr = data_ptr.get();
    /// `_LINUX_CAPABILITY_VERSION_1/2/3`. v3 is what every current libc uses.
    const CAP_V1: u32 = 0x1998_0330;
    const CAP_V2: u32 = 0x2007_1026;
    const CAP_V3: u32 = 0x2008_0522;
    /// The low 41 capability bits (`CAP_LAST_CAP` = 40), as procfs reports them.
    const CAP_LOW: u32 = 0xffff_ffff;
    const CAP_HIGH: u32 = 0x0000_01ff;

    if hdr_ptr == 0 || !validate_user_ptr(hdr_ptr, 8) {
        return EFAULT;
    }
    let mut version: u32 = 0;
    if read_user_into(&mut version, hdr_ptr).is_err() {
        return EFAULT;
    }

    // Unknown version: tell the caller which one to use — this IS the
    // negotiation, and returning success *without writing the version* is
    // what broke libcap-ng. Whether the call then fails depends on `data`,
    // exactly as in Linux's `sys_capget`: with a NULL `data` the unknown
    // version is the pure "which version?" probe and answers 0; with `data`
    // it is EINVAL. Measured on Linux 2026-10-08 (`capprobe.c`): this
    // returned EINVAL for the NULL form too, which no libc path had minded.
    if version != CAP_V1 && version != CAP_V2 && version != CAP_V3 {
        if write_user_val(hdr_ptr, &CAP_V3).is_err() {
            return EFAULT;
        }
        return if data_ptr == 0 { 0 } else { EINVAL };
    }

    // A NULL `data` with a valid version is the pure "which version?" query.
    if data_ptr == 0 {
        return 0;
    }

    // v1 is one 32-bit triple; v2/v3 are two (low, high) — the struct is
    // `{effective, permitted, inheritable}` repeated per 32-bit slot.
    let slots: usize = if version == CAP_V1 { 1 } else { 2 };
    // Linux clears the permitted and effective sets when a process drops from
    // uid 0 to anything else, and libcap-ng/`setpriv` read them to decide the
    // drop happened. procfs's `Cap*` lines say the same (`cred::caps_for`).
    let root = akuma_exec::process::current_creds().has_capabilities();
    let mut caps = [0u32; 6];
    for slot in 0..slots {
        let (eff, perm, inh) = if !root {
            (0, 0, 0)
        } else if slot == 0 {
            (CAP_LOW, CAP_LOW, 0)
        } else {
            (CAP_HIGH, CAP_HIGH, 0)
        };
        caps[slot * 3] = eff;
        caps[slot * 3 + 1] = perm;
        caps[slot * 3 + 2] = inh;
    }
    let bytes = slots * 12;
    if !validate_user_ptr(data_ptr, bytes) {
        return EFAULT;
    }
    if copy_to_user(data_ptr, &as_user_bytes(&caps)[..bytes]).is_err() {
        return EFAULT;
    }
    0
}


/// `getrandom(buf, len, flags)`.
///
/// The source is [`akuma_primitives::rng`] when a target has registered one,
/// and the virtio-rng device otherwise — see that module for why the seam
/// exists. A machine with no virtio at all (the amd64 bare-metal box, whose
/// entropy is `RDRAND`) would otherwise get `EIO` from every caller, `sshd`'s
/// key exchange included, which is what kept this syscall out of the C1 fold.
///
/// `flags` is not consulted, here or before this change: `GRND_NONBLOCK` and
/// `GRND_RANDOM` distinguish two pools this kernel does not have, and both
/// sources below always answer.
pub(super) fn sys_getrandom(ptr: UserAddr, len: usize) -> u64 {
    let ptr = ptr.get();
    // Linux answers 0 for an empty request without looking at `buf`. Rust passes a
    // dangling `NonNull` (address 1) for an empty slice, which `validate_user_ptr`
    // rejects as the null page: the code-mode host's V8 runtime hit this.
    if len == 0 { return 0; }
    if !validate_user_ptr(ptr, len) { return EFAULT; }
    let _drv_bkl = super::fs::DriverBklGuard::new();
    let mut remaining = len;
    let mut current_ptr = ptr;
    while remaining > 0 {
        let chunk = remaining.min(256);
        let mut kernel_buf = alloc::vec![0u8; chunk];
        // `None` is "no source registered, use the device"; `Some(false)` is
        // "the registered source failed" and must not fall through to a device
        // that is not there — see `akuma_primitives::rng::fill_bytes`.
        let filled = match akuma_primitives::rng::fill_bytes(&mut kernel_buf) {
            Some(ok) => ok,
            None => akuma_virtio::rng::fill_bytes(&mut kernel_buf).is_ok(),
        };
        if !filled {
            return EIO;
        }
        if copy_to_user(current_ptr, &kernel_buf).is_err() {
            return EFAULT;
        }
        remaining -= chunk;
        current_ptr += chunk as u64;
    }
    len as u64
}

/// The most initial stdin a `spawn` may hand its child. The bytes are copied
/// into a kernel buffer sized by the caller's length, so it has a ceiling.
#[cfg(feature = "exec")]
const SPAWN_STDIN_MAX: usize = 1 << 20;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SpawnOptions {
    pub cwd_ptr: u64,
    pub cwd_len: usize,
    pub root_dir_ptr: u64,
    pub root_dir_len: usize,
    pub args_ptr: u64,
    pub args_len: usize,
    pub stdin_ptr: u64,
    pub stdin_len: usize,
    pub box_id: u64,
    /// A NULL-terminated `char *envp[]`, or 0 for "use the default environment".
    ///
    /// Appended rather than inserted: `box_id` keeps offset 64, so a userspace
    /// binary built before this field existed still lands every field it knows
    /// where the kernel reads it. It passes `args_len` sized for the old struct,
    /// which `read_user_into` zero-fills past — hence 0 meaning "default".
    pub env_ptr: u64,
    pub env_len: usize,
    /// The child's credentials, honoured only when `flags` has
    /// [`SPAWN_CREDS_SET`] — otherwise it inherits the caller's, as every
    /// spawn did before these fields existed. Appended (2026-10-14), so a
    /// caller that supplies the 88-byte layout reads them as zero = unset.
    ///
    /// A spawn may only **lower** credentials, by exactly the rules `setuid`
    /// follows (`akuma_isolation::creds`): the caller's own credentials, then
    /// `setgroups`, `setgid`, `setuid` applied in that order — so from root
    /// anything, and from any other uid only what it already is. That is how
    /// `box run` starts an image's `User` without a window in which the
    /// entrypoint runs as root.
    pub uid: u32,
    pub gid: u32,
    /// `ngroups` supplementary group ids (`u32` each), at most
    /// `akuma_isolation::creds::NGROUPS`.
    pub groups_ptr: u64,
    pub ngroups: u32,
    pub flags: u32,
}
akuma_pod::pod!(SpawnOptions {
    cwd_ptr: u64,
    cwd_len: usize,
    root_dir_ptr: u64,
    root_dir_len: usize,
    args_ptr: u64,
    args_len: usize,
    stdin_ptr: u64,
    stdin_len: usize,
    box_id: u64,
    env_ptr: u64,
    env_len: usize,
    uid: u32,
    gid: u32,
    groups_ptr: u64,
    ngroups: u32,
    flags: u32,
});

/// `SpawnOptions::flags`: apply `uid`/`gid`/`groups` to the child.
pub const SPAWN_CREDS_SET: u32 = 1;
/// `SpawnOptions::flags`: the child's standard streams are the caller's.
///
/// `akuma_exec::process::Stdio::Inherit`, instead of a channel the caller has
/// to read. Not together with `stdin_ptr`, which feeds that channel.
pub const SPAWN_STDIO_INHERIT: u32 = 2;

// This layout is restated independently in userspace (`boxlib::sys::SpawnOptions`,
// docs/archive/HERD_PLUS_BOX.md) because a kernel crate cannot depend on a
// userspace one — see that doc's "kernel's copy stays put" section. Nothing
// checks the two agree except this: if either side's field order or width
// drifts, one of the two builds fails here rather than the kernel silently
// reading `box_id` out of what userspace meant as `stdin_len`.
const _: () = {
    assert!(core::mem::size_of::<SpawnOptions>() == 112);
    assert!(core::mem::offset_of!(SpawnOptions, cwd_ptr) == 0);
    assert!(core::mem::offset_of!(SpawnOptions, cwd_len) == 8);
    assert!(core::mem::offset_of!(SpawnOptions, root_dir_ptr) == 16);
    assert!(core::mem::offset_of!(SpawnOptions, root_dir_len) == 24);
    assert!(core::mem::offset_of!(SpawnOptions, args_ptr) == 32);
    assert!(core::mem::offset_of!(SpawnOptions, args_len) == 40);
    assert!(core::mem::offset_of!(SpawnOptions, stdin_ptr) == 48);
    assert!(core::mem::offset_of!(SpawnOptions, stdin_len) == 56);
    assert!(core::mem::offset_of!(SpawnOptions, box_id) == 64);
    assert!(core::mem::offset_of!(SpawnOptions, env_ptr) == 72);
    assert!(core::mem::offset_of!(SpawnOptions, env_len) == 80);
    assert!(core::mem::offset_of!(SpawnOptions, uid) == 88);
    assert!(core::mem::offset_of!(SpawnOptions, gid) == 92);
    assert!(core::mem::offset_of!(SpawnOptions, groups_ptr) == 96);
    assert!(core::mem::offset_of!(SpawnOptions, ngroups) == 104);
    assert!(core::mem::offset_of!(SpawnOptions, flags) == 108);
};

#[cfg(feature = "exec")]
/// The credentials a `SPAWN_EXT` asks for, checked against the caller's: the
/// caller's own, lowered by `setgroups`/`setgid`/`setuid` in the order a
/// privilege-dropping wrapper makes them. `None` = not requested (inherit).
fn spawn_creds(o: &SpawnOptions) -> Result<Option<akuma_isolation::creds::Creds>, Errno> {
    use akuma_isolation::creds::{CredError, NGROUPS};
    if o.flags & SPAWN_CREDS_SET == 0 {
        return Ok(None);
    }
    let n = o.ngroups as usize;
    if n > NGROUPS {
        return Err(Errno::EINVAL);
    }
    let mut buf = [0u8; NGROUPS * 4];
    if n > 0 {
        if !validate_user_ptr(o.groups_ptr, n * 4) {
            return Err(Errno::EFAULT);
        }
        if copy_from_user(&mut buf[..n * 4], o.groups_ptr).is_err() {
            return Err(Errno::EFAULT);
        }
    }
    let mut groups = [0u32; NGROUPS];
    for (i, g) in groups.iter_mut().take(n).enumerate() {
        *g = u32::from_ne_bytes([buf[i * 4], buf[i * 4 + 1], buf[i * 4 + 2], buf[i * 4 + 3]]);
    }
    let mut c = akuma_exec::process::current_creds();
    let errno = |e| match e {
        CredError::Perm => Errno::EPERM,
        CredError::Inval => Errno::EINVAL,
    };
    c.set_groups(&groups[..n]).map_err(errno)?;
    c.set_gid(o.gid).map_err(errno)?;
    c.set_uid(o.uid).map_err(errno)?;
    Ok(Some(c))
}

#[cfg(feature = "exec")]
pub(super) fn parse_argv_array(ptr: UserAddr) -> Vec<String> {
    let ptr = ptr.get();
    if ptr == 0 { return Vec::new(); }
    let mut args = Vec::new();
    let mut i = 0;
    loop {
        let mut str_ptr: u64 = 0;
        if read_user_into(&mut str_ptr, ptr + i * 8).is_err() {
            break;
        }
        if str_ptr == 0 { break; }
        
        match copy_from_user_str(str_ptr, akuma_config::MAX_ARG_STRLEN) {
            Ok(s) => args.push(s),
            Err(_) => break,
        }
        i += 1;
    }
    args
}

#[cfg(feature = "exec")]
/// Spawn flag bits (Akuma's own SPAWN ABI, arg6). Keep in sync with
/// `libakuma::SPAWN_FLAG_PTY`.
const SPAWN_FLAG_PTY: u64 = 1;

#[cfg(feature = "exec")]
pub(super) fn sys_spawn(path_ptr: UserAddr, argv_ptr: UserAddr, envp_ptr: UserAddr, stdin_ptr: UserAddr, stdin_len: usize, flags: u64) -> SysResult {
    let path_ptr = path_ptr.get();
    let argv_ptr = argv_ptr.get();
    let envp_ptr = envp_ptr.get();
    let stdin_ptr = stdin_ptr.get();
    // arg6 carries spawn flags. Bit 0 (SPAWN_FLAG_PTY) marks the child's stdin
    // as a terminal so the kernel line discipline runs (sshd sets it for an
    // interactive login shell — the client's `pty-req`).
    let pty = (flags & SPAWN_FLAG_PTY) != 0;
    // Path against the caller's `cwd`, argv/envp under one budget: the same
    // reader as `execve` and as the amd64 kernel's `spawn`. An over-long or
    // unreadable string fails the call (`E2BIG`/`EFAULT`) instead of ending
    // the list where it stood.
    let req = super::execve::read_request(UserAddr::new(path_ptr), UserAddr::new(argv_ptr), UserAddr::new(envp_ptr), EXEC_MAX_STRINGS, EXEC_MAX_STRINGS, &mut native_arg_budget())?;
    let stdin_data = if stdin_ptr != 0 {
        if stdin_len > SPAWN_STDIN_MAX { return Err(Errno::E2BIG); }
        // Bounded above, then validated and copied in one step. The explicit `validate_user_ptr` that used to precede
        // this skipped itself under the self-tests' bypass, and `copy_from_user` validates anyway.
        let Ok(data) = read_user_vec(stdin_ptr, stdin_len, SPAWN_STDIN_MAX) else { return Err(Errno::EFAULT) };
        Some(data)
    } else {
        None
    };
    let pid = spawn_request(req, stdin_data.as_deref(), pty, false, None)?;
    let Some(proc) = akuma_exec::process::current_process_shared() else {
        return Err(Errno::ESRCH);
    };
    Ok(u64::from(pid) | (u64::from(proc.alloc_fd(akuma_exec::process::FileDescriptor::ChildStdout(pid))) << 32))
}

/// Akuma's `spawn` (301) once its arguments are in the kernel, for both kernels.
///
/// The child is made by `akuma-exec`'s spawn, named by the caller's
/// `argv[0]`, and its exit channel registered to the caller (pid 0 for a
/// kernel task). The caller installs the `ChildStdout` descriptor, which is
/// per kernel (amd64 has a table for kernel tasks).
///
/// An image that cannot be stat'ed is that errno (`ENOENT` for a missing
/// file); any other failure is `ENOMEM`, with the reason printed.
/// `own_terminal` and `attach`: see `akuma_exec::process::spawn_process_named`
/// and `Attach` (a console's shell, a kernel's init).
#[cfg(feature = "exec")]
pub fn spawn_request(
    req: super::execve::Request,
    stdin: Option<&[u8]>,
    pty: bool,
    own_terminal: bool,
    attach: Option<akuma_exec::process::Attach>,
) -> Result<u32, Errno> {
    let super::execve::Request { path, argv, envp } = req;
    if let Err(e) = akuma_vfs_glue::file_size(&akuma_vfs_glue::resolve_symlinks(&path)) {
        return Err(super::fs::fs_error_to_errno(e));
    }
    let mut argv = argv.into_iter().map(utf8_lossy_owned);
    let argv0 = argv.next();
    let args_vec: Vec<String> = argv.collect();
    let env_vec: Vec<String> = envp.into_iter().map(utf8_lossy_owned).collect();
    let args_refs: Vec<&str> = args_vec.iter().map(String::as_str).collect();
    match akuma_exec::process::spawn_process_named(
        &path, argv0.as_deref(), own_terminal, Some(&args_refs), Some(&env_vec), stdin, None, 0, pty, None,
        attach.map_or(akuma_exec::process::Stdio::Own, akuma_exec::process::Stdio::Attach),
    ) {
        Ok((_tid, ch, pid)) => {
            let spawner = akuma_exec::process::current_process_shared().map_or(0, |p| p.pid);
            akuma_exec::process::register_child_channel(pid, ch, spawner);
            Ok(pid)
        }
        Err(e) => {
            akuma_primitives::safe_print!(128, "[spawn] path={} failed: {}\n", path, e);
            Err(Errno::ENOMEM)
        }
    }
}

#[cfg(feature = "exec")]
/// The size of `SpawnOptions` before `env_ptr`/`env_len` were appended.
///
/// A `/bin/box` or `/bin/herd` on disk can be older than the kernel booting it —
/// they are separate build artifacts on the same image — so the struct's size is
/// negotiated rather than assumed. Reading the current 88 bytes out of a caller
/// that only wrote 72 would hand the kernel whatever followed its struct on the
/// stack and use it as an `envp` pointer.
const SPAWN_OPTIONS_V1_SIZE: usize = 72;

#[cfg(feature = "exec")]
/// `SPAWN_EXT(path, options, options_len)`.
///
/// `options_len` is the size of the caller's `SpawnOptions`. Zero means "the
/// original 72-byte layout", which is what every binary built before the field
/// was added passes (the argument was ignored and they leave it at whatever the
/// register held — the wrapper zeroes it).
pub fn sys_spawn_ext(path_ptr: UserAddr, options_ptr: UserAddr, options_len: u64, _a3: u64, _a4: u64, _a5: u64) -> SysResult {
    let path_ptr = path_ptr.get();
    let options_ptr = options_ptr.get();
    let path = copy_from_user_str(path_ptr, 512)?;

    if options_ptr == 0 { return Err(Errno::EINVAL); }
    // Zeroed, then filled only as far as the caller actually wrote: every field
    // the caller does not know about reads as 0, which is each one's "unset".
    let mut o = SpawnOptions::default();
    let known = core::mem::size_of::<SpawnOptions>();
    let supplied = if options_len == 0 {
        SPAWN_OPTIONS_V1_SIZE
    } else {
        (options_len as usize).min(known)
    };
    if supplied < SPAWN_OPTIONS_V1_SIZE {
        return Err(Errno::EINVAL);
    }
    {
        let bytes = as_user_bytes_mut(core::slice::from_mut(&mut o));
        if copy_from_user(&mut bytes[..supplied], options_ptr).is_err() {
            return Err(Errno::EFAULT);
        }
    }

    // Entering a box is a privilege boundary, not a preference: the child takes
    // that box's `box_id` AND its mount namespace (`spawn.rs`, "Set up isolation
    // context"). Unchecked, a boxed process spawns straight into box 0's
    // namespace — or into a sibling's — and reads whatever that box can see.
    // `box_id == 0` means "inherit the caller's box" and needs no check.
    if let SpawnBox::Into(target_box) = SpawnBox::from_raw(o.box_id) {
        let (caller_box, caller_pid) = super::caller_box_and_pid();
        let registry = akuma_exec::process::registry_snapshot();
        if !akuma_exec::process::box_access::can_access_box(&registry, CallerBox(BoxId(caller_box)), target_box, caller_pid) {
            return Err(Errno::EPERM);
        }
    }

    let cwd = if o.cwd_ptr != 0 {
        // Both lengths below come from the caller's `SpawnOptions` and size a
        // kernel buffer; unbounded, `cwd_len = usize::MAX` was a capacity-overflow
        // panic, which halts the kernel.
        if o.cwd_len > 4096 { return Err(Errno::EINVAL); }
        let Ok(kernel_cwd) = read_user_vec(o.cwd_ptr, o.cwd_len, 4096) else { return Err(Errno::EFAULT) };
        Some(alloc::string::String::from_utf8(kernel_cwd).unwrap_or_else(|_| String::from("/")))
    } else {
        None
    };
    
    let cwd_ref = cwd.as_deref();

    // `args_ptr` is an argv array INCLUDING argv[0] = program name (both
    // box/main.rs and herd build it that way), so always drop argv[0]. The old
    // `len > 1` special-case leaked argv[0] (the path) through as a real argument
    // for no-arg commands — e.g. a boxed `/bin/rump_server` with no args saw
    // "/bin/rump_server" as a positional URL and tried rump_init_server() on it.
    let args_vec = parse_argv_array(UserAddr::new(o.args_ptr));
    let args_refs: Vec<&str> = args_vec.iter().skip(1).map(alloc::string::String::as_str).collect();
    let args_opt = if args_refs.is_empty() { None } else { Some(args_refs.as_slice()) };

    let stdio = if o.flags & SPAWN_STDIO_INHERIT == 0 { akuma_exec::process::Stdio::Own } else { akuma_exec::process::Stdio::Inherit };
    if o.stdin_ptr != 0 && matches!(stdio, akuma_exec::process::Stdio::Inherit) { return Err(Errno::EINVAL); }
    let stdin_data = if o.stdin_ptr != 0 {
        if o.stdin_len > SPAWN_STDIN_MAX { return Err(Errno::E2BIG); }
        let Ok(data) = read_user_vec(o.stdin_ptr, o.stdin_len, SPAWN_STDIN_MAX) else { return Err(Errno::EFAULT) };
        Some(data)
    } else {
        None
    };
    
    let stdin_slice = stdin_data.as_deref();

    // An empty list means "no environment was specified" and the spawn falls back
    // to `DEFAULT_ENV`. A caller that wants to *narrow* the environment therefore
    // has to pass at least one variable; `box run` composes the full list
    // (image `Env`, then `-e` overrides) rather than passing only the overrides.
    let env_vec = parse_argv_array(UserAddr::new(o.env_ptr));
    let env_opt = if env_vec.is_empty() { None } else { Some(env_vec.as_slice()) };

    let creds = spawn_creds(&o)?;
    let spawned = akuma_exec::process::spawn_process_named(
        &path, None, false, args_opt, env_opt, stdin_slice, cwd_ref, o.box_id, false, creds, stdio,
    );
    // Every failure below collapses to ENOMEM for the caller; the reason is the
    // only thing that tells a missing file from a full slot table.
    if let Err(ref e) = spawned {
        akuma_primitives::safe_print!(192, "[syscall] spawn_ext: box={} {}: {}\n", o.box_id, path, e);
    }
    if let Ok((_tid, ch, pid)) = spawned {
        // For a `stack=rump` box, when herd spawns its `rump_server` the kernel
        // wires a sysproxy channel onto fd 3 (BEFORE the server runs) and brings
        // the proxy up. herd owns the process; the kernel owns the channel.
        #[cfg(feature = "rump")]
        if path.contains("rump_server") && crate::hooks::box_is_rump(o.box_id) {
            crate::hooks::attach_server(o.box_id, pid);
        }
        if let Some(proc) = akuma_exec::process::current_process_shared() {
            akuma_exec::process::register_child_channel(pid, ch, proc.pid);
            return Ok(u64::from(pid) | (u64::from(proc.alloc_fd(akuma_exec::process::FileDescriptor::ChildStdout(pid))) << 32));
        }
    }
    Err(Errno::ENOMEM)
}

/// `SET_BOX_STACK(box_id, stack)` — select a box's network stack.
///
/// `stack == 1` marks the box as using the NetBSD rump kernel (its AF_INET
/// syscalls are routed to that box's rump_server); any other value is a no-op
/// (smoltcp default). herd calls this for a `stack = rump` service. Without the
/// `rump` kernel feature the call is harmlessly ignored.
#[cfg(feature = "akuma-native")]
pub fn sys_set_box_stack(box_id: u64, stack: u64) -> u64 {
    // Repointing a box's network stack decides where its AF_INET syscalls are
    // proxied, so it is only the owner's call — otherwise any process could
    // route a box it does not own at a rump server it does.
    let (caller_box, caller_pid) = super::caller_box_and_pid();
    let registry = akuma_exec::process::registry_snapshot();
    if !akuma_exec::process::box_access::can_access_box(&registry, CallerBox(BoxId(caller_box)), BoxId(box_id), caller_pid) {
        return EPERM;
    }

    #[cfg(feature = "rump")]
    if stack == 1 {
        crate::hooks::mark_box_rump(box_id);
    }
    #[cfg(not(feature = "rump"))]
    let _ = (box_id, stack);
    0
}

/// `SET_BOX_OPTION(box_id, option, value)` — one setting of a whole box (`nr::SET_BOX_OPTION`; the options are
/// `akuma_isolation::box_registry::BoxOption`).
///
/// For whoever manages the box, never the box itself ([`can_configure_box`]). `EINVAL` for an option or a value that
/// does not exist, `EPERM` for the host (box 0), the caller's own box or one outside its reach, `ESRCH` for a box
/// that is not registered.
///
/// [`can_configure_box`]: akuma_exec::process::box_access::can_configure_box
#[cfg(feature = "akuma-native")]
pub fn sys_set_box_option(box_id: u64, option: u64, value: u64) -> u64 {
    let Some(option) = akuma_exec::process::BoxOption::from_raw(option, value) else { return EINVAL };
    let (caller_box, caller_pid) = super::caller_box_and_pid();
    let registry = akuma_exec::process::registry_snapshot();
    if !akuma_exec::process::box_access::can_configure_box(&registry, CallerBox(BoxId(caller_box)), BoxId(box_id), caller_pid) {
        return EPERM;
    }
    if akuma_exec::process::set_box_option(box_id, option) { 0 } else { ESRCH }
}

/// `CLOSE_CHILD_STDIN(pid)` — deliver EOF to a spawned child's stdin.
///
/// So a shell reading a piped script (busybox `sh`) finishes reading and runs
/// the commands. The userspace SSH-into-box bridge calls this on the client's
/// `CHANNEL_EOF`.
/// Authorization mirrors the procfs `/proc/<pid>/fd/0` write path: only the
/// spawner may close its child's stdin, and box isolation is enforced.
///
/// `pub`, not `pub(super)`, since 2026-09-11: the amd64 kernel dispatches Akuma's
/// 326 in its own table and used to answer it by closing the write end of a pipe
/// it owned. Its spawned children have a `ProcessChannel` now, so the answer is
/// this function — reached from outside the crate rather than reimplemented
/// beside it, which is what keeps the two authorization checks above from
/// existing in one kernel and not the other.
#[cfg(feature = "akuma-native")]
pub fn sys_close_child_stdin(pid: u32) -> u64 {
    let caller = match akuma_exec::process::current_process_shared() { Some(p) => p, None => return ESRCH };
    let target = match akuma_exec::process::lookup_process_shared(pid) { Some(p) => p, None => return ESRCH };

    // Box isolation: a boxed caller may only touch its own box's processes.
    if caller.box_id != 0 && target.box_id != caller.box_id {
        return ESRCH;
    }
    // Only the spawner may close its child's stdin (kernel-spawned => no spawner).
    if let Some(spawner) = target.spawner_pid
        && spawner != caller.pid
    {
        return EPERM;
    }

    match akuma_exec::process::close_process_stdin(pid) {
        Ok(()) => 0,
        Err(_) => ESRCH,
    }
}

/// Akuma's `waitpid` (303): `wait4(pid, status, WNOHANG)` for both kernels.
///
/// `pid` 0 and `u32::MAX` are any child. The answer is the reaped pid, `0` for a
/// child that has not exited, or `ECHILD`. libakuma's `waitpid_status` (sshd,
/// herd) polls it. The reap is `wait4`'s ([`reap_exited`]), and the "done"
/// signal is the child channel's, which is published after the child's
/// descriptors are closed, so a reap never runs while the child is still inside
/// its exit path (`docs/archive/AKUMA_MULTIARCH_ATTEMPT_0.md`, "One waitpid").
#[cfg(feature = "akuma-native")]
pub fn sys_waitpid(pid: u32, status_ptr: UserAddr) -> u64 {
    let status_ptr = status_ptr.get();
    if status_ptr != 0 && !validate_user_ptr(status_ptr, 4) { return EFAULT; }

    // **Only the parent's thread group may reap**, the rule `wait4` and
    // `waitid` enforce through the same lookups. A caller with no process (a
    // kernel thread) is tgid 0, which is what `spawn_request` records as the
    // spawner of a child it starts; `wait4` has no such caller.
    let waiter_tgid = akuma_exec::process::current_process_shared().map_or(0, |p| p.tgid);

    // `0` and `-1` (`u32::MAX`) are any child, as `wait4(-1)`.
    if pid == 0 || pid == u32::MAX {
        if !akuma_exec::process::has_children(waiter_tgid) {
            return ECHILD;
        }
        return akuma_exec::process::find_exited_child(waiter_tgid)
            .map_or(0, |(child, ch)| reap_exited(child, &ch, UserAddr::new(status_ptr), UserAddr::new(0)));
    }
    if !akuma_exec::process::is_child_of_group(pid, waiter_tgid) {
        return ECHILD;
    }
    match akuma_exec::process::get_child_channel(pid) {
        Some(ch) if ch.has_exited() => reap_exited(pid, &ch, UserAddr::new(status_ptr), UserAddr::new(0)),
        _ => 0,
    }
}

/// prctl - process control
pub(super) fn sys_prctl(option: i32, arg2: u64, arg3: u64, arg4: u64, arg5: u64) -> u64 {
    const PR_SET_NAME: i32 = 15;
    const PR_GET_NAME: i32 = 16;
    const PR_SET_PDEATHSIG: i32 = 1;
    const PR_GET_PDEATHSIG: i32 = 2;
    const PR_SET_DUMPABLE: i32 = 4;
    const PR_GET_DUMPABLE: i32 = 3;
    const PR_SET_VMA: i32 = 0x53564d41; // "SVMA"
    const PR_CAPBSET_READ: i32 = 23;
    /// The highest capability number this kernel admits to, matching the
    /// `000001ffffffffff` set `sys_capget` and `/proc/<pid>/status` report.
    const CAP_LAST_CAP: u32 = 40;
    const PR_CAPBSET_DROP: i32 = 24;
    const PR_CAP_AMBIENT: i32 = 47;
    const PR_SET_PTRACER: i32 = 42;
    const PR_GET_KEEPCAPS: i32 = 7;
    const PR_SET_KEEPCAPS: i32 = 8;

    if let Some(result) = crate::seccomp::prctl(option, arg2, arg3, arg4, arg5) {
        return result;
    }
    match option {
        PR_SET_NAME => {
            // Set process name (up to 16 chars including null)
            if arg2 != 0 && validate_user_ptr(arg2, 16) {
                let mut name_bytes = [0u8; 16];
                if copy_from_user(&mut name_bytes, arg2).is_err() {
                    return EFAULT;
                }
                let end = name_bytes.iter().position(|&b| b == 0).unwrap_or(16);
                if let Ok(name) = core::str::from_utf8(&name_bytes[..end]) {
                    // Build the String outside the IRQ-masked closure; only the
                    // move (and the old name's drop) happens inside.
                    let new_name = alloc::string::String::from(name);
                    akuma_exec::process::with_current_process(|p| p.image.lock().name = new_name);
                }
            }
            0
        }
        PR_GET_NAME => {
            // Get process name
            if arg2 != 0 && validate_user_ptr(arg2, 16)
                && let Some(proc) = akuma_exec::process::current_process_shared() {
                    let img = proc.image.lock();
                    let name = img.name.as_bytes();
                    let len = name.len().min(15);
                    let mut kernel_buf = [0u8; 16];
                    kernel_buf[..len].copy_from_slice(&name[..len]);
                    drop(img);
                    if copy_to_user(arg2, &kernel_buf).is_err() {
                        return EFAULT;
                    }
                }
            0
        }
        PR_SET_PDEATHSIG => {
            // Sent by `reparent_children_to` when the parent exits (`bwrap --die-with-parent`). It was accepted and
            // ignored, so every glycin loader outlived the kiosk that started it.
            if arg2 > 64 {
                return EINVAL;
            }
            akuma_exec::process::with_current_process(|p| p.pdeathsig.store(arg2 as u32, Ordering::Relaxed));
            0
        }
        PR_SET_DUMPABLE | PR_SET_VMA => {
            // Accept but ignore these settings
            0
        }
        PR_GET_PDEATHSIG => {
            let sig = akuma_exec::process::with_current_process(|p| p.pdeathsig.load(Ordering::Relaxed)).unwrap_or(0);
            if arg2 == 0 || !validate_user_ptr(arg2, 4) {
                return EFAULT;
            }
            if write_user_val(arg2, &(sig as i32)).is_err() {
                return EFAULT;
            }
            0
        }
        PR_GET_DUMPABLE => {
            // Return 1 (dumpable)
            1
        }
        PR_CAPBSET_READ => {
            // We hold every capability, so the answer is 1 — but only for a
            // capability that *exists*. Linux rejects an out-of-range index with
            // EINVAL, and that rejection is load-bearing: util-linux's
            // `cap_last_cap()` falls back to probing this option when
            // `/proc/sys/kernel/cap_last_cap` is unreadable, so an unconditional
            // 1 makes it conclude CAP_LAST_CAP is INT_MAX. `setpriv --dump` then
            // iterates ~2.1 billion capability indices per capability set —
            // ~13 minutes of pure prctl spin each, which is indistinguishable
            // from a hang. That is what parks `redis:alpine`'s entrypoint, whose
            // `has_cap()` is `setpriv -d | grep -q 'Capability bounding set:…'`
            // (docs/archive/DEVBOX_ISSUES.md Issue 15).
            if arg2 > u64::from(CAP_LAST_CAP) {
                return EINVAL;
            }
            1
        }
        PR_CAPBSET_DROP => {
            // Accept but ignore capability operations
            0
        }
        PR_CAP_AMBIENT => {
            // The ambient set is empty and stays empty; raising into it is a
            // no-op. `PR_CAP_AMBIENT_IS_SET` is a query over a capability
            // number, though, so it inherits `PR_CAPBSET_READ`'s range rule —
            // `setpriv --dump` walks 0..=cap_last_cap() through this option, and
            // answering 0 for every integer is the second half of the spin
            // described above.
            const PR_CAP_AMBIENT_IS_SET: u64 = 1;
            if arg2 == PR_CAP_AMBIENT_IS_SET && arg3 > u64::from(CAP_LAST_CAP) {
                return EINVAL;
            }
            0
        }
        PR_SET_PTRACER => {
            // Accept but ignore - allows process to be traced by specific PID
            0
        }
        // `PR_SET_KEEPCAPS` / `PR_GET_KEEPCAPS`. Real, not accepted-and-ignored:
        // util-linux `setpriv` sets it, then changes the uid *before* the gid,
        // and the kept capability is what lets `setresgid`/`setgroups` through
        // afterwards. Ignoring it failed `redis:alpine`'s entrypoint with exit
        // 127 at `setresgid` (`akuma_isolation::creds`, DEVBOX_ISSUES Issue 15).
        PR_SET_KEEPCAPS => {
            if arg2 > 1 {
                return EINVAL;
            }
            if let Some(p) = akuma_exec::process::current_process_shared() {
                p.creds.update(|c| c.set_keep_caps(arg2 == 1));
            }
            0
        }
        PR_GET_KEEPCAPS => u64::from(akuma_exec::process::current_creds().keep_caps()),
        _ => {
            if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
                akuma_primitives::tprint!(128, "[prctl] unsupported option={} arg2={:#x} arg3={:#x} arg4={:#x} arg5={:#x}\n",
                option, arg2, arg3, arg4, arg5);
            }
            0
        }
    }
}
