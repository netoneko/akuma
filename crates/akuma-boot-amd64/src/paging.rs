//! x86_64 4-level page tables **for the kernel's own mappings**: map, unmap,
//! translate — the machine half of `crates/akuma-kernel-amd64/src/paging.rs`, extracted so a
//! composed kernel can make kernel mappings without inheriting the module.
//!
//! `boot.s` (in this crate) leaves the machine on a fixed identity map of the
//! first 64 GiB built from 2 MiB pages; this is the first code that can
//! *change* a mapping, which is the prerequisite for anything that maps a
//! device window, protects a region, or addresses memory beyond what the boot
//! tables cover.
//!
//! What deliberately stays in each kernel's own `paging` module:
//!
//! * **`activate`** — switching CR3. The full kernel publishes every switch to
//!   `akuma-mmu`'s per-core live-L0 registry (so a dropped `UserAddressSpace`
//!   cannot free tables a core still runs); a single-vCPU kernel with no user
//!   address spaces has nothing to publish. Same reason `drop_identity_map`
//!   here is split into [`clear_identity_slot`] (pure table edit) and the
//!   caller's own CR3 reload.
//! * **the self-test suite** — `akuma-selftest` is a whole-kernel affair.
//!
//! Two `Prot`s, and why they stay two (kept from the original module's docs):
//! [`PteProt`] is the **page-table** vocabulary — what the hardware is told;
//! `akuma_mmap::Prot` is the **region** vocabulary — what a mapping is
//! *supposed* to be. The type and the encoder are `akuma-pte-amd64`'s,
//! re-exported so `crate::paging::{MemAttr, PteProt}` call sites are unchanged.

use akuma_pagetable::PhysMap;
use akuma_pagetable::amd64 as walk;

use crate::phys::phys_to_virt;

/// The error code the CPU pushes for vector 14, asked as questions — the crate's
/// (`akuma-pte-amd64`), re-exported for the fault paths of whichever kernel
/// pulls this.
pub use akuma_pte_amd64::PageFaultCode;

/// The page-permission vocabulary and its encoder — `akuma-pte-amd64`'s,
/// re-exported.
pub use akuma_pte_amd64::{MemAttr, PteProt};

pub(crate) const PAGE_SIZE: usize = akuma_pte_amd64::PAGE_SIZE;

/// The physmap, as `akuma-pagetable` asks for it.
///
/// `phys_to_virt` asserts the frame is inside [`crate::phys::PHYSMAP_LIMIT`]:
/// the moment the PMM is given memory above that, a table frame stops being
/// reachable, and the failure mode of *not* asserting is a page fault with no
/// IDT installed — a triple-fault and a guest that vanishes with no output.
pub struct Physmap;

impl PhysMap for Physmap {
    fn table_addr(pa: u64) -> usize {
        phys_to_virt(pa) as usize
    }
}

/// The active top-level table, from `CR3`.
#[must_use]
pub fn active_root() -> u64 {
    read_cr3()
}

fn read_cr3() -> u64 {
    akuma_cpu::ctlreg::cr3() & akuma_pte_amd64::ADDR_MASK
}

/// Map `[pa, pa + len)` as device memory in the device window and return the
/// `len` bytes at `pa` as a register window.
///
/// The one place that vouches "these bytes are device registers" for a physical
/// range: every page is mapped [`MemAttr::Device`] for the kernel's lifetime
/// (the device window is never torn down), so a safe
/// [`akuma_primitives::mmio::MmioWindow`] over it cannot name memory the CPU may
/// serve from cache. Mapping allocates page-table frames, so it must run after
/// `mem`'s bring-up.
#[must_use]
pub fn map_device_window(pa: u64, len: u64) -> Option<akuma_primitives::mmio::MmioWindow> {
    use crate::phys::DEVMAP_BASE;
    let first = pa & !(PAGE_SIZE as u64 - 1);
    let last = (pa + len).div_ceil(PAGE_SIZE as u64) * PAGE_SIZE as u64;
    let mut p = first;
    while p < last {
        if !map_page((DEVMAP_BASE + p) as usize, p, PteProt::KERNEL_RW, MemAttr::Device) {
            return None;
        }
        p += PAGE_SIZE as u64;
    }
    // SAFETY: `[pa, pa + len)` is covered by the pages just mapped Device above,
    // for the kernel's lifetime. Callers name the access widths and offsets.
    Some(unsafe { akuma_primitives::mmio::MmioWindow::new((DEVMAP_BASE + pa) as usize, len as usize) })
}

