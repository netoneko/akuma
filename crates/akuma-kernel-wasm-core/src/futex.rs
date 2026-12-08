// SPDX-License-Identifier: BSD-2-Clause
// Copyright (C) 2026 Akuma contributors
//! `futex(2)` for the wasm kernel's threads.
//!
//! The decode, the deadline arithmetic, `FUTEX_WAKE_OP`, requeue and the waiter queues are
//! `akuma_syscalls_sync` (its `body::sys_futex` over the [`akuma_syscalls_sync::body::Kernel`] trait, which this
//! implements); what is here is the wait, in this kernel's shape. A wait cannot sleep (no kernel stacks): it queues
//! the slot, marks it [`Wait::Futex`] and returns, and the `SVC` runs again when the scheduler wakes it. So a wake
//! sets [`crate::process::Process::futex_woken`], and the restarted `FUTEX_WAIT` sees it first and returns 0 without
//! looking at the word again (the waker may have changed it back). A deadline is the slot's `sleep_until`, kept
//! across restarts like `nanosleep`'s.
//!
//! **The queue holds exactly the slots blocked in `FUTEX_WAIT`.** A wake dequeues what it wakes; everything else
//! that ends a wait (a signal, the deadline, the thread's exit) calls [`forget`], so a later wake can never be
//! absorbed by a thread that is no longer waiting. Keys are `(tgid, uaddr)` for private and shared futexes alike:
//! this kernel has no shared memory between processes.

use core::cell::RefCell;

use akuma_syscalls_sync::body::{self, Kernel as FutexKernel};
use akuma_syscalls_sync::deadline::NEVER;
use akuma_syscalls_sync::table::{WaiterId, WaiterTable};

use crate::host;
use crate::kernel::Kernel;
use crate::mem::Global;
use crate::process::{State, Wait, gva};

/// The waiter queues: a slot index per entry.
static TABLE: Global<WaiterTable<Slot>> = Global::new(WaiterTable::new());

/// `-ETIMEDOUT`.
const ETIMEDOUT: u64 = (-110i64) as u64;

#[derive(Clone, Copy)]
struct Slot(usize);

impl WaiterId for Slot {
    fn tid(self) -> usize {
        self.0
    }
}

struct Fx<'a>(RefCell<&'a mut Kernel>);

impl FutexKernel for Fx<'_> {
    type W = Slot;

    fn table<R>(&self, f: impl FnOnce(&mut WaiterTable<Slot>) -> R) -> R {
        f(&mut TABLE.get())
    }

    fn namespace(&self, _private: bool) -> u32 {
        let mut k = self.0.borrow_mut();
        k.me().pid.cast_unsigned()
    }

    fn read_u32(&self, uaddr: u64) -> Option<u32> {
        let mut k = self.0.borrow_mut();
        let mut b = [0u8; 4];
        k.me().space.copy_in(gva(uaddr), &mut b).then(|| u32::from_le_bytes(b))
    }

    fn write_u32(&self, uaddr: u64, v: u32) -> bool {
        let mut k = self.0.borrow_mut();
        k.me().space.copy_out(gva(uaddr), &v.to_le_bytes())
    }

    fn read_timespec(&self, uaddr: u64) -> Option<(i64, i64)> {
        let mut k = self.0.borrow_mut();
        let p = k.me();
        Some((p.space.get_u64(gva(uaddr))?.cast_signed(), p.space.get_u64(gva(uaddr + 8))?.cast_signed()))
    }

    fn now_us(&self) -> u64 {
        host::now_ns() / 1_000
    }

    fn utc_us(&self, _now_us: u64) -> Option<u64> {
        Some(host::wall_ns() / 1_000)
    }

    fn resume(&self, woken: &[Slot]) {
        let mut k = self.0.borrow_mut();
        for s in woken {
            let t = &mut k.tasks[s.0];
            if matches!(t.state, State::Blocked(Wait::Futex { .. })) {
                t.futex_woken = true;
                t.state = State::Ready;
            }
        }
    }

    fn wait(&self, uaddr: u64, val: u32, bitset: u32, deadline_at: u64, private: bool) -> u64 {
        let ns = self.namespace(private);
        let now = host::now_ns();
        let word = self.read_u32(uaddr);
        let mut k = self.0.borrow_mut();
        let i = k.cur;
        let p = &mut k.tasks[i];
        if core::mem::take(&mut p.futex_woken) {
            p.sleep_until = 0;
            return 0;
        }
        if p.sleep_until == 0 {
            p.sleep_until = if deadline_at == NEVER { u64::MAX } else { deadline_at.saturating_mul(1_000).max(1) };
        }
        if now >= p.sleep_until {
            p.sleep_until = 0;
            return ETIMEDOUT;
        }
        match word {
            None => {
                p.sleep_until = 0;
                body::EFAULT
            }
            Some(v) if v != val => {
                p.sleep_until = 0;
                body::EAGAIN
            }
            Some(_) => {
                let deadline = if p.sleep_until == u64::MAX { 0 } else { p.sleep_until };
                p.state = State::Blocked(Wait::Futex { deadline });
                TABLE.get().enqueue((ns, uaddr as usize), Slot(i), bitset);
                0
            }
        }
    }
}

/// `futex(uaddr, op, val, timeout, uaddr2, val3)` for the running slot.
pub fn futex(k: &mut Kernel, a: [u64; 6]) -> u64 {
    body::sys_futex(&Fx(RefCell::new(k)), a[0], a[1], a[2], a[3], a[4], a[5])
}

/// Wakes one waiter on `(tgid, uaddr)`: a thread's `CLONE_CHILD_CLEARTID` at exit.
pub fn wake_one(k: &mut Kernel, tgid: i32, uaddr: u64) {
    body::wake_key(&Fx(RefCell::new(k)), tgid.cast_unsigned(), uaddr as usize, 1);
}

/// Slot `i` stopped waiting for a reason other than a wake (a signal, its deadline, its exit): drop its entry.
pub fn forget(i: usize) {
    let _ = TABLE.get().purge(i);
}
