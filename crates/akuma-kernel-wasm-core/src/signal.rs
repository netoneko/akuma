// SPDX-License-Identifier: BSD-2-Clause
// Copyright (C) 2026 Akuma contributors
//! Signals: generation, delivery to handlers, `rt_sigreturn`, `rt_sigprocmask`, `rt_sigsuspend`.
//!
//! The decisions are shared crates': `akuma_syscalls_signal` owns the action table, the mask algebra, which pending
//! signal goes next, what a handler runs under and whether the interrupted call restarts (`Action`), and whether a
//! signal is dropped, pended or fatal (`tkill_action`); `akuma_sigframe_aarch64` is the frame a handler finds at its
//! `sp`, the same `#[repr(C)]` layout the AArch64 kernel pushes; `akuma_syscalls_linux::nr::NEVER_RESTARTED` lists
//! the calls an `SA_RESTART` handler still interrupts. What is here is the kernel's part: per-process pending and
//! blocked words, and entering and leaving the handler on this machine's register file.
//!
//! **Where a signal acts.** Delivery runs on every return to user mode ([`deliver`], called by the scheduler before
//! each `kw_run`), so a signal posted by `kill`, by the console (`^C`) or by a child's exit acts before the target
//! runs another instruction. A process blocked in a call is woken by a deliverable signal (`Kernel::wake`); its `pc`
//! is still on the `SVC` (blocking is a restart, `crate::kernel`), so "restart the call" is to leave it there and
//! "interrupt it" is `x0 = -EINTR` and `pc` past the `SVC`.
//!
//! Not here: an alternate signal stack (`sigaltstack` is accepted and unused), `siginfo` beyond the number and
//! `si_code`, queued real-time signals (a pending signal is one bit), and stop/continue (job-control stops are
//! dropped, as `tkill_action` decides for a kernel without them).

use akuma_pod::{bytes_of, bytes_of_mut};
use akuma_primitives::errno::{EFAULT, EINTR, EINVAL, neg_errno};
use akuma_sigframe_aarch64::{FPSIMD_MAGIC, RtSigFrame, SIGFRAME_SIGINFO, SIGFRAME_SIZE, SIGFRAME_UCONTEXT};
use akuma_syscalls_linux::nr;
use akuma_syscalls_linux::time::{Itimerval, Timeval};
use akuma_syscalls_signal::{
    Action, Disposition, SA_RESETHAND, SIGKILL, TkillAction, UNBLOCKABLE, bit, fatal_by_default, next_deliverable,
    procmask, tkill_action,
};

use crate::kernel::{self, Kernel};
use crate::process::{Process, State, Wait, gva};

/// `si_code` for a signal sent by a process (`kill`) and by the kernel (the terminal, a child's exit).
const SI_USER: i32 = 0;
const SI_KERNEL: i32 = 0x80;
const SIGALRM: u64 = 14;
/// `PSTATE` bits a handler's return may set: the condition flags (kwemu keeps them in this layout).
const NZCV: u64 = 0xF000_0000;

/// Posts `sig` to slot `j`. Dropped at once when its disposition says so (ignored, or a default that ignores);
/// otherwise it pends until [`deliver`] acts on it.
pub fn post(k: &mut Kernel, j: usize, sig: u64, from_kernel: bool) {
    if !matches!(k.tasks[j].state, State::Ready | State::Blocked(_)) || sig == 0 || sig > 64 {
        return;
    }
    // The action table is the process's: in its holder, which is `j` unless `j` is a thread not running.
    let d = Action::of(&k.tasks[k.holder(j)].sigs.get(sig)).disposition();
    let p = &mut k.tasks[j];
    if matches!(tkill_action(sig, Some(d), p.sig_mask), TkillAction::Drop) {
        return;
    }
    p.sig_pending |= bit(sig);
    p.sig_kernel |= if from_kernel { bit(sig) } else { 0 };
    kernel::bump();
}

/// A deliverable signal is pending: the process must run (a blocked call is interrupted).
#[must_use]
pub fn deliverable(p: &Process) -> bool {
    next_deliverable(p.sig_pending, p.sig_mask).is_some()
}