/// The two tables that map a framebuffer lying above the physmap
/// ([`map_high_framebuffer`]): the device window's PDPT and one page directory.
/// Statics, because the console comes up before the PMM does; written once, on the
/// boot CPU, before any other core or address space exists.
static FB_PDPT: akuma_pagetable::Table = akuma_pagetable::Table::zeroed();
static FB_PD: akuma_pagetable::Table = akuma_pagetable::Table::zeroed();

/// How far up [`map_high_framebuffer`] reaches: one PML4 slot, the device window.
pub const HIGH_FB_LIMIT: u64 = 512 << 30;

/// Map a firmware framebuffer `[pa, pa + len)` that lies **above the physmap** into the
/// device window (`DEVMAP_BASE + pa`), and return that virtual address.
///
/// GOP leaves the framebuffer in the GPU's prefetchable BAR, which on a machine with
/// a resizable BAR is far above RAM: yoga7's is at 288 GiB (`0x48_0000_0000`), past
/// the 64 GiB `boot.s` maps, and the console wants it before `mem`'s bring-up, so
/// neither the physmap nor [`map_device_window`] (which allocates its tables) can
/// reach it. Two static tables can: 2 MiB pages over the framebuffer's own 2 MiB
/// regions in one directory, that directory in the device window's PDPT, the PDPT
/// in root slot 257, which every later root aliases (`akuma_mmu`'s
/// `SHARED_PML4_SLOTS`); [`map_device_window`] walks through them afterwards like
/// any other table.
///
/// The pages select PAT entry 4 (the PDE's PAT bit), the entry the framebuffer
/// console programs write-combining before its first pixel store; until then it is
/// the firmware's WB, which under the BAR's UC MTRR is UC — slow, never wrong.
///
/// `None` unless the range is non-empty, starts at or above the physmap, ends at or
/// below [`HIGH_FB_LIMIT`], lies within one GiB (one directory), and slot 257 is still
/// empty — so it maps at most once, and only before anything else used the window.
#[must_use]
pub fn map_high_framebuffer(pa: akuma_primitives::addr::PhysAddr, len: u64) -> Option<u64> {
    use crate::phys::{DEVMAP_BASE, KERNEL_VMA, PHYSMAP_LIMIT};
    const DEV_SLOT: usize = 257;
    const PDE_LARGE: u64 = 0x83; // present, writable, PS
    const PDE_PAT: u64 = 1 << 12;
    const TABLE: u64 = 0x03; // present, writable
    let pa = pa.get();
    let end = pa.checked_add(len)?;
    if len == 0 || pa < PHYSMAP_LIMIT || end > HIGH_FB_LIMIT || pa >> 30 != (end - 1) >> 30 {
        return None;
    }
    let root = read_cr3();
    if akuma_pagetable::entry::<Physmap>(root, DEV_SLOT) != 0 {
        return None;
    }
    let two_mib = 1u64 << 21;
    for r in (pa / two_mib)..=((end - 1) / two_mib) {
        FB_PD.set((r % 512) as usize, (r * two_mib) | PDE_LARGE | PDE_PAT);
    }
    FB_PDPT.set(((pa >> 30) % 512) as usize, (FB_PD.addr() as u64 - KERNEL_VMA) | TABLE);
    // Both tables are complete before the root points at them (x86 stores retire in
    // order; the fence stops the compiler reordering the relaxed stores). The slot was
    // empty, so no stale translation can exist and nothing needs invalidating.
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
    akuma_pagetable::set_entry::<Physmap>(root, DEV_SLOT, (FB_PDPT.addr() as u64 - KERNEL_VMA) | TABLE);
    Some(DEVMAP_BASE + pa)
}

/// Invalidate one page's TLB entry.
///
/// Core-local (`invlpg`); on amd64 a multi-core kernel must send an IPI to
/// every other core that could hold the translation — there is no broadcast
/// form. This file edits only the boot-time kernel tables, where core-local is
/// complete.
fn invlpg(va: usize) {
    akuma_cpu::tlb::invlpg(va);
}

/// Map `va` to `pa` in the **active** address space.
pub fn map_page(va: usize, pa: u64, prot: PteProt, attr: MemAttr) -> bool {
    map_page_in(read_cr3(), va, pa, prot, attr)
}

