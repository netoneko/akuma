use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use spinning_top::Spinlock;

use crate::process::types::{Pid, ProcessState, SignalAction, MAX_SIGNALS};
use crate::process::table;
use crate::process::channel::remove_channel;
use crate::process::children::lookup_process_shared;
use crate::process::cleanup_process_fds;
use crate::process::lifecycle::LifecycleGuard;
use crate::threading;

/// Shared signal action table for CLONE_SIGHAND semantics.
///
/// When threads are created with CLONE_THREAD (pthreads), they share this table
/// via Arc — matching Linux CLONE_SIGHAND behavior. Fork/Spawn creates a fresh table.
pub struct SharedSignalTable {
    pub actions: Spinlock<[SignalAction; MAX_SIGNALS]>,
    /// Some thread of this group has begun the group's exit (Linux's
    /// `SIGNAL_GROUP_EXIT`, which lives in the same shared `signal_struct`).
    /// Only `CLONE_THREAD` shares this table, so "the table" is "the group".
    group_exit: AtomicBool,
    /// How the group is ending, once that is decided by something other than
    /// the leader's own exit: [`GroupExit`] encoded, 0 for none.
    group_exit_status: AtomicU32,
}

/// How a thread group is ending, recorded on the group's [`SharedSignalTable`] so every thread
/// of it reads the same answer.
///
/// Set when the decision is made by a thread that is not the one whose exit ends the group: a
/// sibling's `exit_group(code)`, or a sibling's death by a default-action signal (Linux's
/// `do_group_exit`, which fixes the group's status at the signal that started it and does not
/// consult handlers). Each thread takes it at its next return to user mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupExit {
    /// `exit_group(code)`: the low byte is the status.
    Code(u8),
    /// Death by this signal.
    Signal(u32),
}

impl GroupExit {
    /// Set on a [`GroupExit::Code`] word; a [`GroupExit::Signal`] word has bit 31 set instead,
    /// so the two never collide and 0 stays "none".
    const CODE: u32 = 0x4000_0000;
    const SIGNAL: u32 = 0x8000_0000;

    const fn encode(self) -> u32 {
        match self {
            Self::Code(code) => Self::CODE | code as u32,
            Self::Signal(sig) => Self::SIGNAL | (sig & 0xff),
        }
    }

    const fn decode(word: u32) -> Option<Self> {
        if word & Self::SIGNAL != 0 {
            Some(Self::Signal(word & 0xff))
        } else if word & Self::CODE != 0 {
            Some(Self::Code((word & 0xff) as u8))
        } else {
            None
        }
    }
}

impl SharedSignalTable {
    pub fn new() -> Self {
        Self {
            actions: Spinlock::new([SignalAction::default(); MAX_SIGNALS]),
            group_exit: AtomicBool::new(false),
            group_exit_status: AtomicU32::new(0),
        }
    }

    /// Begin the group's exit: every thread of it should leave user mode at its next chance.
    /// Unlike [`Self::claim_group_exit`], any number of callers may.
    pub fn begin_group_exit(&self) {
        self.group_exit.store(true, Ordering::Release);
    }

    /// Has some thread of this group begun its exit?
    #[must_use]
    pub fn group_exiting(&self) -> bool {
        self.group_exit.load(Ordering::Acquire)
    }

    /// `execve` survived the siblings it stopped: the group (now one thread running a new
    /// image) is not exiting. The recorded [`GroupExit`] is kept: one set while the exec was
    /// in flight is still the group's death.
    pub fn end_group_exit_for_exec(&self) {
        self.group_exit.store(false, Ordering::Release);
    }

    /// Record how the group ends. A later record replaces an earlier one.
    pub fn set_group_exit_status(&self, how: GroupExit) {
        self.group_exit_status.store(how.encode(), Ordering::Release);
    }

    /// How the group ends, if a sibling decided it.
    #[must_use]
    pub fn group_exit_status(&self) -> Option<GroupExit> {
        GroupExit::decode(self.group_exit_status.load(Ordering::Acquire))
    }

    /// Claim the group's exit. `true` for exactly one caller per group: the
    /// thread that runs the teardown (`kill_thread_group` and the rest of
    /// `exit_group`). Every later caller must not run it too. Each teardown
    /// grace-waits for its siblings to die, so two of them in one group wait on
    /// each other for the whole `KILL_GRACE_US` (2 s). A group `SIGKILL`, pended
    /// on every thread and taken by each one at its own return to user mode,
    /// did that on every kill
    /// (`docs/archive/AKUMA_MULTIARCH_ATTEMPT_0.md` "Slice 3: signals").
    #[must_use]
    pub fn claim_group_exit(&self) -> bool {
        !self.group_exit.swap(true, Ordering::AcqRel)
    }

