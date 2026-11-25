// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! `ppoll` and `pselect6`, and the timed sleeps, on the restart model of [`crate::kernel`].
//!
//! The saved phase of a timed wait is `Process::sleep_until`: 0 when no call is under way, else the host-clock
//! deadline fixed by the first execution of the call (`u64::MAX` for "no timeout"), so a restart after a wake keeps
//! its original deadline instead of starting the clock again. A wait ends when the event generation moves
//! (`kernel::bump`: a pipe, a socket, a child changed) or the deadline passes; either way the call runs again from
//! the top and re-reads the descriptors.

use crate::fs::Fd;
use crate::host;
use crate::kernel::{self, Kernel};
use crate::net;
use crate::process::{State, Wait, gva};
use crate::syscall::{EFAULT, EINVAL, neg};

const NO_TIMEOUT: u64 = u64::MAX;
const FD_SETSIZE: usize = 1024;

/// Readiness of descriptor `fd` of the running process for `events` (`POLLIN`/`POLLOUT` bits).
fn bits(k: &Kernel, fd: usize, events: i16) -> i16 {
    match k.tasks[k.cur].fds.get(fd).copied() {
        None | Some(Fd::Free) => net::POLLNVAL,
        Some(Fd::Pipe { id, write }) => k.pipes[usize::from(id)].poll_bits(write, events),
        Some(Fd::Socket { id }) => net::poll_bits(id, events),
        // Files, directories and the console never make a caller wait.
        Some(Fd::File { .. } | Fd::Dir { .. } | Fd::Console(_)) => events & (net::POLLIN | net::POLLOUT),
    }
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
            let Some(ns) = read_timespec(k, tmo) else { return Ok(neg(EINVAL)) };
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
    if nfds > FD_SETSIZE as u64 {
        return neg(EINVAL);
    }
    let mut ready = 0u64;
    for i in 0..nfds {
        let at = fds + i * 8;
        let mut b = [0u8; 8];
        if !k.me().space.copy_in(gva(at), &mut b) {
            return neg(EFAULT);
        }
        let fd = i32::from_ne_bytes([b[0], b[1], b[2], b[3]]);
        let events = i16::from_ne_bytes([b[4], b[5]]);
        let revents = if fd < 0 { 0 } else { bits(k, fd as usize, events) };
        if !k.me().space.copy_out(gva(at + 6), &revents.to_ne_bytes()) {
            return neg(EFAULT);
        }
        ready += u64::from(revents != 0);
    }
    settle(k, ready, tmo).unwrap_or_else(|v| v)
}

/// `pselect6(n, readfds, writefds, exceptfds, timeout, sigmask)`.
pub fn pselect6(k: &mut Kernel, n: u64, sets: [u64; 3], tmo: u64) -> u64 {
    let n = n as usize;
    if n > FD_SETSIZE {
        return neg(EINVAL);
    }
    let words = n.div_ceil(8);
    let mut input = [[0u8; FD_SETSIZE / 8]; 3];
    let mut output = [[0u8; FD_SETSIZE / 8]; 3];
    for (i, at) in sets.iter().enumerate() {
        if *at != 0 && !k.me().space.copy_in(gva(*at), &mut input[i][..words]) {
            return neg(EFAULT);
        }
    }
    let mut ready = 0u64;
    for fd in 0..n {
        let (rd, wr) = (input[0][fd / 8] >> (fd % 8) & 1 != 0, input[1][fd / 8] >> (fd % 8) & 1 != 0);
        if !rd && !wr {
            continue;
        }
        let want = if rd { net::POLLIN } else { 0 } | if wr { net::POLLOUT } else { 0 };
        let got = bits(k, fd, want);
        if got & net::POLLNVAL != 0 {
            return neg(crate::syscall::EBADF);
        }
        if rd && got & (net::POLLIN | net::POLLHUP | net::POLLERR) != 0 {
            output[0][fd / 8] |= 1 << (fd % 8);
            ready += 1;
        }
        if wr && got & (net::POLLOUT | net::POLLERR) != 0 {
            output[1][fd / 8] |= 1 << (fd % 8);
            ready += 1;
        }
    }
    let result = settle(k, ready, tmo);
    if let Ok(v) = result {
        // Done (ready or timed out): the sets say which descriptors are ready.
        for (i, at) in sets.iter().enumerate() {
            if *at != 0 && !k.me().space.copy_out(gva(*at), &output[i][..words]) {
                return neg(EFAULT);
            }
        }
        return v;
    }
    0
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
        None => neg(if k.me().space.get_u64(gva(req)).is_none() { EFAULT } else { EINVAL }),
    }
}

/// `clock_nanosleep(clock, flags, req, rem)`: with `TIMER_ABSTIME` the request is a time on `clock`.
pub fn clock_nanosleep(k: &mut Kernel, clock: u64, flags: u64, req: u64) -> u64 {
    let Some(ns) = read_timespec(k, req) else { return neg(EINVAL) };
    let ns = if flags & 1 != 0 { ns.saturating_sub(crate::syscall::clock_now(clock)) } else { ns };
    sleep_for(k, ns)
}
