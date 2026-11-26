// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! `ppoll` and `pselect6`, and the timed sleeps, on the restart model of [`crate::kernel`].
//!
//! The saved phase of a timed wait is `Process::sleep_until`: 0 when no call is under way, else the host-clock
//! deadline fixed by the first execution of the call (`u64::MAX` for "no timeout"), so a restart after a wake keeps
//! its original deadline instead of starting the clock again. A wait ends when the event generation moves
//! (`kernel::bump`: a pipe, a socket, a child changed) or the deadline passes; either way the call runs again from
//! the top and re-reads the descriptors.

use akuma_primitives::errno::{EBADF, EFAULT, EINVAL, neg_errno};
use crate::fs::Fd;
use crate::host;
use crate::kernel::{self, Kernel};
use crate::net;
use crate::process::{State, Wait, gva};
use akuma_pod::{as_bytes, as_bytes_mut};
use akuma_syscalls_linux::PollFd;
use akuma_syscalls_poll::fdset;
use akuma_syscalls_poll::pollfd;
use akuma_syscalls_poll::readiness::{FdState, readiness};

const NO_TIMEOUT: u64 = u64::MAX;

/// What kind of thing descriptor `fd` of the running process is, for the shared readiness map.
fn state_of(k: &Kernel, fd: usize) -> FdState {
    match k.tasks[k.cur].fd(fd as u64) {
        None => FdState::Missing,
        Some(Fd::Pipe { id, write }) => crate::pipe::fd_state(&k.pipes, id, write),
        Some(Fd::Socket { id }) => net::fd_state(id),
        Some(Fd::Event { id }) => crate::eventfd::fd_state(id),
        Some(Fd::Console(_)) => crate::tty::fd_state(),
        // Files, directories and devices never make a caller wait.
        Some(Fd::File { .. } | Fd::Dir { .. } | Fd::Dev(_) | Fd::Proc { .. } | Fd::ProcDir { .. }) => FdState::Unmodelled,
    }
}

/// The `EPOLL*` readiness of `fd` for the `requested` mask: `akuma_syscalls_poll`'s map, the same one the other
/// kernels use, so a poll here and a poll there agree on what a hung-up pipe or a dead socket says.
fn ready(k: &Kernel, fd: usize, requested: u32) -> u32 {
    readiness(state_of(k, fd), requested)
}

/// Reads a `timespec` at `at` as nanoseconds.
fn read_timespec(k: &mut Kernel, at: u64) -> Option<u64> {
    let p = k.me();
    let (sec, nsec) = (p.space.get_u64(gva(at))?, p.space.get_u64(gva(at + 8))?);
    if nsec >= 1_000_000_000 {
        return None;
    }
    Some(sec.saturating_mul(1_000_000_000).saturating_add(nsec))
}

/// The tail of a timed wait: `ready` descriptors are ready (return them), else the timeout `tmo` (a `timespec`
/// pointer, 0 for none) decides whether to return 0 or block. `Err(())`: block (state already set).
fn settle(k: &mut Kernel, ready: u64, tmo: u64) -> Result<u64, u64> {
    if ready > 0 {
        k.me().sleep_until = 0;
        return Ok(ready);
    }
    if k.me().sleep_until == 0 {
        if tmo == 0 {
            k.me().sleep_until = NO_TIMEOUT;
        } else {
            let Some(ns) = read_timespec(k, tmo) else { return Ok(neg_errno(EINVAL)) };
            if ns == 0 {
                return Ok(0);
            }
            k.me().sleep_until = host::now_ns().saturating_add(ns).max(1);
        }
    }
    let until = k.me().sleep_until;
    if until != NO_TIMEOUT && host::now_ns() >= until {
        k.me().sleep_until = 0;
        return Ok(0);
    }
    let deadline = if until == NO_TIMEOUT { 0 } else { until };
    k.me().state = State::Blocked(Wait::Event { seen: kernel::generation(), deadline });
    Err(0)
}