    /// A private copy of this table, for `fork`/`vfork`.
    ///
    /// POSIX: **`fork` inherits every signal disposition**; only `execve`
    /// resets caught handlers (see `Process::load_image`, which does that part
    /// correctly). `fork` used to hand the child a `new()` table instead —
    /// all-`Default` — silently un-installing every handler the parent had
    /// registered.
    ///
    /// That is invisible for the common `fork`+`exec` pair, because `exec`
    /// would have reset the handlers anyway, which is why it survived so long.
    /// It bites a process that forks and **stays** in the same image: a
    /// master/worker daemon. nginx installs its `SIGTERM` handler in the master
    /// before forking, so on Akuma the worker's disposition was `Default`, and
    /// the consequences ran in both directions:
    ///
    /// - `current_thread_has_pending_interrupt` only reports an interrupt for a
    ///   `UserFn` handler, so a `Default` disposition never broke the worker
    ///   out of `epoll_pwait` — `SIGTERM` sat pending indefinitely and the
    ///   worker looked immune to `kill`.
    /// - When the syscall did eventually return for an unrelated reason, the
    ///   `Default` action **terminated** the worker instead of running nginx's
    ///   graceful-shutdown handler — killing the in-flight request with it.
    ///
    /// The copy is deep by construction: `SignalAction` is `Copy`, so the child
    /// gets its own array and a later `sigaction` on either side is invisible to
    /// the other, which is exactly what `fork` (as opposed to `CLONE_SIGHAND`)
    /// requires.
    #[must_use]
    pub fn clone_for_fork(&self) -> Self {
        Self {
            actions: Spinlock::new(*self.actions.lock()),
            // A new process: a group of one, not exiting, whatever the parent's group is doing.
            group_exit: AtomicBool::new(false),
            group_exit_status: AtomicU32::new(0),
        }
    }
}

/// Kill a process by PID
///
/// Terminates the process and cleans up all associated resources:
/// - Closes all open sockets and file descriptors
/// - Removes process from process table
/// - Removes process channel
/// - Marks the thread as terminated
///
/// # Arguments
/// * `pid` - Process ID to kill
///
/// # Returns
/// * `Ok(())` if the process was successfully killed
/// * `Err(message)` if the process was not found or could not be killed
pub fn kill_process(pid: Pid) -> Result<(), &'static str> {
    // Serialize against concurrent lifecycle ops — reentrant when called from
    // `return_to_kernel`'s teardown (which already holds the lock). See
    // `process/lifecycle.rs`.
    let _lifecycle = LifecycleGuard::acquire();
    // Kill direct children first so parent-kill semantics cascade and avoid
    // leaving orphaned workers running after the parent exits.
    let child_pids: Vec<Pid> = table::collect_pids(|p| p.parent_pid.get() == pid);
    for child_pid in child_pids {
        if child_pid != pid {
            let _ = kill_process(child_pid);
        }
    }

    // Look up the process
    let proc = lookup_process_shared(pid).ok_or("Process not found")?;

    // Get thread_id before cleanup (needed for channel removal and thread termination).
    // Some synthetic test processes don't have a started thread yet; still allow
    // kill/unregister for those entries.
    // `get_live`: a recorded tid whose slot was recycled must not be interrupted, polled or terminated below. It would
    // be somebody else's thread.
    let thread_id = proc.thread_id.get_live();

    // Set the interrupt flag FIRST - this allows blocked syscalls (like accept())
    // to detect the interrupt and properly abort their sockets before we clean up.
    if thread_id.is_some() {
        // `interrupt_thread`, not `get_channel(tid).set_interrupted()` — which is
        // what this was until 2026-09-11, and which set only half of what an
        // interrupt is. `is_current_interrupted` reads a per-thread bit now
        // (`akuma_threading::THREAD_INTERRUPTED`); a site that writes the channel
        // alone raises a flag the blocked syscall does not look at.
        //
        // `with_live`: the slot cannot be recycled between the liveness check and the flag it sets.
        let _ = proc.thread_id.with_live(crate::process::interrupt_thread);

        // Yield a few times to give the blocked thread a chance to detect the interrupt.
        for _ in 0..5 {
            threading::yield_now();
        }
    }

    // Clean up all open FDs for this process
    cleanup_process_fds(proc);

    // Mark process as zombie — do NOT unregister from the table.
    // The parent's wait4 needs to find the zombie to collect exit status.
    // The zombie is reaped by on_thread_cleanup when the thread slot is recycled,
    // or by return_to_kernel if the thread reaches it.
    // (Bug #24 + #31: eager unregister caused ECHILD in wait4)
    table::with_process(pid, |p| {
        p.exited.store(true, core::sync::atomic::Ordering::Relaxed);
        p.exit_code.store(-9, core::sync::atomic::Ordering::Relaxed);
        p.state.store(ProcessState::Zombie(-9));
        p.thread_id.set(None); // prevent entry_point_trampoline from matching this zombie
    });

    // Notify the CHILD channel so the parent's wait4 unblocks, and raise
    // SIGCHLD so a shell parked in `sigsuspend` (busybox ash `wait`) wakes.
    // `publish_child_exit` is a no-op if the child already exited cleanly, so
    // a defensive `kill -9` on an already-reaped zombie does not overwrite the
    // real exit code or raise a duplicate SIGCHLD.
    crate::process::publish_child_exit(pid, -9);
    // A killed parent's children go to init, in both views of parenthood —
    // including its threads' children, which the cascade above never saw
    // (their `parent_pid` is a thread's pid, not `pid`).
    let _ = crate::process::reparent_group_children_to(pid, 1);

    // Remove and notify the thread channel, terminate the thread.
    //
    // `thread_id` was snapshotted before the five `yield_now()`s and the fd cleanup
    // above, so it can be stale by now: the target may have exited under us, had its
    // slot recycled (~10 ms cooldown) and re-claimed by an unrelated process. Acting
    // on the stale number kills an innocent thread and strands its process with no
    // thread at all. `slot_still_owned_by` re-checks the slot's current owner.
    if let Some(tid) = thread_id
        && slot_still_owned_by(tid, pid)
    {
        if let Some(channel) = remove_channel(tid) {
            channel.set_exited(-9);
        }
        threading::mark_thread_terminated(tid);
    }

    log::debug!("[kill] Killed PID {} (thread {:?})", pid, thread_id);

    Ok(())
}

