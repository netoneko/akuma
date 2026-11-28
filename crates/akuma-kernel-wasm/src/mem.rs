// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! Physical memory: a region of this module's linear memory, handed to `akuma-pmm`, that the guest's page tables
//! and frames live in.
//!
//! "Physical address" is the linear address (`phys_base = 0`, the same model the Linux kernel on unkernel uses:
//! kernel and emulator share one memory), which is also `akuma_primitives::addr::phys_to_virt`'s identity. So the
//! native allocator and `akuma-mmu`'s checked physical copies serve this machine unchanged.

use akuma_pmm::{PmmConfig, PmmHooks};

const WASM_PAGE: u64 = 65536;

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
