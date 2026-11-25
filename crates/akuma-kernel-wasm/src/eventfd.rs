// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! `eventfd2`: a counter a process can read, write and poll (c-ares and curl wake their resolver with one).
//!
//! 16 static slots. A read of a non-zero counter returns it and resets it (`EFD_SEMAPHORE`: returns 1 and counts
//! down); a read of zero blocks (restarts on `kernel::bump`) or is `EAGAIN` with `EFD_NONBLOCK`; a write adds.

use akuma_syscalls_poll::readiness::FdState;

use crate::fs::Fd;
use crate::kernel::{self, Kernel};
use crate::mem::Global;
use crate::process::gva;
use crate::syscall::{EFAULT, EINVAL, neg};

const NEVENT: usize = 16;
const EFD_SEMAPHORE: u64 = 1;
const EFD_NONBLOCK: u64 = 0o4000;
const EFD_CLOEXEC: u64 = 0o2000000;
const EAGAIN: u64 = 11;
/// The largest counter value (`u64::MAX - 1`, as on Linux).
const MAX: u64 = u64::MAX - 1;

#[derive(Clone, Copy)]
struct Ev {
    used: bool,
    semaphore: bool,
    nonblock: bool,
    refs: u16,
    count: u64,
}

const FREE: Ev = Ev { used: false, semaphore: false, nonblock: false, refs: 0, count: 0 };
static EVENTS: Global<[Ev; NEVENT]> = Global::new([FREE; NEVENT]);

fn ev(id: u8) -> &'static mut Ev {
    &mut EVENTS.get()[usize::from(id)]
}

pub fn retain(id: u8) {
    let e = ev(id);
    e.refs = e.refs.saturating_add(1);
}

pub fn release(id: u8) {
    let e = ev(id);
    e.refs = e.refs.saturating_sub(1);
    if e.refs == 0 {
        *e = FREE;
    }
}

pub fn create(k: &mut Kernel, init: u64, flags: u64) -> u64 {
    if flags & !(EFD_SEMAPHORE | EFD_NONBLOCK | EFD_CLOEXEC) != 0 {
        return neg(EINVAL);
    }
    let Some(id) = EVENTS.get().iter().position(|e| !e.used) else { return neg(crate::fs::EMFILE) };
    *ev(id as u8) = Ev { used: true, semaphore: flags & EFD_SEMAPHORE != 0, nonblock: flags & EFD_NONBLOCK != 0, refs: 0, count: init & 0xffff_ffff };
    let cur = k.cur;
    if let Some(n) = k.install(cur, Fd::Event { id: id as u8 }, 0, flags & EFD_CLOEXEC != 0) {
        n as u64
    } else {
        *ev(id as u8) = FREE;
        neg(crate::fs::EMFILE)
    }
}

pub fn read(k: &mut Kernel, id: u8, buf: u64, len: u64) -> u64 {
    if len < 8 {
        return neg(EINVAL);
    }
    let e = ev(id);
    if e.count == 0 {
        if e.nonblock {
            return neg(EAGAIN);
        }
        k.block_until_change();
        return 0;
    }
    let value = if e.semaphore { 1 } else { e.count };
    if !k.me().space.copy_out(gva(buf), &value.to_ne_bytes()) {
        return neg(EFAULT);
    }
    e.count -= value;
    kernel::bump();
    8
}

pub fn write(k: &mut Kernel, id: u8, buf: u64, len: u64) -> u64 {
    if len < 8 {
        return neg(EINVAL);
    }
    let Some(v) = k.me().space.get_u64(gva(buf)) else { return neg(EFAULT) };
    if v == u64::MAX {
        return neg(EINVAL);
    }
    let e = ev(id);
    if v > MAX - e.count {
        if e.nonblock {
            return neg(EAGAIN);
        }
        k.block_until_change();
        return 0;
    }
    e.count += v;
    kernel::bump();
    8
}

#[must_use]
pub fn fd_state(id: u8) -> FdState {
    FdState::EventFd { can_read: ev(id).count > 0 }
}

pub fn set_nonblock(id: u8, on: bool) {
    ev(id).nonblock = on;
}

#[must_use]
pub fn is_nonblock(id: u8) -> bool {
    ev(id).nonblock
}
