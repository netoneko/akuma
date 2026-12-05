// SPDX-License-Identifier: BSD-2-Clause
// Copyright (C) 2026 Akuma contributors
//! The single-threaded `static` cell, and what the kernel reads of guest RAM: its page size and frame counts. RAM
//! itself is the machine's: it hands a region to `akuma-pmm` before [`crate::start`].

use spinning_top::Spinlock;

pub use spinning_top::guard::{MappedSpinlockGuard as Mapped, SpinlockGuard as Guard};
pub use akuma_primitives::TakeOnce;

pub const PAGE: u64 = 4096;

/// A kernel `static`: one borrow at a time, checked.
///
/// The kernel is single-threaded and the host never re-enters it while a call runs, so a borrow is never
/// contended; what the check catches is the kernel borrowing the same static twice (a nested call that reaches it
/// again), which with the `UnsafeCell` this replaced (until 2026-12-05) was two live `&mut` to one value.
/// It panics, naming the caller, instead. On wasm the lock is a plain load and store.
///
/// A buffer that must be lent for the program's life (the boot archive, the process table, the CPU) is a
/// [`TakeOnce`] instead: one `&'static mut`, a second take refused.
pub struct Global<T>(Spinlock<T>);

impl<T> Global<T> {
    pub const fn new(v: T) -> Self {
        Self(Spinlock::new(v))
    }

    /// The contents, until the guard drops. Panics if this static is already borrowed.
    #[track_caller]
    pub fn get(&self) -> Guard<'_, T> {
        match self.0.try_lock() {
            Some(g) => g,
            None => panic!("a kernel static was borrowed twice (re-entered)"),
        }
    }

    /// The address of the contents, for the host to write into between calls (no borrow is live then).
    pub fn addr(&self) -> usize {
        self.0.data_ptr() as usize
    }
}

/// Frames the guest RAM holds.
#[must_use]
pub fn frames_total() -> u64 {
    akuma_pmm::stats().0 as u64
}

/// Frames in use: handed out and not returned.
#[must_use]
pub fn frames_used() -> u64 {
    akuma_pmm::stats().1 as u64
}