/// Acts on slot `i`'s pending signals as it returns to user mode.
///
/// A fatal default ends it (`exit` is set; the
/// caller reaps), an ignored one is dropped, a handler is entered (one per return; the next waits for this one's
/// `rt_sigreturn`, itself a return to user mode).
pub fn deliver(k: &mut Kernel, i: usize) {
    let p = &mut k.tasks[i];
    let interrupted = core::mem::take(&mut p.interrupted);
    while let Some(sig) = next_deliverable(p.sig_pending, p.sig_mask) {
        p.sig_pending &= !bit(sig);
        let from_kernel = p.sig_kernel & bit(sig) != 0;
        p.sig_kernel &= !bit(sig);
        let act = Action::of(&p.sigs.get(sig));
        let d = if sig == SIGKILL { Disposition::Default } else { act.disposition() };
        match d {
            Disposition::Ignore => {}
            Disposition::Default if fatal_by_default(sig) => {
                p.exit = Some(-(sig as i32));
                return;
            }
            Disposition::Default => {}
            Disposition::Handler => {
                enter_handler(p, sig, &act, interrupted, from_kernel);
                return;
            }
        }
    }
    // Woken for a signal that turned out to need no handler: the call simply runs again (its `pc` is on the `SVC`).
}

fn enter_handler(p: &mut Process, sig: u64, act: &Action, interrupted: bool, from_kernel: bool) {
    // The mask to put back on `rt_sigreturn`: `rt_sigsuspend`'s caller's, not the one it waited under.
    let restore_mask = p.suspend_mask.take().unwrap_or(p.sig_mask);
    if interrupted {
        p.sleep_until = 0; // a restarted timed call starts its clock again; an interrupted one is over
        if !act.restarts(p.regs.x[8], &nr::NEVER_RESTARTED) {
            p.regs.x[0] = neg_errno(EINTR);
            p.regs.pc += 4;
        }
    }
    let r = &p.regs;
    let mut sf = RtSigFrame::zeroed();
    sf.info.si_signo = sig as i32;
    sf.info.si_code = if from_kernel { SI_KERNEL } else { SI_USER };
    sf.uc.uc_sigmask = restore_mask;
    sf.save(&r.x, r.sp, r.pc, u64::from(r.nzcv), 0);
    sf.fpsimd.magic = FPSIMD_MAGIC;
    sf.fpsimd.size = core::mem::size_of_val(&sf.fpsimd) as u32;
    sf.fpsimd.fpsr = r.fpsr;
    sf.fpsimd.fpcr = r.fpcr;
    for (n, q) in r.v.iter().enumerate() {
        sf.fpsimd.vregs[2 * n] = q[0];
        sf.fpsimd.vregs[2 * n + 1] = q[1];
    }
    let sp = (r.sp - SIGFRAME_SIZE as u64) & !15;
    if !p.space.copy_out(gva(sp), bytes_of(&sf)) {
        p.die(11, format_args!("cannot push a frame for signal {sig} at 0x{sp:x}"));
        return;
    }
    let r = &mut p.regs;
    r.x[0] = sig;
    r.x[1] = sp + SIGFRAME_SIGINFO as u64;
    r.x[2] = sp + SIGFRAME_UCONTEXT as u64;
    r.x[30] = act.restorer; // musl's `__restore_rt` (it always sets `SA_RESTORER`)
    r.sp = sp;
    r.pc = act.handler;
    p.sig_mask = act.mask_during(sig, p.sig_mask);
    if act.flags & SA_RESETHAND != 0 {
        let _ = p.sigs.replace(sig, [0; 4]);
    }
}

/// `rt_sigreturn`: the frame at `sp` back into the registers and the mask.
///
/// Writes `x0` itself, so the dispatcher must
/// not store a result over it. False if the frame cannot be read (the caller kills the process).
#[must_use]
pub fn sigreturn(p: &mut Process) -> bool {
    let mut sf = RtSigFrame::zeroed();
    if !p.space.copy_in(gva(p.regs.sp), bytes_of_mut(&mut sf)) {
        return false;
    }
    let (x, sp, pc, pstate) = sf.saved();
    let r = &mut p.regs;
    (r.x, r.sp, r.pc) = (x, sp, pc);
    r.nzcv = (pstate & NZCV) as u32;
    if sf.fpsimd.magic == FPSIMD_MAGIC {
        (r.fpsr, r.fpcr) = (sf.fpsimd.fpsr, sf.fpsimd.fpcr);
        for (n, q) in r.v.iter_mut().enumerate() {
            *q = [sf.fpsimd.vregs[2 * n], sf.fpsimd.vregs[2 * n + 1]];
        }
    }
    p.sig_mask = sf.uc.uc_sigmask & !UNBLOCKABLE;
    true
}

