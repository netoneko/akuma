// SPDX-License-Identifier: BSD-2-Clause
// Copyright (C) 2026 Akuma contributors
//! `eventfd2` over `akuma_syscalls_eventfd`.
//!
//! The counter, semaphore and ceiling rules are the ones the other kernels use. This module owns only what a kernel owns: how many descriptors name a slot, the per-descriptor non-blocking flag
//! (`F_SETFL` changes it) and the wait (a read of zero or a write at the ceiling restarts on `kernel::bump`).
//! c-ares wakes its resolver with one.

use akuma_primitives::errno::{EBADF, EFAULT, EINVAL, EMFILE, neg_errno};
use akuma_syscalls_eventfd::{EFD_NONBLOCK, EventFdTable};
use akuma_syscalls_poll::readiness::FdState;

use crate::fs::Fd;
use crate::kernel::{self, Kernel};
use crate::mem::Global;
use crate::process::gva;

const NEVENT: usize = 16;

static TABLE: Global<EventFdTable<NEVENT>> = Global::new(EventFdTable::new());
static REFS: Global<[u16; NEVENT]> = Global::new([0; NEVENT]);
static NONBLOCK: Global<[bool; NEVENT]> = Global::new([false; NEVENT]);

pub fn retain(id: u8) {
    let r = &mut REFS.get()[usize::from(id)];
    *r = r.saturating_add(1);
}

pub fn release(id: u8) {
    let r = &mut REFS.get()[usize::from(id)];
    *r = r.saturating_sub(1);
    if *r == 0 {
        TABLE.get().close(usize::from(id));
        NONBLOCK.get()[usize::from(id)] = false;
    }
}

pub fn create(k: &mut Kernel, init: u64, flags: u64) -> u64 {
    // `eventfd2` takes `initval` as an unsigned int and `flags` as an int.
    let (Ok(init), Ok(flags)) = (u32::try_from(init & 0xffff_ffff), u32::try_from(flags & 0xffff_ffff)) else { return neg_errno(EINVAL) };
    let slot = match TABLE.get().create(init, flags) {
        Ok(s) => s,
        Err(e) => return neg_errno(e),
    };
    let id = slot as u8;
    NONBLOCK.get()[slot] = flags & EFD_NONBLOCK != 0;
    let cur = k.cur;
    if let Some(n) = k.install(cur, Fd::Event { id }, 0, flags & akuma_syscalls_eventfd::EFD_CLOEXEC != 0) {
        n as u64
    } else {
        TABLE.get().close(slot);
        neg_errno(EMFILE)
    }
}

/// What to do with a would-block answer: `EAGAIN` for a non-blocking descriptor, else wait and restart.
fn would_block(k: &mut Kernel, id: u8, errno: i32) -> u64 {
    if NONBLOCK.get()[usize::from(id)] {
        return neg_errno(errno);
    }
    k.block_until_change();
    0
}

pub fn read(k: &mut Kernel, id: u8, buf: u64, len: u64) -> u64 {
    if len < 8 {
        return neg_errno(EINVAL);
    }
    let got = TABLE.get().read(usize::from(id));
    match got {
        Some(Ok(v)) => {
            if !k.me().space.copy_out(gva(buf), &v.to_ne_bytes()) {
                return neg_errno(EFAULT);
            }
            kernel::bump();
            8
        }
        Some(Err(e)) => would_block(k, id, e),
        None => neg_errno(EBADF),
    }
}

pub fn write(k: &mut Kernel, id: u8, buf: u64, len: u64) -> u64 {
    if len < 8 {
        return neg_errno(EINVAL);
    }
    let Some(v) = k.me().space.get_u64(gva(buf)) else { return neg_errno(EFAULT) };
    if v == u64::MAX {
        return neg_errno(EINVAL);
    }
    let put = TABLE.get().write(usize::from(id), v);
    match put {
        Some(Ok(())) => {
            kernel::bump();
            8
        }
        Some(Err(e)) => would_block(k, id, e),
        None => neg_errno(EBADF),
    }
}

#[must_use]
pub fn fd_state(id: u8) -> FdState {
    FdState::EventFd { can_read: TABLE.get().can_read(usize::from(id)) }
}

pub fn set_nonblock(id: u8, on: bool) {
    NONBLOCK.get()[usize::from(id)] = on;
}

#[must_use]
pub fn is_nonblock(id: u8) -> bool {
    NONBLOCK.get()[usize::from(id)]
}
