use super::*;

// `stack_t` (declared identically inside both arms of `sys_sigaltstack`), the
// `siginfo_t` prefix `rt_sigtimedwait` fills, and the kernel's `struct
// sigaction` moved to `akuma-syscalls-linux` on 2026-08-27, taking their
// layout assertions with them. `StackT`/`Siginfo`/`KernelSigaction` arrive
// through `use super::*`; only the two handler sentinels are named here.
use akuma_syscalls_linux::signal::{SIG_DFL, SIG_IGN};

/// Read ppoll/epoll_pwait's direct sigset pointer after checking its wire size.
pub(super) fn read_wait_mask(ptr: UserAddr, size: u64) -> Result<Option<u64>, Errno> {
    let Some(addr) = akuma_syscalls_poll::sigmask::address([ptr.get(), size])? else { return Ok(None) };
    let mut mask = 0u64;
    read_user_into(&mut mask, addr)?;
    Ok(Some(mask))
}

/// Run a wait with a temporary signal mask, using sigsuspend's saved-mask slot.
///
/// The mask stays effective through the interrupted syscall's delivery, and
/// sigreturn restores the original one.
/// All other outcomes restore here, including user-copy/validation errors.
pub(super) fn with_wait_mask(mask: Option<u64>, wait: impl FnOnce() -> SysResult) -> SysResult {
    let Some(mask) = mask else { return wait() };
    let state = akuma_syscalls_signal::WaitMask::new(akuma_exec::threading::thread_signal_mask(), mask);
    akuma_exec::threading::set_restore_sigmask(state.saved);
    akuma_exec::threading::set_thread_signal_mask(state.effective);
    let result = wait();
    let pending = akuma_exec::threading::pending_signals_raw(akuma_exec::threading::current_thread_id());
    if !state.defer_restore(result == Err(Errno::EINTR), pending)
        && let Some(saved) = akuma_exec::threading::take_restore_sigmask()
    {
        akuma_exec::threading::set_thread_signal_mask(saved);
    }
    result
}

pub(super) fn sys_rt_sigaction(sig: u32, act_ptr: UserAddr, oldact_ptr: UserAddr, sigsetsize: usize) -> u64 {
    let act_ptr = act_ptr.get() as usize;
    let oldact_ptr = oldact_ptr.get() as usize;
    if sig == 0 || sig as usize > akuma_exec::process::MAX_SIGNALS { return EINVAL; }
    if sig == 9 || sig == 19 { return EINVAL; }
    let sigset_ok = sigsetsize == 8;

    let proc = match akuma_exec::process::current_process_shared() {
        Some(p) => p,
        None => return ENOSYS,
    };

    let idx = (sig - 1) as usize;

    if oldact_ptr != 0 && validate_user_ptr(oldact_ptr as u64, 32) {
        let actions = proc.signal_actions.actions.lock();
        let old = &actions[idx];
        let handler_val = match old.handler {
            akuma_exec::process::SignalHandler::Default => SIG_DFL,
            akuma_exec::process::SignalHandler::Ignore => SIG_IGN,
            akuma_exec::process::SignalHandler::UserFn(addr) => addr,
        };
        let out = KernelSigaction {
            sa_handler: handler_val,
            sa_flags: old.flags,
            sa_restorer: old.restorer,
            sa_mask: if sigset_ok { old.mask } else { 0 },
        };
        if write_user_val_with(oldact_ptr as u64, &out, Prefault::No).is_err() {
            return EFAULT;
        }
    }

    if act_ptr != 0 && validate_user_ptr(act_ptr as u64, 32) {
        let mut sa = KernelSigaction::default();
        if read_user_into(&mut sa, act_ptr as u64).is_err() {
            return EFAULT;
        }
        let handler = match sa.sa_handler {
            SIG_DFL => akuma_exec::process::SignalHandler::Default,
            SIG_IGN => akuma_exec::process::SignalHandler::Ignore,
            addr => akuma_exec::process::SignalHandler::UserFn(addr),
        };
        let mut actions = proc.signal_actions.actions.lock();
        actions[idx] = akuma_exec::process::SignalAction {
            handler,
            flags: sa.sa_flags,
            mask: if sigset_ok { sa.sa_mask } else { 0 },
            restorer: sa.sa_restorer,
        };
    }

    0
}