/// Kill a process with a specific signal number.
/// The exit code is set to -(signal) so encode_wait_status reports the correct signal.
pub fn kill_process_with_signal(pid: Pid, sig: u32) -> Result<(), &'static str> {
    // Serialize against concurrent lifecycle ops — reentrant. See `process/lifecycle.rs`.
    let _lifecycle = LifecycleGuard::acquire();
    let proc = lookup_process_shared(pid).ok_or("Process not found")?;
    let thread_id = proc.thread_id.get_live();

    if thread_id.is_some() {
        // Both halves; see the sibling call in `kill_process`.
        let _ = proc.thread_id.with_live(crate::process::interrupt_thread);
        for _ in 0..5 {
            threading::yield_now();
        }
    }

    cleanup_process_fds(proc);

    let exit_code = -(sig as i32);
    table::with_process(pid, |p| {
        p.exited.store(true, core::sync::atomic::Ordering::Relaxed);
        p.exit_code.store(exit_code, core::sync::atomic::Ordering::Relaxed);
        p.state.store(ProcessState::Zombie(exit_code));
        p.thread_id.set(None);
    });

    // Do NOT unregister — leave zombie for wait4 to reap.

    // Notify the CHILD channel so the parent's wait4 unblocks, and raise
    // SIGCHLD (e.g. `kill -9 <child>` from a shell must wake its `wait`).
    crate::process::publish_child_exit(pid, exit_code);
    let _ = crate::process::reparent_group_children_to(pid, 1);

    // Same staleness hazard as `kill_process` — see the comment there.
    if let Some(tid) = thread_id
        && slot_still_owned_by(tid, pid)
    {
        if let Some(channel) = remove_channel(tid) {
            channel.set_exited(exit_code);
        }
        threading::mark_thread_terminated(tid);
    }

    Ok(())
}

/// Why a signal to another process was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalDeny {
    /// The target is outside every box the sender can reach. Reported as
    /// `ESRCH`: procfs already hides such a process, and `kill` must not be a
    /// way to discover it by probing pids.
    Invisible,
    /// Reachable, but owned by another uid (`EPERM`, as on Linux).
    Forbidden,
}

/// May the calling process signal `target`?
///
/// Two halves, in order. **Box first, always on:** a process may signal only
/// into its own box or a descendant, and the host reaches everything — the rule
/// `/proc` and `spawn` already enforce, which `kill` did not, so a boxed process
/// could kill anything by guessing a pid. **Then uid**, only while
/// [`akuma_isolation::dac::enforcing`]: root, or the same uid.
///
/// A kernel thread (no current process) is the host and may signal anything.
/// No allocation: the box walk runs under the registry lock in place.
pub fn check_signal(target: &super::Process) -> Result<(), SignalDeny> {
    let Some(me) = crate::process::children::current_process_shared() else {
        return Ok(());
    };
    if !akuma_isolation::box_registry::box_reaches(me.box_id, target.box_id) {
        return Err(SignalDeny::Invisible);
    }
    if akuma_isolation::dac::enforcing()
        && !akuma_isolation::dac::may_signal(&me.creds.get(), &target.creds.get())
    {
        return Err(SignalDeny::Forbidden);
    }
    Ok(())
}

/// [`check_signal`] by pid. A pid with no process is `Invisible` (`ESRCH`).
pub fn check_signal_pid(pid: Pid) -> Result<(), SignalDeny> {
    lookup_process_shared(pid).map_or(Err(SignalDeny::Invisible), check_signal)
}

/// Deliver `sig` to `pid`'s whole thread group (target + CLONE_THREAD siblings),
/// or hard-kill it if it has no live thread to interrupt. Since 2026-11-11 its
/// only caller is [`kill_foreground_group`] (Ctrl-C from a console session):
/// `kill(2)`, `tkill`/`tgkill` and `pidfd_send_signal` on every kernel pend
/// through glue's `signal::sys_kill`/`sys_tkill` instead.
///
/// Returns `true` if the process was found (delivered to a live thread, or
/// hard-killed via the fallback).
pub fn deliver_signal(pid: Pid, sig: u32) -> bool {
    let Some(proc) = lookup_process_shared(pid) else {
        return kill_process_with_signal(pid, sig).is_ok();
    };
    let l0_phys = proc.address_space.l0_phys();

    // SIGKILL (9) is unconditional — bypass signal delivery entirely. On
    // Linux, SIGKILL cannot be caught or ignored. Hard-kill the thread group.
    //
    // **AArch64 console Ctrl-C only.** No syscall reaches this any more
    // (2026-11-11, `docs/archive/AKUMA_MULTIARCH_ATTEMPT_0.md` "Slice 3:
    // signals"): `kill(2)` pends SIGKILL like any other signal, and each
    // thread takes it at its own next return to user mode. amd64 cannot
    // survive the cross-core `mark_thread_terminated` below at all
    // (`docs/archive/AKUMA_AMD64_SIGKILL_NATIVE_PATH.md`).
    if sig == 9 {
        crate::process::kill_thread_group(pid, l0_phys, -9);
        let _ = kill_process_with_signal(pid, 9);
        return true;
    }

    pend_signal_to_group(pid, sig)
}