/// `ppoll(fds, nfds, tmo, sigmask, sigsetsize)`.
pub fn ppoll(k: &mut Kernel, fds: u64, nfds: u64, tmo: u64) -> u64 {
    if nfds > fdset::MAX_FDS as u64 {
        return neg_errno(EINVAL);
    }
    let mut nready = 0u64;
    for i in 0..nfds {
        let at = gva(fds) + i as usize * size_of::<PollFd>();
        let Some(PollFd { fd, events, .. }) = k.me().space.read_val(at) else { return neg_errno(EFAULT) };
        let revents = if fd < 0 { 0 } else { pollfd::report(events, ready(k, fd as usize, pollfd::requested(events))) };
        if !k.me().space.copy_out(at + core::mem::offset_of!(PollFd, revents), &revents.to_le_bytes()) {
            return neg_errno(EFAULT);
        }
        nready += u64::from(revents != 0);
    }
    settle(k, nready, tmo).unwrap_or_else(|v| v)
}

/// `pselect6(n, readfds, writefds, exceptfds, timeout, sigmask)`.
pub fn pselect6(k: &mut Kernel, n: u64, sets: [u64; 3], tmo: u64) -> u64 {
    let n = usize::try_from(n).unwrap_or(usize::MAX);
    if !fdset::nfds_ok(n) {
        return neg_errno(EINVAL);
    }
    let bytes = fdset::bytes(n);
    let mut input = [[0u64; fdset::MAX_WORDS]; 3];
    for (i, at) in sets.iter().enumerate() {
        if *at != 0 && !k.me().space.copy_in(gva(*at), &mut as_bytes_mut(&mut input[i])[..bytes]) {
            return neg_errno(EFAULT);
        }
    }
    let mut output = [[0u64; fdset::MAX_WORDS]; 3];
    let mut nready = 0u64;
    for want in fdset::interests(&input[0], &input[1], n) {
        if matches!(state_of(k, want.fd), FdState::Missing) {
            return neg_errno(EBADF);
        }
        let revents = ready(k, want.fd, want.requested());
        let (head, tail) = output.split_at_mut(1);
        nready += want.record(revents, &mut head[0], &mut tail[0]);
    }
    match settle(k, nready, tmo) {
        Ok(v) => {
            // Done (ready or timed out): the sets say which descriptors are ready.
            for (i, at) in sets.iter().enumerate() {
                if *at != 0 && !k.me().space.copy_out(gva(*at), &as_bytes(&output[i])[..bytes]) {
                    return neg_errno(EFAULT);
                }
            }
            v
        }
        Err(_) => 0,
    }
}

/// The core of `nanosleep` and `clock_nanosleep`: `ns` from now, kept across restarts.
pub fn sleep_for(k: &mut Kernel, ns: u64) -> u64 {
    let p = k.me();
    if p.sleep_until == 0 {
        if ns == 0 {
            return 0;
        }
        p.sleep_until = host::now_ns().saturating_add(ns).max(1);
    }
    if host::now_ns() >= p.sleep_until {
        p.sleep_until = 0;
        return 0;
    }
    p.state = State::Blocked(Wait::Until(p.sleep_until));
    0
}

pub fn nanosleep(k: &mut Kernel, req: u64) -> u64 {
    match read_timespec(k, req) {
        Some(ns) => sleep_for(k, ns),
        None => neg_errno(if k.me().space.get_u64(gva(req)).is_none() { EFAULT } else { EINVAL }),
    }
}

/// `clock_nanosleep(clock, flags, req, rem)`: with `TIMER_ABSTIME` the request is a time on `clock`.
pub fn clock_nanosleep(k: &mut Kernel, clock: u64, flags: u64, req: u64) -> u64 {
    let Some(ns) = read_timespec(k, req) else { return neg_errno(EINVAL) };
    let ns = if flags & 1 != 0 { ns.saturating_sub(crate::syscall::clock_now(clock)) } else { ns };
    sleep_for(k, ns)
}