/// Does signal `sig` terminate the process by default (no installed handler)?
///
/// Linux's disposition table: every signal terminates except the ones whose
/// default is to ignore (`SIGCHLD` 17, `SIGURG` 23, `SIGWINCH` 28) or to stop or
/// continue (`SIGCONT` 18, `SIGSTOP` 19, `SIGTSTP` 20, `SIGTTIN` 21, `SIGTTOU`
/// 22 — no job control here, so a stop is a no-op rather than a kill). That
/// includes `SIGUSR1`/`SIGUSR2` and the real-time signals 32..=64.
///
/// Until 2026-11-04 this left out `SIGUSR1`/`SIGUSR2` and the real-time range,
/// because `sys_tkill` made an *unattributable* target's handler `Default` and
/// then ran the default action on the **caller**, so the self-host build's
/// `SIGUSR1` storm killed `rustc` the day they were added. `sys_tkill` now
/// attributes or drops, and acts on the target's group, never the caller's
/// (`docs/archive/SIGNAL_FATAL_DEFAULT_LINUX.md`).
///
/// The table is `akuma_syscalls_signal::fatal_by_default` (host-tested).
#[must_use]
pub fn signal_is_fatal_default(sig: u32) -> bool {
    akuma_syscalls_signal::fatal_by_default(u64::from(sig))
}

/// rt_sigprocmask - change the signal mask
/// how: SIG_BLOCK (0), SIG_UNBLOCK (1), SIG_SETMASK (2)
/// set: pointer to new signal mask
/// oldset: pointer to store old signal mask
/// sigsetsize: size of signal set (must be 8)
pub(super) fn sys_rt_sigprocmask(how: u32, set_ptr: UserAddr, oldset_ptr: UserAddr, sigsetsize: usize) -> u64 {
    let set_ptr = set_ptr.get();
    let oldset_ptr = oldset_ptr.get();
    if sigsetsize != 8 {
        return EINVAL;
    }

    // POSIX signal masks are PER-THREAD. Operate on the calling thread's mask,
    // not a process-shared field (which CLONE_THREAD siblings would all share via
    // the owner PID) — docs/SIGNAL_DELIVERY_FORKTEST_EVIDENCE.md §D.
    let cur = akuma_exec::threading::thread_signal_mask();

    // Return old mask if requested
    if oldset_ptr != 0 && write_user_val(oldset_ptr, &cur).is_err() {
        return EFAULT;
    }

    // Apply new mask if provided
    if set_ptr != 0 {
        let mut new_mask: u64 = 0;
        if read_user_into(&mut new_mask, set_ptr).is_err() {
            return EFAULT;
        }

        // The algebra (SIGKILL/SIGSTOP cannot be blocked; an unknown `how` is EINVAL) is
        // `akuma-syscalls-signal`'s, shared with the taoxichuan kernel.
        let Ok(updated) = akuma_syscalls_signal::procmask(u64::from(how), cur, Some(new_mask), sigsetsize as u64) else {
            return EINVAL;
        };
        akuma_exec::threading::set_thread_signal_mask(updated);
    }

    0
}

/// `rt_sigpending(set, sigsetsize)`: the signals pending for the calling thread
/// that its mask blocks (Linux's `do_sigpending`: pending, both the thread's and
/// the process's, AND blocked; Akuma pends every signal on a thread). A
/// `sigsetsize` above 8 is `EINVAL`; a smaller one gets that many bytes, as on
/// Linux.
pub(super) fn sys_rt_sigpending(set_ptr: UserAddr, sigsetsize: usize) -> u64 {
    let set_ptr = set_ptr.get();
    if sigsetsize > 8 {
        return EINVAL;
    }
    let tid = akuma_exec::threading::current_thread_id();
    let set = akuma_exec::threading::pending_signals_raw(tid) & akuma_exec::threading::thread_signal_mask();
    let bytes = set.to_le_bytes();
    for (i, b) in bytes[..sigsetsize].iter().enumerate() {
        if write_user_val(set_ptr.wrapping_add(i as u64), b).is_err() {
            return EFAULT;
        }
    }
    0
}