/// Where a `kill(2)` `pid` argument points. Linux `kill(2)`:
/// `pid > 0` one process, `0` the caller's process group, `-1` every process
/// the caller may signal, `pid < -1` the group `-pid`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KillTarget {
    /// One process (thread group) by pid.
    Pid(Pid),
    /// The caller's own process group.
    OwnGroup,
    /// Every process but init and the caller.
    All,
    /// The process group with this pgid.
    Group(Pid),
}

/// Decode `kill(2)`'s `pid` argument. `pid_t` is 32-bit and arrives in a
/// 64-bit register, so the caller hands over the low 32 bits as an `i32`.
#[must_use]
pub fn kill_target(pid: i32) -> KillTarget {
    match pid {
        0 => KillTarget::OwnGroup,
        -1 => KillTarget::All,
        p if p > 0 => KillTarget::Pid(p as Pid),
        p => KillTarget::Group(p.unsigned_abs()),
    }
}

/// Can `sig`, with this disposition, change anything the target does?
///
/// `false` for a signal that is ignored, or whose default action is "ignore"
/// (`SIGCHLD`, `SIGURG`, `SIGWINCH`) with no handler installed. Such a signal
/// must not interrupt a syscall: the interrupt bit makes the *next* syscall of
/// any kind return `EINTR` from the dispatch prologue, `getuid` included, and
/// Linux never does that for a signal nobody will act on.
///
/// This was the `uid -4` bug (`docs/archive/BOX_BUILD.md` § 8). `reattach`
/// sends `SIGWINCH` to a freshly spawned child; the interrupt it raised landed
/// on the child's first syscall, busybox's `check_suid` read the `-EINTR` that
/// `getuid()` returned as a uid, and `setuid(-4)` followed. Every file a
/// container created was owned by 4294967292.
#[must_use]
pub fn signal_can_act(handler: crate::process::types::SignalHandler, sig: u32) -> bool {
    use crate::process::types::SignalHandler;
    /// Default action "ignore": `SIGCHLD`, `SIGURG`, `SIGWINCH`.
    const DEFAULT_IGNORED: [u32; 3] = [17, 23, 28];
    const SIGKILL: u32 = 9;
    const SIGSTOP: u32 = 19;
    if sig == SIGKILL || sig == SIGSTOP {
        return true;
    }
    match handler {
        SignalHandler::Ignore => false,
        SignalHandler::UserFn(_) => true,
        SignalHandler::Default => !DEFAULT_IGNORED.contains(&sig),
    }
}

