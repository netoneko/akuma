// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! Physical memory: a region of this module's linear memory, handed to `akuma-pmm`, that the guest's page tables
//! and frames live in.
//!
//! "Physical address" is the linear address (`phys_base = 0`, the same model the Linux kernel on unkernel uses:
//! kernel and emulator share one memory), which is also `akuma_primitives::addr::phys_to_virt`'s identity. So the
//! native allocator and `akuma-mmu`'s checked physical copies serve this machine unchanged.

use akuma_pmm::{PmmConfig, PmmHooks};
use core::cell::UnsafeCell;

pub const PAGE: u64 = 4096;
const WASM_PAGE: u64 = 65536;

/// A `static` cell for a single-threaded module (this build has no atomics and no second thread).
pub struct Global<T>(UnsafeCell<T>);

// SAFETY: the module is single-threaded: no atomics feature, no shared memory, and the host never re-enters it
// while an export runs.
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

/// Claims `bytes` of fresh linear memory as guest RAM and gives all of it to the PMM. False if the host refuses
/// to grow.
#[must_use]
pub fn init(bytes: u64) -> bool {
    fn none(_: usize) -> usize {
        0
    }
    let pages = bytes.div_ceil(WASM_PAGE) as usize;
    let old = core::arch::wasm64::memory_grow::<0>(pages);
    if old == usize::MAX {
        return false;
    }
    // No ledgers and no quarantine: a freed frame is reused at once. There is nothing to reclaim under pressure.
    akuma_pmm::register_config(PmmConfig { cow_ref_ledger: false, pmm_uaf_quarantine: false, pmm_premature_free_check: false });
    akuma_pmm::register_hooks(PmmHooks { heap_reclaim: || 0, drain_retired: || 0, evict_clean_file_pages: none, shrink_page_cache: none });
    let base = old * WASM_PAGE as usize;
    akuma_pmm::init(base, pages * WASM_PAGE as usize, base);
    true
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