/// rt_sigsuspend - atomically install `mask`, wait until a signal is delivered
/// (handler runs or the process is terminated), then restore the previous mask.
/// Always returns -EINTR; it never returns 0 (POSIX).
///
/// Mechanism: install the suspend mask, arm the restore-sigmask so the woken
/// signal's frame saves the *original* mask as `uc_sigmask` (rt_sigreturn then
/// restores it — see exceptions.rs / threading::set_restore_sigmask). Block until
/// a signal not blocked by the suspend mask is pending, then return EINTR so the
/// syscall-return path delivers it. SIGKILL/SIGSTOP are never blocked.
pub(super) fn sys_rt_sigsuspend(mask_ptr: UserAddr, sigsetsize: usize) -> u64 {
    let mask_ptr = mask_ptr.get();
    if sigsetsize != 8 {
        return EINVAL;
    }
    let mut new_mask: u64 = 0;
    if read_user_into(&mut new_mask, mask_ptr).is_err() {
        return EFAULT;
    }
    suspend_until_signal(new_mask)
}

/// `pause(2)` — [`sys_rt_sigsuspend`] with the mask the thread already has.
///
/// # Why this is a syscall here and not a libc wrapper
///
/// Like `alarm`, `pause` is an **x86-only** number (34) with no asm-generic
/// sibling: musl emits the raw syscall where `SYS_pause` is defined and falls
/// back to `ppoll(0, 0, 0, 0)` where it is not. So the AArch64 kernel has
/// never seen it and the amd64 kernel answered `ENOSYS` to every `pause()`
/// until 2026-09-12 — which made `alarm(n); pause();`, the oldest idiom in
/// POSIX and the reason `alarm` exists, return immediately with `ENOSYS`
/// instead of waiting. Found by `/probes/clockprobe`'s rung 8 while landing
/// C3: `alarm` was armed correctly and the probe never waited to see it fire.
///
/// Arming the restore-sigmask with the mask that is already installed is a
/// deliberate no-op rather than a special case — it keeps one wait loop, and
/// what `rt_sigreturn` then restores is the mask the thread had.
#[must_use]
pub fn sys_pause() -> u64 {
    suspend_until_signal(akuma_exec::threading::thread_signal_mask())
}

/// The wait both spellings do: install `new_mask`, block until a signal it
/// does not block is pending, return `EINTR` so the syscall-return path
/// delivers it.
fn suspend_until_signal(new_mask: u64) -> u64 {
    let force_bits = (1u64 << 8) | (1u64 << 18); // SIGKILL(9), SIGSTOP(19) — unblockable
    let suspend_mask = new_mask & !force_bits;
    let saved_mask = akuma_exec::threading::thread_signal_mask();

    // Arm restore-sigmask BEFORE installing the suspend mask so a signal racing in
    // restores `saved_mask`, then install the temporary mask.
    akuma_exec::threading::set_restore_sigmask(saved_mask);
    akuma_exec::threading::set_thread_signal_mask(suspend_mask);

    let slot = akuma_exec::threading::current_thread_id();
    loop {
        // A signal that the suspend mask does not block (or an unblockable one) is
        // pending → wake. Delivery itself happens at syscall return.
        let pending = akuma_exec::threading::pending_signals_raw(slot);
        if pending & (!suspend_mask | force_bits) != 0 {
            // Leave the restore-sigmask armed for try_deliver_signal to consume.
            return EINTR;
        }
        // A group exit (amd64 `thread::drain`, AArch64 `kill_thread_group`) asks this thread
        // to leave with a deferred kill request, not a signal: it pends nothing, so the check
        // above never sees it, and without this the loop re-parks forever. `drain` then gave
        // up on a thread parked in `pause()` and the reaper freed the space it stood in
        // (`docs/archive/AKUMA_PAUSE_IGNORES_GROUP_EXIT.md`). Not consumed here: the
        // syscall-return path that takes it is what ends the thread.
        if akuma_exec::threading::has_pending_kill(slot) {
            if let Some(m) = akuma_exec::threading::take_restore_sigmask() {
                akuma_exec::threading::set_thread_signal_mask(m);
            }
            return EINTR;
        }
        if akuma_exec::process::is_current_interrupted() {
            // Woken without a deliverable signal (spurious / external interrupt):
            // no frame will be built to consume the restore-mask, so undo it
            // ourselves and restore the original mask before returning.
            if let Some(m) = akuma_exec::threading::take_restore_sigmask() {
                akuma_exec::threading::set_thread_signal_mask(m);
            }
            return EINTR;
        }
        // Sleep in short slices so a wake (pend_signal_for_thread wakes the waker)
        // or interrupt is observed promptly.
        let now = akuma_primitives::clock::uptime_us();
        akuma_exec::threading::schedule_blocking(now + 10_000);
    }
}