/// Pend `sig` on every thread of `pid`'s thread group and interrupt their
/// blocking syscalls, so each takes the signal at its own next return to
/// userspace — handler, ignore or default action decided there, by the
/// delivery path, never here.
///
/// This is the non-SIGKILL body of [`deliver_signal`], split out so a target
/// whose fatal-signal exit runs *on the dying thread* (amd64:
/// `signal::deliver_pending` → `Next::Fatal` → the leader's `run_process`
/// epilogue) can use it for **every** signal. On such a target hard-marking a
/// slot `TERMINATED` from another core is never right: the thread is either
/// executing in ring 3 on that core, mid-syscall holding the BKL, or parked —
/// and in all three cases its own exit path is the only thing that releases
/// what it holds (its `THREADS` row, its fds' refcounts, `clear_child_tid`).
///
/// Returns `true` if the process exists (what `sys_kill` maps to `0` rather
/// than `ESRCH`), whether or not it still has a live thread to interrupt.
pub fn pend_signal_to_group(pid: Pid, sig: u32) -> bool {
    let Some(proc) = lookup_process_shared(pid) else {
        return false;
    };
    let tgid = proc.tgid;

    // The group is walked, never copied: the signalled pid's own thread first, then its siblings
    // in table order, in `table::GROUP_CHUNK`-row chunks (`for_each_sibling`). Gathering every
    // thread's slot, owner and mask into `MAX_PROCESSES` arrays first put ~10 KiB of a 32 KiB
    // kernel stack under every `kill(2)` (`docs/reference/stack-frames.md`).
    //
    // Every slot is checked with `slot_still_owned_by` before it is touched. **Drop every slot that no longer belongs to the process that recorded
    // it**, before touching any of them.
    //
    // `Process::thread_id` is a *recorded* slot number and thread slots are
    // recycled, so a signal to a process whose thread has already exited — a
    // zombie waiting to be reaped, which `lookup_process_shared` above finds
    // perfectly well — names a slot that may now be running something else
    // entirely. Both `kill_process` and `kill_process_with_signal` in this file
    // guard exactly this, at length and after being bitten by it; this path did
    // not, and the consequences are the two worst-behaved ones:
    //
    // - `interrupt_thread` on an innocent process sets the **Ctrl-C flag**,
    //   which `akuma-syscalls-glue`'s dispatch prologue reads on *every*
    //   syscall: it marks that process `Zombie(130)` and returns `EINTR`. An
    //   unrelated program dies of a signal sent to a corpse.
    // - `pend_signal_for_thread` deposits the signal on the wrong thread, which
    //   then takes it — with the new occupant's dispositions, not the intended
    //   target's.
    //
    // Found 2026-09-11 on amd64, by a probe that re-sends a signal every 50 ms
    // while polling `waitpid`: the send after the child dies but before the
    // reap is exactly this window, and one run in ~17 came back `130`.
    // `slot_still_owned_by` prints when it fires, so the next one says so.
    let target = proc.thread_id.live_ref().filter(|r| slot_still_owned_by(r.tid(), pid));

    // Only for a signal that can act (`signal_can_act`): an ignored one is still
    // pended and the thread woken, and `next_delivery` consumes it, but it must
    // not raise the bit that turns the thread's next syscall into `EINTR`.
    let handler = {
        let idx = (sig as usize).wrapping_sub(1);
        (idx < MAX_SIGNALS).then(|| proc.signal_actions.actions.lock()[idx].handler)
    };
    let interrupts = handler.is_none_or(|h| signal_can_act(h, sig));
    let interrupt = |r: threading::ThreadRef| {
        if interrupts && akuma_syscalls_signal::next_deliverable(
            akuma_syscalls_signal::bit(u64::from(sig)), threading::thread_signal_mask_of(r.tid()),
        ).is_some() {
            let _ = r.with_live(crate::process::interrupt_thread);
        }
    };
    // `pend_signal_for_thread` wakes the thread. Its interrupted flag is raised first, so when
    // it wakes and checks `is_current_interrupted()` it sees `true` rather than re-entering
    // `schedule_blocking` on a stale `false`.
    let pend = |r: threading::ThreadRef| {
        let _ = r.with_live(|tid| threading::pend_signal_for_thread(tid, sig));
    };

    // **A caught signal goes to one thread** (POSIX): the target's own if it does not block it,
    // else the first sibling that does not (`akuma_syscalls_signal::HandlerPick`). Pending it on
    // every thread ran the handler once per thread, and also cost every other thread a spurious
    // `EINTR`. SIGKILL/SIGSTOP and defaults keep the group-wide pend below: those end the group.
    if matches!(handler, Some(crate::process::types::SignalHandler::UserFn(_))) && sig != 9 && sig != 19 {
        let mut pick = akuma_syscalls_signal::HandlerPick::new(u64::from(sig));
        let mut first = None;
        let mut chosen = None;
        let mut offer = |r: threading::ThreadRef| {
            first.get_or_insert(r);
            let takes = pick.offer(threading::thread_signal_mask_of(r.tid()));
            if takes {
                chosen = Some(r);
            }
            takes
        };
        if !target.is_some_and(&mut offer) {
            for_each_sibling(pid, tgid, &mut offer);
        }
        // `HandlerPick::finish` is the chosen thread, else the first offered (all block it).
        if let Some(r) = chosen.or(first) {
            interrupt(r);
            pend(r);
        }
        return true;
    }

    // Group-wide: ALL interrupted flags first, then every pend and wake - a second walk, so no
    // thread is woken before every flag is up.
    if let Some(r) = target {
        interrupt(r);
    }
    for_each_sibling(pid, tgid, |r| {
        interrupt(r);
        false
    });
    if let Some(r) = target {
        pend(r);
    }
    for_each_sibling(pid, tgid, |r| {
        pend(r);
        false
    });

    // `true` whether or not a live thread was left: the process **exists** — that is what this
    // return value means and what `sys_kill` maps to `0`-vs-`ESRCH`. A zombie whose slot has been
    // reissued is still a process a `kill` legitimately finds; there is nothing running to interrupt.
    true
}

/// `f` for each live thread of `tgid` other than `pid`'s own, in table order, skipping a slot
/// that no longer belongs to the pid that recorded it; stops when `f` returns `true`. Works in
/// `table::GROUP_CHUNK`-row chunks so no `MAX_PROCESSES` buffer lands on the stack, and calls
/// `f` (which wakes threads) outside the table scan's IRQ mask.
fn for_each_sibling(pid: Pid, tgid: Pid, mut f: impl FnMut(threading::ThreadRef) -> bool) {
    const CHUNK: usize = table::GROUP_CHUNK;
    let mut owners = [0 as Pid; CHUNK];
    let mut refs = [threading::ThreadRef::from_raw(0); CHUNK];
    let mut from = Some(0usize);
    while let Some(start) = from {
        let mut n = 0usize;
        from = table::find_process_from(start, |i, p| {
            if p.pid == pid || p.tgid != tgid {
                return None;
            }
            let r = p.thread_id.live_ref()?;
            if n == CHUNK {
                return Some(i);
            }
            owners[n] = p.pid;
            refs[n] = r;
            n += 1;
            None
        });
        for k in 0..n {
            if slot_still_owned_by(refs[k].tid(), owners[k]) && f(refs[k]) {
                return;
            }
        }
    }
}