/// `rt_sigprocmask(how, set, oldset, sigsetsize)`.
pub fn sigprocmask(p: &mut Process, how: u64, set: u64, old: u64, size: u64) -> u64 {
    let new = if set == 0 {
        None
    } else {
        match p.space.get_u64(gva(set)) {
            Some(w) => Some(w),
            None => return neg_errno(EFAULT),
        }
    };
    let Ok(mask) = procmask(how, p.sig_mask, new, size) else { return neg_errno(EINVAL) };
    if old != 0 && !p.space.put_u64(gva(old), p.sig_mask) {
        return neg_errno(EFAULT);
    }
    p.sig_mask = mask;
    0
}

/// `rt_sigpending(set, sigsetsize)`.
pub fn sigpending(p: &mut Process, set: u64) -> u64 {
    if p.space.put_u64(gva(set), p.sig_pending & p.sig_mask) { 0 } else { neg_errno(EFAULT) }
}

/// `setitimer(which, new, old)`: `ITIMER_REAL` only, which raises `SIGALRM` ([`fire_alarms`]). The wire struct and its
/// field decoding are `akuma_syscalls_linux::time::Itimerval`'s.
pub fn setitimer(p: &mut Process, which: u64, new: u64, old: u64) -> u64 {
    if which != 0 {
        return neg_errno(akuma_primitives::errno::EINVAL);
    }
    if old != 0 && !p.space.copy_out(gva(old), bytes_of(&current_itimer(p))) {
        return neg_errno(EFAULT);
    }
    if new != 0 {
        let mut v = Itimerval::default();
        if !p.space.copy_in(gva(new), bytes_of_mut(&mut v)) {
            return neg_errno(EFAULT);
        }
        let ns = |t: Timeval| {
            let (s, us) = t.bits();
            s.saturating_mul(1_000_000_000).saturating_add(us.saturating_mul(1_000))
        };
        let (value, every) = (ns(v.it_value), ns(v.it_interval));
        p.alarm_at = if value == 0 { 0 } else { crate::host::now_ns().saturating_add(value).max(1) };
        p.alarm_every = if value == 0 { 0 } else { every };
    }
    0
}

/// `getitimer(which, out)`.
pub fn getitimer(p: &mut Process, which: u64, out: u64) -> u64 {
    if which != 0 {
        return neg_errno(akuma_primitives::errno::EINVAL);
    }
    if p.space.copy_out(gva(out), bytes_of(&current_itimer(p))) { 0 } else { neg_errno(EFAULT) }
}

fn current_itimer(p: &Process) -> Itimerval {
    let us = |ns: u64| Timeval::from_bits(ns / 1_000_000_000, ns % 1_000_000_000 / 1_000);
    let left = if p.alarm_at == 0 { 0 } else { p.alarm_at.saturating_sub(crate::host::now_ns()).max(1_000) };
    Itimerval { it_interval: us(p.alarm_every), it_value: us(left) }
}

/// Posts `SIGALRM` to every process whose `ITIMER_REAL` has run out, and reloads the periodic ones.
pub fn fire_alarms(k: &mut Kernel) {
    let now = crate::host::now_ns();
    for j in 0..crate::kernel::NTASK {
        let t = &mut k.tasks[j];
        if t.alarm_at != 0 && now >= t.alarm_at && matches!(t.state, State::Ready | State::Blocked(_)) {
            t.alarm_at = if t.alarm_every == 0 { 0 } else { now.saturating_add(t.alarm_every) };
            post(k, j, SIGALRM, true);
        }
    }
}

/// The earliest armed `ITIMER_REAL`, for the scheduler's idle wait.
#[must_use]
pub fn next_alarm(k: &Kernel) -> Option<u64> {
    k.tasks.iter().filter(|t| t.alarm_at != 0 && matches!(t.state, State::Ready | State::Blocked(_))).map(|t| t.alarm_at).min()
}

/// `rt_sigsuspend(mask, sigsetsize)`: waits under `mask` until a handler runs.
///
/// It then returns `-EINTR` with the old mask back. In the restart model the first execution swaps the mask in and keeps the caller's in `suspend_mask`; a wake
/// that delivers nothing runs the call again, which then only waits.
pub fn sigsuspend(p: &mut Process, mask: u64, size: u64) -> u64 {
    if size != akuma_syscalls_signal::SIGSET_SIZE {
        return neg_errno(EINVAL);
    }
    if p.suspend_mask.is_none() {
        let Some(m) = p.space.get_u64(gva(mask)) else { return neg_errno(EFAULT) };
        p.suspend_mask = Some(p.sig_mask);
        p.sig_mask = m & !UNBLOCKABLE;
    }
    p.state = State::Blocked(Wait::Signal);
    0
}