/// sigaltstack - set/get alternate signal stack
/// ss: pointer to new stack_t structure
/// old_ss: pointer to store old stack_t structure
pub(super) fn sys_sigaltstack(ss_ptr: UserAddr, old_ss_ptr: UserAddr) -> u64 {
    let ss_ptr = ss_ptr.get();
    let old_ss_ptr = old_ss_ptr.get();
    // stack_t structure:
    // void *ss_sp;     // Base address of stack (8 bytes)
    // int ss_flags;    // Flags (4 bytes)
    // size_t ss_size;  // Size of stack (8 bytes)
    const SS_DISABLE: i32 = 2;

    let slot = akuma_exec::threading::current_thread_id();

    // Return old stack if requested
    if old_ss_ptr != 0 {
        let (sp, size, flags) = akuma_exec::threading::get_sigaltstack(slot);
        let out = StackT { sp, flags, _pad: 0, size };
        if write_user_val(old_ss_ptr, &out).is_err() {
            return EFAULT;
        }
    }

    // Set new stack if provided
    if ss_ptr != 0 {
        let mut ss = StackT { sp: 0, flags: 0, _pad: 0, size: 0 };
        if read_user_into(&mut ss, ss_ptr).is_err() {
            return EFAULT;
        }

        // SS_DISABLE disables the alternate stack
        if ss.flags & SS_DISABLE != 0 {
            akuma_exec::threading::set_sigaltstack(slot, 0, 0, SS_DISABLE);
        } else {
            // Minimum stack size check (MINSIGSTKSZ = 2048 on most systems)
            if ss.size < 2048 {
                return ENOMEM;
            }
            akuma_exec::threading::set_sigaltstack(slot, ss.sp, ss.size, ss.flags);
        }
    }

    0
}

/// `rt_sigtimedwait` — synchronously wait for queued signals.
///
/// rt_sigtimedwait - synchronously wait for queued signals
/// set: signals to wait for
/// info: pointer to siginfo_t structure (ignored for now)
/// timeout: pointer to timespec structure
/// sigsetsize: size of signal set (must be 8)
pub fn sys_rt_sigtimedwait(set_ptr: UserAddr, info_ptr: UserAddr, timeout_ptr: UserAddr, sigsetsize: usize) -> SysResult {
    let set_ptr = set_ptr.get();
    let info_ptr = info_ptr.get();
    let timeout_ptr = timeout_ptr.get();
    if sigsetsize != 8 {
        return Err(Errno::EINVAL);
    }

    let _proc = match akuma_exec::process::current_process_shared() {
        Some(p) => p,
        None => return Err(Errno::ENOSYS),
    };

    let mut wait_mask: u64 = 0;
    // `read_user_into` reports a POSITIVE errno — see `flat` in mod.rs. `?` here
    // would return a success-looking 14.
    if read_user_into(&mut wait_mask, set_ptr).is_err() {
        return Err(Errno::EFAULT);
    }

    // A NULL timeout is `rt_sigtimedwait`'s "wait forever", which this loop
    // spells as a `u64::MAX` deadline rather than a separate flag.
    let timeout_us = time::read_timeout_us(UserAddr::new(timeout_ptr))?.unwrap_or(u64::MAX);

    let start_time = akuma_primitives::clock::uptime_us();

    loop {
        // Check for pending signals.  We pass ~wait_mask to take_pending_signal
        // because take_pending_signal takes a mask of BLOCKED signals, but
        // rt_sigtimedwait waits for the signals in wait_mask (so anything NOT
        // in wait_mask is effectively "blocked" for this wait).
        if let Some(sig) = akuma_exec::threading::take_pending_signal(!wait_mask) {
            // Fill siginfo if requested (minimal implementation)
            if info_ptr != 0 {
                let info = Siginfo { si_signo: sig as i32, si_errno: 0, si_code: 0, _pad: [0; 29] };
                let _ = write_user_val(info_ptr, &info);
            }
            return Ok(u64::from(sig));
        }

        let now = akuma_primitives::clock::uptime_us();
        let elapsed = now.saturating_sub(start_time);
        if timeout_ptr != 0 && elapsed >= timeout_us {
            return Err(Errno::EAGAIN); // Timeout
        }

        if akuma_exec::process::should_interrupt_blocking_syscall() {
            return Err(Errno::EINTR);
        }

        // Sleep until next tick or timeout
        let deadline = if timeout_ptr != 0 {
            start_time + timeout_us
        } else {
            u64::MAX
        };
        
        // Cap sleep to 10ms to keep system responsive
        let sleep_deadline = deadline.min(now + 10_000);
        akuma_exec::threading::schedule_blocking(sleep_deadline);
    }
}