/// A terminal signal (`^C`, `^\\`) for the foreground group `pgid` of a terminal
/// whose session shell's group is `session_pgid`: the shell is spared, a job is not.
///
/// Sparing the leader is right while the
/// foreground group *is* the shell's ([`akuma_tty::TerminalState::spares_leader`]).
/// A job-control shell (busybox `sh -i`) instead makes each job its own group
/// and `TIOCSPGRP`s to it, and then the leader is the job — sparing it left
/// `^C` raising a signal at nobody (`[ISIG] … members=0`, found 2026-10-19 on
/// both architectures: `sleep 100` could not be interrupted).
pub fn kill_foreground_group(pgid: Pid, session_pgid: Pid, sig: u32) -> usize {
    kill_group(pgid, sig, pgid != session_pgid)
}

fn kill_group(pgid: Pid, sig: u32, include_leader: bool) -> usize {
    // Fixed array, not a `Vec`: `for_each_process`'s callback runs with IRQs
    // disabled and forbids allocation, and there can never be more than
    // `MAX_PROCESSES` matches.
    let mut targets = [0 as Pid; table::MAX_PROCESSES];
    let mut count = 0;
    table::for_each_process(|p| {
        if p.pgid.get() == pgid && (include_leader || p.pid != pgid) && count < targets.len() {
            targets[count] = p.pid;
            count += 1;
        }
    });
    for &pid in &targets[..count] {
        deliver_signal(pid, sig);
    }
    count
}

/// Does thread slot `tid` still belong to `pid`?
///
/// Thread slots are recycled (`cleanup_terminated_internal`, ~10 ms cooldown), so a
/// `thread_id` snapshotted before any yielding operation can name a slot that has
/// since been handed to an unrelated process. Terminating such a slot kills an
/// innocent thread and leaves its process alive with no thread: unschedulable, unable
/// to exit, never reaped, with its parent's `wait4` blocked forever.
///
/// `THREAD_PID_MAP` records the slot's current owner. Only an entry naming a
/// *different* pid proves the slot was reassigned; a missing entry means nobody has
/// claimed it, and terminating it is still correct (the orphaned-READY-thread case
/// `table::unregister_process` describes).
fn slot_still_owned_by(tid: usize, pid: Pid) -> bool {
    let owner = crate::runtime::with_irqs_disabled(
        || table::THREAD_PID_MAP.lock().get(&tid).copied(),
    );
    match owner {
        Some(owner) if owner != pid => {
            crate::safe_print!(112, "[kill] pid={} stale tid={} now owned by pid={}\n",
                pid, tid, owner);
            false
        }
        _ => true,
    }
}

/// `fork` inherits signal dispositions; `CLONE_SIGHAND` shares them.
///
/// The regression is the difference between the two. A `fork` child must get a
/// *copy* it can diverge from, and it must not start life with every handler
/// un-installed — which is what a fresh `SharedSignalTable::new()` gave it, and
/// what made nginx's worker unkillable by `SIGTERM` while parked in
/// `epoll_pwait` (`docs/archive/FORK_LOSES_SIGNAL_HANDLERS.md`).
#[cfg(test)]
mod kill_target_tests {
    use super::{kill_target, KillTarget};

    #[test]
    fn positive_is_one_process() {
        assert_eq!(kill_target(1), KillTarget::Pid(1));
        assert_eq!(kill_target(28619), KillTarget::Pid(28619));
        assert_eq!(kill_target(i32::MAX), KillTarget::Pid(i32::MAX as u32));
    }

    #[test]
    fn zero_is_the_callers_group_and_minus_one_is_everyone() {
        assert_eq!(kill_target(0), KillTarget::OwnGroup);
        assert_eq!(kill_target(-1), KillTarget::All);
    }

    #[test]
    fn below_minus_one_names_a_group() {
        assert_eq!(kill_target(-2), KillTarget::Group(2));
        assert_eq!(kill_target(-53), KillTarget::Group(53));
        // `-i32::MIN` does not exist; the magnitude still does.
        assert_eq!(kill_target(i32::MIN), KillTarget::Group(1 << 31));
    }

    /// The register carries 64 bits and `pid_t` is 32: a `kill(-pgid, sig)`
    /// arrives sign-extended, and truncating through `u32` then `i32` is what
    /// recovers the negative number. Before this decode existed amd64 read
    /// the register as a `u32` and answered `ESRCH` to every group kill.
    #[test]
    fn a_sign_extended_register_decodes_to_the_group() {
        let reg: u64 = (-53i64) as u64;
        assert_eq!(kill_target(reg as u32 as i32), KillTarget::Group(53));
    }
}

#[cfg(test)]
mod fork_signal_inheritance_tests {
    use super::SharedSignalTable;
    use crate::process::types::{SignalAction, SignalHandler};

    /// SIGTERM is signal 15, and `actions` is indexed by `sig - 1`.
    const SIGTERM_IDX: usize = 14;

    fn table_with_sigterm_handler() -> SharedSignalTable {
        let table = SharedSignalTable::new();
        table.actions.lock()[SIGTERM_IDX] = SignalAction {
            handler: SignalHandler::UserFn(0x1234),
            flags: 0x4,
            mask: 0,
            restorer: 0x5678,
        };
        table
    }

    #[test]
    fn a_fork_child_inherits_every_disposition() {
        let parent = table_with_sigterm_handler();
        let child = parent.clone_for_fork();
        let action = child.actions.lock()[SIGTERM_IDX];
        assert!(
            matches!(action.handler, SignalHandler::UserFn(0x1234)),
            "fork must carry the parent's handler over, not reset it to Default"
        );
        assert_eq!(action.flags, 0x4, "flags travel with the handler");
        assert_eq!(action.restorer, 0x5678);
    }