/// Map `va` to `pa` in the address space rooted at `root`.
///
/// Taking the root as a parameter rather than always reading `CR3` is what lets
/// a process's tables be built *before* they are activated. Intermediate tables
/// come straight from the PMM and are not tracked: these are the kernel's own
/// mappings, which are never torn down.
pub fn map_page_in(root: u64, va: usize, pa: u64, prot: PteProt, attr: MemAttr) -> bool {
    assert_eq!(va % PAGE_SIZE, 0, "va must be page aligned");
    assert_eq!(pa % PAGE_SIZE as u64, 0, "pa must be page aligned");

    let leaf = akuma_pte_amd64::leaf(pa, prot, attr, false);
    let mapped = walk::map_leaf::<Physmap>(root, va, leaf, prot.user, || {
        akuma_pmm::alloc_page().map(|f| f as u64)
    });
    if mapped {
        invlpg(va);
    }
    mapped
}

/// Write `entry`, as it is, into the 4 KiB user leaf for `va` in `root`,
/// building user-accessible tables on the way down.
///
/// For entries that are not built from a protection: a demand-paging record
/// (`akuma_tokio_kernel_core::lazy_record`, not present), or a leaf moved whole from another
/// slot of the same root (`mremap`), which carries its frame, its CoW marker and
/// its dirty bit with it. A new present page goes through [`map_page_in`].
///
/// Whatever the slot held is overwritten: a caller replacing a present page
/// unmaps it (and settles its frame) first, or that frame leaks. `false` when a
/// table frame cannot be had or the path meets a large page.
pub fn set_leaf_in(root: u64, va: usize, entry: u64) -> bool {
    assert_eq!(va % PAGE_SIZE, 0, "va must be page aligned");
    let set = walk::map_leaf::<Physmap>(root, va, entry, true, || akuma_pmm::alloc_page().map(|f| f as u64));
    if set {
        // The slot may have held a translation a TLB still caches.
        invlpg(va);
    }
    set
}

/// Remove the mapping for `va` in the active address space.
pub fn unmap_page(va: usize) -> Option<u64> {
    unmap_page_in(read_cr3(), va)
}

/// Remove the mapping for `va` in the address space rooted at `root`.
pub fn unmap_page_in(root: u64, va: usize) -> Option<u64> {
    let frame = walk::unmap::<Physmap>(root, va)?;
    invlpg(va);
    Some(frame)
}

/// Resolve `va` in the active address space.
///
/// Walks rather than trusting a shadow structure, so it reports what the
/// *hardware* would do.
pub fn translate(va: usize) -> Option<u64> {
    translate_in(read_cr3(), va)
}

/// Resolve `va` in the address space rooted at `root`.
pub fn translate_in(root: u64, va: usize) -> Option<u64> {
    walk::translate::<Physmap>(root, va)
}

/// Clear PML4 slot 0 — the trampoline's identity map — **without** touching CR3.
///
/// Split out of the full kernel's `drop_identity_map` because the CR3 reload
/// that makes the edit take effect is each kernel's own business (the full
/// kernel republishes to `akuma-mmu`'s live-L0 registry around it; a kernel
/// with one core and no user tables can plain `load_cr3`). The caller **must**
/// reload CR3 (or otherwise flush) after this, or the stale low translations
/// stay live.
pub fn clear_identity_slot() {
    let root = read_cr3();
    walk::clear_root_slot::<Physmap>(root, 0);
}

#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    /// `boot.s`'s page directories, one per GiB, contiguous: entry `i` maps `[i * 2 MiB, (i + 1) * 2 MiB)`. In
    /// `.bootbss`, whose VMA is its LMA, so the symbol's address is physical. Shared by the identity map and the
    /// physmap, and by every kernel root and every AP, which copy only the PML4.
    static __pd0: u8;
}

/// The page directory covering 2 MiB-region `i` of `boot.s`'s identity/physmap map, and the entry's index in it.
/// One directory per GiB, contiguous.
///
/// # Panics
/// If `i` is not one of the `PHYSMAP_PDS` directories.
#[cfg(target_arch = "x86_64")]
#[must_use]
pub fn boot_pd(i: usize) -> (&'static akuma_pagetable::Table, usize) {
    assert!(i < 512 * crate::phys::PHYSMAP_PDS, "2 MiB region outside the boot page directories");
    let pd0 = phys_to_virt((&raw const __pd0) as u64) as usize;
    // SAFETY: `__pd0..` is `PHYSMAP_PDS` contiguous 4 KiB-aligned page directories in `.bootbss`, live for the
    // whole boot and never freed; `i` was checked to name one of them.
    (unsafe { akuma_pagetable::Table::at(pd0 + (i / 512) * 4096) }, i % 512)
}