/// The errno for a refused signal: `ESRCH` for a target outside the caller's
/// reach (it must look absent), `EPERM` for another uid's process.
pub fn deny_errno(e: akuma_exec::process::SignalDeny) -> u64 {
    match e {
        akuma_exec::process::SignalDeny::Invisible => ESRCH,
        akuma_exec::process::SignalDeny::Forbidden => EPERM,
    }
}

/// [`check_signal`](akuma_exec::process::check_signal) for a thread id. A tid
/// with no owning process (a kernel thread) is reachable only from the host.
pub fn check_signal_tid(slot: usize) -> Result<(), akuma_exec::process::SignalDeny> {
    match akuma_exec::process::find_pid_by_thread(slot) {
        Some(pid) => akuma_exec::process::check_signal_pid(pid),
        None if super::caller_box_and_pid().0 == 0 => Ok(()),
        None => Err(akuma_exec::process::SignalDeny::Invisible),
    }
}

/// `tkill(2)`, for both kernels (one copy since 2026-11-11; the x86 kernels had
/// their own in `akuma-syscalls-glue-amd64::kill` until then).
///
/// Every signal is **pended**, never acted on here: what to do is
/// `akuma_syscalls_signal::tkill_action`'s (host-tested; its doc has the rules and
/// why no fatal default runs inside `tkill` any more), and a fatal one is carried
/// out by the target's own return to user mode — `apply_default_signal_action` on
/// AArch64, `signal::deliver_pending` on amd64 — which is the only place each
/// kernel knows how a thread leaves user mode.
///
/// **Not `ProcessChannel::interrupted`.** That flag is the Ctrl-C sledgehammer:
/// glue's dispatch prologue reads it on every syscall and ends the process with
/// `EINTR`, `SA_RESTART`- and disposition-blind. Setting it from here made
/// `raise(3)` fail: musl's `raise` is block-all / `tgkill` / restore, and the
/// `EINTR` landed on the restore, leaving the signal blocked for good. The
/// per-thread `EINTR` decision is `interrupt_thread`'s, taken only for a signal
/// that will act.
pub fn sys_tkill(tid: u32, sig: u32) -> u64 {
    // A user tid names a slot through `user_tid` (the identity unless `linux-tid`).
    match akuma_exec::process::user_tid::slot(tid) {
        Some(slot) => tkill_slot(slot, sig),
        None => ESRCH,
    }
}