    /// The other half: it is a *copy*, so `sigaction` on either side after the
    /// fork is invisible to the other. Sharing is `CLONE_SIGHAND`'s job, and
    /// that path passes the parent's `Arc` instead of calling this.
    #[test]
    fn the_copy_is_private_to_the_child() {
        let parent = table_with_sigterm_handler();
        let child = parent.clone_for_fork();

        child.actions.lock()[SIGTERM_IDX] = SignalAction::default();
        assert!(
            matches!(parent.actions.lock()[SIGTERM_IDX].handler, SignalHandler::UserFn(_)),
            "the child resetting its handler must not touch the parent's"
        );

        parent.actions.lock()[SIGTERM_IDX] = SignalAction {
            handler: SignalHandler::Ignore,
            ..SignalAction::default()
        };
        assert!(
            matches!(child.actions.lock()[SIGTERM_IDX].handler, SignalHandler::Default),
            "and the parent changing its own must not touch the child's"
        );
    }

    /// Untouched signals stay `Default` — the copy must not invent anything.
    #[test]
    fn untouched_signals_stay_default() {
        let child = table_with_sigterm_handler().clone_for_fork();
        let actions = child.actions.lock();
        for (i, action) in actions.iter().enumerate() {
            if i == SIGTERM_IDX {
                continue;
            }
            assert!(matches!(action.handler, SignalHandler::Default), "signal {} changed", i + 1);
        }
    }
}

/// The 2026-10-16 ryzen kill: a `claude` (pid 1468) exited and stayed a zombie,
/// its task slot (tid 20) was reissued to the next `claude`, and a later
/// `kill -9 1468` met a tid that named two processes. The rule these pin: **a
/// zombie's tid is not reissued until the zombie is reaped** — so a kill of the
/// zombie succeeds (as Linux's does) and has nothing else to land on, the
/// zombie's records stay consistent, and the reap returns the slot.
///
/// Real `Process` rows in the real table, so pids and tid are well clear of
/// every other host test's.
#[cfg(test)]
mod ryzen_2026_10_16_zombie_tid_tests {
    use super::pend_signal_to_group;
    use crate::process::table::{
        hold_exited_thread_slot, pid_for_thread, register_process, thread_pid_map_insert,
        thread_pid_map_remove, unregister_process, with_process,
    };
    use crate::process::types::ProcessState;
    use crate::process::{make_test_process, resolve_thread_process, Pid};
    use crate::threading::{self, slot_held_by, slot_reusable, thread_state};
    use core::sync::atomic::Ordering;

    const SIGKILL: u32 = 9;

    fn register(pid: Pid, tid: usize) {
        let mut p = make_test_process(pid);
        p.thread_id.set(Some(tid));
        register_process(pid, p);
        thread_pid_map_insert(tid, pid);
    }

    /// `run_process`'s epilogue, as far as this crate sees it: hold the slot,
    /// then become a zombie for the parent.
    fn exit_to_zombie(pid: Pid, tid: usize) {
        hold_exited_thread_slot(pid, tid);
        with_process(pid, |p| {
            p.exited.store(true, Ordering::Release);
            p.state.store(ProcessState::Zombie(0));
        });
    }

    /// Could a new thread be given `tid` now, once its thread has finished?
    fn reissuable(tid: usize) -> bool {
        slot_reusable(thread_state::TERMINATED, 0, slot_held_by(tid))
    }

    fn scrub(tid: usize) {
        threading::pend_signal_for_thread(tid, 0);
        let _ = threading::take_thread_interrupted(tid);
    }

    #[test]
    fn a_zombies_tid_is_not_reissued_until_it_is_reaped() {
        crate::test_support::ensure_test_runtime();
        const ZOMBIE: Pid = 0x7300_1468;
        const TID: usize = 141;

        register(ZOMBIE, TID);
        exit_to_zombie(ZOMBIE, TID);

        // Unreaped: the slot is the zombie's and nobody else's.
        assert_eq!(slot_held_by(TID), ZOMBIE);
        assert!(!reissuable(TID), "a zombie's tid was handed to a new thread");

        // `kill(zombie, 9)`: succeeds, and the only slot it can name is the
        // zombie's own dead one. Its records agree, so no `[TRAMP-MISMATCH]`.
        assert!(pend_signal_to_group(ZOMBIE, SIGKILL), "kill(zombie) succeeds, as on Linux");
        assert_eq!(resolve_thread_process(TID), Some(ZOMBIE));
        assert_eq!(pid_for_thread(TID), Some(ZOMBIE));

        // The reap gives it back.
        unregister_process(ZOMBIE);
        assert_eq!(slot_held_by(TID), 0);
        assert!(reissuable(TID), "the reap must return the slot");

        thread_pid_map_remove(TID);
        scrub(TID);
    }

    /// A kill path that already cleared the zombie's `thread_id` must not
    /// strand the hold: the reap releases by pid.
    #[test]
    fn the_reap_releases_by_pid_even_with_thread_id_cleared() {
        crate::test_support::ensure_test_runtime();
        const ZOMBIE: Pid = 0x7300_2001;
        const TID: usize = 142;

        register(ZOMBIE, TID);
        exit_to_zombie(ZOMBIE, TID);
        with_process(ZOMBIE, |p| p.thread_id.set(None));
        assert!(!reissuable(TID));

        unregister_process(ZOMBIE);
        assert!(reissuable(TID));

        thread_pid_map_remove(TID);
        scrub(TID);
    }

