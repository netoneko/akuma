// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! The single-threaded `static` cell, and what the kernel reads of guest RAM: its page size and frame counts. RAM
//! itself is the machine's: it hands a region to `akuma-pmm` before [`crate::start`].

use core::cell::UnsafeCell;

pub const PAGE: u64 = 4096;

/// A `static` cell for a single-threaded kernel (no atomics, no second thread, and the host never re-enters it while
/// a call into it runs).
pub struct Global<T>(UnsafeCell<T>);

// SAFETY: single-threaded (above).
unsafe impl<T> Sync for Global<T> {}

impl<T> Global<T> {
    pub const fn new(v: T) -> Self {
        Self(UnsafeCell::new(v))
    }

    /// The contents. Callers hold the result only for the length of one operation.
    #[allow(clippy::mut_from_ref)]
    pub fn get(&self) -> &mut T {
        // SAFETY: single-threaded (above), and no caller keeps two results live at once.
        unsafe { &mut *self.0.get() }
    }

    /// The address of the contents, for handing to the host.
    pub fn addr(&self) -> usize {
        self.0.get() as usize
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