/// [`sys_tkill`] on a kernel thread slot.
fn tkill_slot(slot: usize, sig: u32) -> u64 {
    use akuma_syscalls_signal::{Disposition, TkillAction};
    if let Err(e) = check_signal_tid(slot) {
        return deny_errno(e);
    }
    if sig == 0 { return 0; }
    if sig as usize > akuma_exec::process::MAX_SIGNALS { return EINVAL; }
    if slot >= akuma_exec::threading::MAX_THREADS { return ESRCH; }

    if akuma_config::TRACE_TKILL {
        akuma_primitives::safe_print!(128, "[signal] tkill(slot={}, sig={}) from slot={}\n",
            slot, sig, akuma_exec::threading::current_thread_id());
    }

    // Handler is process-wide (sigaction); the mask is PER-THREAD — read the
    // *target* thread's mask (docs/SIGNAL_DELIVERY_FORKTEST_EVIDENCE.md §D).
    // A tid with no process (a kernel thread `check_signal_tid` let the host
    // reach) or a process already gone is `None`, and the decision drops it.
    let target_mask = akuma_exec::threading::thread_signal_mask_of(slot);
    let target = akuma_exec::process::find_pid_by_thread(slot)
        .and_then(akuma_exec::process::lookup_process_shared)
        .map(|proc| match proc.signal_actions.actions.lock()[(sig - 1) as usize].handler {
            akuma_exec::process::SignalHandler::Ignore => Disposition::Ignore,
            akuma_exec::process::SignalHandler::Default => Disposition::Default,
            akuma_exec::process::SignalHandler::UserFn(_) => Disposition::Handler,
        });
    let action = akuma_syscalls_signal::tkill_action(u64::from(sig), target, target_mask);

    if akuma_config::TRACE_TKILL {
        akuma_primitives::safe_print!(128, "[signal]   tkill target={:?} mask={:#x} -> {:?}\n",
            target, target_mask, action);
    }

    // The decision above and the effect below are not atomic, and `slot` is a number the caller supplied. The incarnation
    // recorded when the slot was registered (`registered_thread_ref`) lets the effect run through `ThreadRef::with_live`: a
    // slot recycled since is refused (the call reports success, as it would for a thread that had just exited). A slot with
    // no recorded incarnation (registered through a path that did not mint one) keeps the old bare-slot behaviour.
    let act = |f: &dyn Fn(usize)| match akuma_exec::process::registered_thread_ref(slot) {
        Some(r) => {
            let _ = r.with_live(f);
        }
        None => f(slot),
    };
    match action {
        TkillAction::Drop => {}
        TkillAction::Pend => act(&|s| akuma_exec::threading::pend_signal_for_thread(s, sig)),
        TkillAction::PendInterrupt => act(&|s| {
            // The interrupt bit first, then the pend (which wakes the slot): a
            // park that finds no `UserFn` handler re-parks unless the bit is
            // already up when it re-checks.
            akuma_exec::process::interrupt_thread(s);
            akuma_exec::threading::pend_signal_for_thread(s, sig);
        }),
    }
    0
}

/// `tgkill(tgid, tid, sig)`: `tkill`, with the thread required to be in `tgid`.
///
/// POSIX/Linux: if `tid` names a live thread whose thread-group id
/// is not `tgid`, fail with ESRCH (prevents mis-delivery to a recycled tid that
/// now lives in a different process). If the thread isn't known we fall through
/// to `tkill`'s own handling (best-effort, matches the old behavior for kernel
/// threads with no owning process). See docs/AKUMA_SELF_HOSTING.md §7k.5.
pub fn sys_tgkill(tgid: u32, tid: u32, sig: u32) -> u64 {
    let Some(slot) = akuma_exec::process::user_tid::slot(tid) else { return ESRCH };
    if let Some(pid) = akuma_exec::process::find_pid_by_thread(slot)
        && let Some(proc) = akuma_exec::process::lookup_process_shared(pid)
        && proc.tgid != tgid
    {
        return ESRCH;
    }
    tkill_slot(slot, sig)
}