    /// The hold is taken only for a slot the map says is the caller's: a slot
    /// the map gives to someone else is not frozen on a stranger's behalf.
    #[test]
    fn no_hold_on_a_slot_the_map_gives_to_someone_else() {
        crate::test_support::ensure_test_runtime();
        const OLD: Pid = 0x7300_3001;
        const NEW: Pid = 0x7300_3002;
        const TID: usize = 143;

        thread_pid_map_insert(TID, NEW);
        hold_exited_thread_slot(OLD, TID);
        assert_eq!(slot_held_by(TID), 0);

        thread_pid_map_remove(TID);
    }
}

#[cfg(test)]
mod signal_can_act_tests {
    use super::signal_can_act;
    use crate::process::types::SignalHandler;

    const SIGHUP: u32 = 1;
    const SIGKILL: u32 = 9;
    const SIGSTOP: u32 = 19;
    const SIGCHLD: u32 = 17;
    const SIGURG: u32 = 23;
    const SIGWINCH: u32 = 28;

    #[test]
    fn default_ignored_signals_cannot_interrupt_a_new_process() {
        for sig in [SIGCHLD, SIGURG, SIGWINCH] {
            assert!(!signal_can_act(SignalHandler::Default, sig), "sig {sig}");
        }
    }

    #[test]
    fn a_fatal_default_or_a_handler_can() {
        assert!(signal_can_act(SignalHandler::Default, SIGHUP));
        assert!(signal_can_act(SignalHandler::UserFn(0x1000), SIGWINCH));
        assert!(signal_can_act(SignalHandler::UserFn(0x1000), SIGCHLD));
    }

    #[test]
    fn an_ignored_signal_cannot_but_kill_and_stop_always_can() {
        assert!(!signal_can_act(SignalHandler::Ignore, SIGHUP));
        assert!(!signal_can_act(SignalHandler::Ignore, SIGWINCH));
        assert!(signal_can_act(SignalHandler::Ignore, SIGKILL));
        assert!(signal_can_act(SignalHandler::Default, SIGSTOP));
    }
}

/// The group's exit state lives on the group's table, so a new process starts clean by
/// construction. On amd64 it was indexed by process slot until 2026-11-12, and a slot reused
/// by `spawn` or `fork` inherited the dead occupant's state: every spawn on the box exited 241
/// (`-SIGTERM & 0xff`) until a power cycle (`docs/archive/AKUMA_AMD64_STALE_GROUP_EXIT_STATUS_241.md`).
#[cfg(test)]
mod group_exit_tests {
    use super::{GroupExit, SharedSignalTable};
    use alloc::sync::Arc;

    #[test]
    fn a_new_table_is_not_exiting() {
        let t = SharedSignalTable::new();
        assert!(!t.group_exiting());
        assert_eq!(t.group_exit_status(), None);
    }

    #[test]
    fn a_fork_child_does_not_inherit_its_parents_group_exit() {
        let parent = SharedSignalTable::new();
        parent.begin_group_exit();
        parent.set_group_exit_status(GroupExit::Signal(15));
        let child = parent.clone_for_fork();
        assert!(!child.group_exiting());
        assert_eq!(child.group_exit_status(), None);
    }

    #[test]
    fn threads_share_one_answer() {
        let leader = Arc::new(SharedSignalTable::new());
        let thread = Arc::clone(&leader);
        thread.set_group_exit_status(GroupExit::Code(3));
        thread.begin_group_exit();
        assert!(leader.group_exiting());
        assert_eq!(leader.group_exit_status(), Some(GroupExit::Code(3)));
    }

    /// The old word was `-(sig)` beside a code flag at bit 30, and every negative word has bit
    /// 30 set: a reader that tested the flag first read SIGKILL as `exit 247`. The typed
    /// decode cannot confuse them.
    #[test]
    fn codes_and_signals_round_trip_distinctly() {
        for code in [0u8, 1, 3, 241, 255] {
            assert_eq!(GroupExit::decode(GroupExit::Code(code).encode()), Some(GroupExit::Code(code)));
        }
        for sig in [1u32, 9, 11, 15, 64] {
            assert_eq!(GroupExit::decode(GroupExit::Signal(sig).encode()), Some(GroupExit::Signal(sig)));
        }
        assert_eq!(GroupExit::decode(0), None);
    }

    #[test]
    fn exec_ends_the_exit_but_keeps_a_recorded_death() {
        let t = SharedSignalTable::new();
        t.begin_group_exit();
        t.set_group_exit_status(GroupExit::Signal(9));
        t.end_group_exit_for_exec();
        assert!(!t.group_exiting());
        assert_eq!(t.group_exit_status(), Some(GroupExit::Signal(9)));
    }

    #[test]
    fn claim_is_once_but_begin_is_any_number() {
        let t = SharedSignalTable::new();
        t.begin_group_exit();
        t.begin_group_exit();
        assert!(t.group_exiting());
        assert!(!t.claim_group_exit(), "begun already: no teardown left to claim");
    }
}