/// `kill(2)`, for every kernel.
///
/// One copy since 2026-11-11; it was the x86 kernels'
/// `akuma-syscalls-glue-amd64::kill` from 2026-10-09, and glue's own `proc::sys_kill`
/// served AArch64 and Akuma-private 302 until then).
///
/// **Every signal, SIGKILL included, is pended on the target's thread group and
/// its waits interrupted** (`pend_signal_to_group`); each thread takes it at its
/// own next return to user mode, and a fatal one exits there. A thread spinning in
/// user code is reached by the timer interrupt's return on both kernels. The old
/// AArch64 SIGKILL — `kill_thread_group` + `kill_process_with_signal`, marking the
/// victims' slots `TERMINATED` **from the killer's core** — is what the amd64 kernel
/// could not survive (2 s per `kill -9` of a threaded process, leaked rows, two
/// hard hangs: `docs/archive/AKUMA_AMD64_SIGKILL_NATIVE_PATH.md`); it stays only
/// under `deliver_signal`, for the terminal's `^C` path.
///
/// Targets follow Linux: `pid > 0` one process, `0` the caller's group, `-1`
/// everyone but init and the caller's group, `pid < -1` the group `-pid`. Glue's
/// previous copy refused every one of the group forms (`EPERM`, or `ESRCH` for a
/// negative pid read as a huge `u32`). Group delivery walks the process table once
/// into a fixed array — no `Vec` on a path that runs while the machine is in
/// trouble — and addresses each thread group through its leader, so a thread's own
/// row (`pid != tgid`) is never a second delivery to the same group.
#[must_use]
pub fn sys_kill(pid: u64, sig: u64) -> u64 {
    use akuma_exec::process::{kill_target, pend_signal_to_group, KillTarget};
    if sig as usize > akuma_exec::process::MAX_SIGNALS {
        return EINVAL;
    }
    let sig = sig as u32;
    // `pid_t` is 32 bits in a 64-bit register: `kill(-53, 9)` arrives as
    // `0xffff_ffff_ffff_ffcb`, and the truncation is what recovers `-53`.
    let target = kill_target((pid as u32).cast_signed());
    match target {
        KillTarget::Pid(target) => {
            // init is not a target (`EPERM`).
            if target == 1 && sig != 0 {
                return EPERM;
            }
            // Box, then uid — before the `sig == 0` probe, so probing cannot
            // find a process in a box the caller cannot see. A pid with no
            // process is `Invisible`, i.e. `ESRCH`.
            if let Err(e) = akuma_exec::process::check_signal_pid(target) {
                return deny_errno(e);
            }
            if sig == 0 {
                return 0;
            }
            if akuma_config::SYSCALL_DEBUG_INFO_ENABLED || akuma_config::SYSCALL_DEBUG_NET_ENABLED {
                akuma_primitives::tprint!(96, "[signal] kill(pid={}, sig={})\n", target, sig);
            }
            if pend_signal_to_group(target, sig) { 0 } else { ESRCH }
        }
        KillTarget::OwnGroup | KillTarget::Group(_) | KillTarget::All => {
            let me = akuma_exec::process::current_process_shared();
            let (my_tgid, my_pgid) = me.map_or((0, 0), |p| (p.tgid, p.pgid.get()));
            let group = match target {
                KillTarget::Group(g) => Some(g),
                KillTarget::OwnGroup => Some(my_pgid),
                _ => None,
            };
            // Leaders only (`pid == tgid`): one delivery per thread group.
            // Fixed array — the callback runs with IRQs disabled and may not
            // allocate.
            let mut targets = [0u32; akuma_exec::process::MAX_PROCESSES];
            let mut count = 0usize;
            akuma_exec::process::for_each_process(|p| {
                if p.pid != p.tgid || count >= targets.len() {
                    return;
                }
                let wanted = match group {
                    Some(g) => p.pgid.get() == g,
                    // `kill(-1)`: everything but init and the caller's group.
                    None => p.pid > 1 && p.tgid != my_tgid,
                };
                if wanted {
                    targets[count] = p.pid;
                    count += 1;
                }
            });
            // Filter outside the callback (it runs IRQs-off; `check_signal`
            // takes the box-registry lock). Linux's rule for a group or
            // `kill(-1)`: signal every member you may, succeed if that was at
            // least one, else EPERM if something was only refused by uid and
            // ESRCH if nothing reachable existed. Without it, `kill(-1, 9)`
            // from inside a box killed every process on the machine.
            let (mut sent, mut forbidden) = (0usize, false);
            for &t in &targets[..count] {
                match akuma_exec::process::check_signal_pid(t) {
                    Ok(()) => {
                        if sig != 0 {
                            pend_signal_to_group(t, sig);
                        }
                        sent += 1;
                    }
                    Err(akuma_exec::process::SignalDeny::Forbidden) => forbidden = true,
                    Err(akuma_exec::process::SignalDeny::Invisible) => {}
                }
            }
            if sent > 0 {
                0
            } else if forbidden {
                EPERM
            } else {
                ESRCH
            }
        }
    }
}

/// Helper for other syscalls (like pipe write) to send SIGPIPE
pub fn send_sigpipe() {
    // SIGPIPE is signal 13
    tkill_slot(akuma_exec::threading::current_thread_id(), 13);
}
