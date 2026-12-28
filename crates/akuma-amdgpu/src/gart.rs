//! GPUVM context 0 as a GART: a flat table of 4 KiB PTEs that maps a GPU virtual range onto
//! system RAM (the `gpumem=` block, `akuma-gpudev`'s `SYSMEM`).
//!
//! The model's weights do not fit the 512 MiB VRAM carveout, so the GPU must read them from
//! ordinary RAM. Context 0 (VMID 0, the one this driver's queue runs in) already translates
//! every address outside the system aperture through its page table; [`hub::hub_enable`]
//! gave it an empty one. [`enable`] gives it a real one: `PAGE_TABLE_DEPTH` 0 (the base
//! address names the PTE array itself), one PTE per 4 KiB page from `START` to `END`. The
//! table lives in VRAM; the RAM it maps is contiguous, so filling it is arithmetic.
//!
//! PTE bits: AMD's `amdgpu_vm.h` (`AMDGPU_PTE_*`, `AMDGPU_PTE_MTYPE_NV10`), memory types from
//! `soc21_enum.h`; register offsets and fields from `gc_11_5_0_offset.h` /
//! `gc_11_5_0_sh_mask.h` (all MIT, AMD, via OpenBSD's import). The flat-table GART and the
//! invalidation engine follow tinygrad's AM driver (`support/am/ip.py`, MIT); system pages
//! are mapped snooped and uncached, as it maps them.
//!
//! [`hub::hub_enable`]: crate::compute::hub_enable

use akuma_primitives::addr::PhysAddr;

use crate::Regs;
use crate::compute::{Block, set};

/// `AMDGPU_PTE_*`.
pub mod pte {
    pub const VALID: u64 = 1 << 0;
    pub const SYSTEM: u64 = 1 << 1;
    pub const SNOOPED: u64 = 1 << 2;
    pub const EXECUTABLE: u64 = 1 << 4;
    pub const READABLE: u64 = 1 << 5;
    pub const WRITEABLE: u64 = 1 << 6;
    /// `AMDGPU_PTE_FRAG(x)`: the page is part of an aligned run of `4 KiB << x`.
    pub const FRAG_SHIFT: u32 = 7;
    pub const FRAG_MASK: u64 = 0x1f << FRAG_SHIFT;
    /// `AMDGPU_PTE_MTYPE_NV10`: GFX10 and GFX11 keep the memory type at bit 48.
    pub const MTYPE_SHIFT: u32 = 48;
    /// Bits 12..47: the page's address.
    pub const ADDR_MASK: u64 = 0x0000_ffff_ffff_f000;
}

/// `soc21_enum.h` memory types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub enum Mtype {
    /// `MTYPE_NC` (= `MTYPE_C_RW_US`): cached in the GPU's L2, not kept coherent by the GPU;
    /// `gmc_v11_0_get_vm_pte`'s default. A host write is seen after a `GL2_INV`, a GPU write
    /// by the host after a `GL2_WB` (the fence's `RELEASE_MEM` does one).
    Cached = 0,
    /// `MTYPE_UC`: every access goes to memory (and, snooped, to the CPU's caches).
    Uncached = 3,
}

/// GPU page.
pub const PAGE: u64 = 4096;
/// The GPU's virtual address space on GFX11: 44 bits.
pub const VA_LIMIT: u64 = 1 << 44;

/// The PTE that maps one 4 KiB page of system RAM at `phys`, readable, writable and executable,
/// snooped.
#[must_use]
pub const fn system_pte(phys: PhysAddr, mtype: Mtype, frag: u32) -> u64 {
    (phys.get() & pte::ADDR_MASK)
        | pte::VALID
        | pte::SYSTEM
        | pte::SNOOPED
        | pte::EXECUTABLE
        | pte::READABLE
        | pte::WRITEABLE
        | ((frag as u64) << pte::FRAG_SHIFT) & pte::FRAG_MASK
        | (mtype as u64) << pte::MTYPE_SHIFT
}

/// A GART: GPU virtual `[va, va + bytes)` onto system RAM `[ram, ram + bytes)`, through a PTE
/// table whose system-physical address is `table`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gart {
    pub va: u64,
    pub ram: PhysAddr,
    pub bytes: u64,
    /// The PTE array, `table_bytes(bytes)` long, at a system-physical (VRAM carveout) address.
    pub table: u64,
    pub mtype: Mtype,
    /// `log2` of the fragment, in pages, every PTE claims (0: none). Only valid when `va`,
    /// `ram` and `bytes` are all multiples of `4 KiB << frag`.
    pub frag: u32,
}

/// Why a [`Gart`] was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// `va`, `ram`, `bytes` or `table` not page aligned, or `bytes` zero.
    Unaligned,
    /// The range passes the GPU's 44-bit address space.
    OutOfRange,
    /// The range overlaps the frame buffer or the system aperture, which context 0 never
    /// translates.
    Overlap,
    /// `frag` claims runs the alignment of `va`, `ram` or `bytes` does not give.
    Fragment,
    /// The table buffer handed to [`fill`] is the wrong size.
    Table,
}

/// Bytes of PTEs a GART of `bytes` needs.
#[must_use]
pub const fn table_bytes(bytes: u64) -> u64 {
    bytes / PAGE * 8
}

/// What context 0 does not translate: the frame buffer and the system aperture, as
/// `[start, end)` GPU addresses read from the hub.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Untranslated {
    pub fb: (u64, u64),
    pub aperture: (u64, u64),
}

impl Untranslated {
    /// From the raw `GCMC_VM_FB_LOCATION_BASE/TOP` (16 MiB units, `TOP` inclusive) and
    /// `GCMC_VM_SYSTEM_APERTURE_LOW/HIGH_ADDR` (256 KiB units, `HIGH` inclusive).
    #[must_use]
    pub const fn from_regs(fb_base: u32, fb_top: u32, ap_low: u32, ap_high: u32) -> Self {
        let fb0 = ((fb_base & 0x00ff_ffff) as u64) << 24;
        let fb1 = (((fb_top & 0x00ff_ffff) as u64) + 1) << 24;
        let ap0 = ((ap_low & 0x3fff_ffff) as u64) << 18;
        let ap1 = (((ap_high & 0x3fff_ffff) as u64) + 1) << 18;
        Self { fb: (fb0, fb1), aperture: (ap0, ap1) }
    }
}

impl Gart {
    /// # Errors
    /// See [`Error`].
    pub fn check(&self, keep_out: &Untranslated) -> Result<(), Error> {
        let aligned = self.va.is_multiple_of(PAGE) && self.ram.get().is_multiple_of(PAGE) && self.bytes.is_multiple_of(PAGE) && self.table.is_multiple_of(PAGE);
        if !aligned || self.bytes == 0 {
            return Err(Error::Unaligned);
        }
        let Some(end) = self.va.checked_add(self.bytes) else { return Err(Error::OutOfRange) };
        if end > VA_LIMIT {
            return Err(Error::OutOfRange);
        }
        let overlaps = |(s, e): (u64, u64)| s < e && self.va < e && s < end;
        if overlaps(keep_out.fb) || overlaps(keep_out.aperture) {
            return Err(Error::Overlap);
        }
        if self.frag > 0x1f {
            return Err(Error::Fragment);
        }
        let run = PAGE << self.frag;
        if !self.va.is_multiple_of(run) || !self.ram.get().is_multiple_of(run) || !self.bytes.is_multiple_of(run) {
            return Err(Error::Fragment);
        }
        Ok(())
    }

    /// The GPU address of RAM byte `off`.
    #[must_use]
    pub const fn gpu_addr(&self, off: u64) -> u64 {
        self.va + off
    }
}

/// Fill PTEs `first..first + out.len()` of `g`'s table into `out` (a caller streams a big table
/// through a small buffer).
///
/// # Errors
/// [`Error::Table`] if the run passes the end of the table.
pub fn fill(g: &Gart, first: u64, out: &mut [u64]) -> Result<(), Error> {
    let pages = g.bytes / PAGE;
    if first.checked_add(out.len() as u64).is_none_or(|e| e > pages) {
        return Err(Error::Table);
    }
    for (i, e) in out.iter_mut().enumerate() {
        *e = system_pte(g.ram + (first + i as u64) * PAGE, g.mtype, g.frag);
    }
    Ok(())
}

/// GC 11.5 registers this module programs, `(segment, offset)`, and their fields.
#[allow(missing_docs)]
pub mod regs {
    pub const GCMC_VM_FB_LOCATION_BASE: (usize, u32) = (0, 0x167c);
    pub const GCMC_VM_FB_LOCATION_TOP: (usize, u32) = (0, 0x167d);
    pub const GCVM_L2_CNTL3: (usize, u32) = (0, 0x15c2);
    pub const GCVM_L2_CNTL3__L2_CACHE_BIGK_FRAGMENT_SIZE: u32 = 0x000f_8000;
    pub const GCVM_L2_PROTECTION_FAULT_CNTL: (usize, u32) = (0, 0x15c8);
    pub const GCVM_L2_PROTECTION_FAULT_CNTL__CLEAR_PROTECTION_FAULT_STATUS_ADDR: u32 = 0x0000_0001;
    pub const GCVM_L2_PROTECTION_FAULT_STATUS: (usize, u32) = (0, 0x15cc);
    pub const GCVM_L2_PROTECTION_FAULT_ADDR_LO32: (usize, u32) = (0, 0x15cd);
    pub const GCVM_L2_PROTECTION_FAULT_ADDR_HI32: (usize, u32) = (0, 0x15ce);
    pub const GCVM_INVALIDATE_ENG17_REQ: (usize, u32) = (0, 0x16c0);
    pub const GCVM_INVALIDATE_ENG17_ADDR_RANGE_LO32: (usize, u32) = (0, 0x16f5);
    pub const GCVM_INVALIDATE_ENG17_ADDR_RANGE_HI32: (usize, u32) = (0, 0x16f6);
    pub const GCVM_INVALIDATE_ENG17_ACK: (usize, u32) = (0, 0x16d2);
    pub const GCVM_CONTEXT0_CNTL__PAGE_TABLE_BLOCK_SIZE: u32 = 0x0000_0078;
    pub const INV_REQ__PER_VMID_INVALIDATE_REQ: u32 = 0x0000_ffff;
    pub const INV_REQ__FLUSH_TYPE: u32 = 0x0007_0000;
    pub const INV_REQ__INVALIDATE_L2_PTES: u32 = 0x0008_0000;
    pub const INV_REQ__INVALIDATE_L2_PDE0: u32 = 0x0010_0000;
    pub const INV_REQ__INVALIDATE_L2_PDE1: u32 = 0x0020_0000;
    pub const INV_REQ__INVALIDATE_L2_PDE2: u32 = 0x0040_0000;
    pub const INV_REQ__INVALIDATE_L1_PTES: u32 = 0x0080_0000;
}

/// Take the VM fault the hub recorded, if any: its status and page, cleared so that it is reported once.
///
/// The order of `gmc_v11_0_process_interrupt`: a dummy read first, because the status may lag behind the fault on this
/// GRBM interface; then the status, the address, and the clear. Nothing else clears the status, so a fault left in it
/// would be reported against every later process's first launch.
pub fn take_fault<R: Regs>(gc: &mut Block<'_, R>) -> Option<(u32, u64)> {
    let _ = gc.read(regs::GCVM_L2_PROTECTION_FAULT_STATUS);
    let status = gc.read(regs::GCVM_L2_PROTECTION_FAULT_STATUS);
    if status == 0 {
        return None;
    }
    let lo = gc.read(regs::GCVM_L2_PROTECTION_FAULT_ADDR_LO32);
    let hi = gc.read(regs::GCVM_L2_PROTECTION_FAULT_ADDR_HI32);
    gc.modify(regs::GCVM_L2_PROTECTION_FAULT_CNTL, |v| v | regs::GCVM_L2_PROTECTION_FAULT_CNTL__CLEAR_PROTECTION_FAULT_STATUS_ADDR);
    Some((status, (u64::from(hi) << 32 | u64::from(lo)) << 12))
}

/// What the hub keeps context 0 away from, read from `gc`.
pub fn untranslated<R: Regs>(gc: &mut Block<'_, R>) -> Untranslated {
    use crate::compute::regs::{GCMC_VM_SYSTEM_APERTURE_HIGH_ADDR, GCMC_VM_SYSTEM_APERTURE_LOW_ADDR};
    Untranslated::from_regs(
        gc.read(regs::GCMC_VM_FB_LOCATION_BASE),
        gc.read(regs::GCMC_VM_FB_LOCATION_TOP),
        gc.read(GCMC_VM_SYSTEM_APERTURE_LOW_ADDR),
        gc.read(GCMC_VM_SYSTEM_APERTURE_HIGH_ADDR),
    )
}

/// The `GCVM_INVALIDATE_ENG17_REQ` value that drops every cached translation of `vmid`.
#[must_use]
pub const fn invalidate_request(vmid: u32) -> u32 {
    use regs::*;
    ((1 << vmid) & INV_REQ__PER_VMID_INVALIDATE_REQ)
        | INV_REQ__INVALIDATE_L2_PTES
        | INV_REQ__INVALIDATE_L2_PDE0
        | INV_REQ__INVALIDATE_L2_PDE1
        | INV_REQ__INVALIDATE_L2_PDE2
        | INV_REQ__INVALIDATE_L1_PTES
}

/// Why [`enable`] failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnableError {
    Gart(Error),
    /// The invalidation engine never acknowledged.
    InvalidateTimeout,
}

/// Point context 0 at `g`'s table (already filled and fenced by the caller), then invalidate
/// VMID 0's translations and wait for the hub to acknowledge.
///
/// Context 0 keeps its fault behaviour from [`crate::compute::hub_enable`]: a miss lands on the
/// fault page and is recorded in `GCVM_L2_PROTECTION_FAULT_STATUS`.
///
/// # Errors
/// A [`Gart`] that fails [`Gart::check`] against the hub's own ranges (nothing is written), or
/// an invalidation that times out.
pub fn enable<R: Regs>(gc: &mut Block<'_, R>, g: &Gart) -> Result<(), EnableError> {
    use crate::compute::regs::*;
    g.check(&untranslated(gc)).map_err(EnableError::Gart)?;
    let first = g.va / PAGE;
    let last = (g.va + g.bytes) / PAGE - 1;
    // The base names the PTE array (depth 0): a PDE with only VALID set, in VRAM (no SYSTEM bit).
    let base = g.table | pte::VALID;
    gc.write(GCVM_CONTEXT0_PAGE_TABLE_START_ADDR_LO32, first as u32);
    gc.write(GCVM_CONTEXT0_PAGE_TABLE_START_ADDR_HI32, (first >> 32) as u32);
    gc.write(GCVM_CONTEXT0_PAGE_TABLE_END_ADDR_LO32, last as u32);
    gc.write(GCVM_CONTEXT0_PAGE_TABLE_END_ADDR_HI32, (last >> 32) as u32);
    gc.write(GCVM_CONTEXT0_PAGE_TABLE_BASE_ADDR_LO32, base as u32);
    gc.write(GCVM_CONTEXT0_PAGE_TABLE_BASE_ADDR_HI32, (base >> 32) as u32);
    gc.modify(GCVM_CONTEXT0_CNTL, |v| {
        let v = set(v, GCVM_CONTEXT0_CNTL__ENABLE_CONTEXT, 1);
        let v = set(v, GCVM_CONTEXT0_CNTL__PAGE_TABLE_DEPTH, 0);
        set(v, regs::GCVM_CONTEXT0_CNTL__PAGE_TABLE_BLOCK_SIZE, 0)
    });
    invalidate(gc, 0)
}

/// Drop `vmid`'s cached translations through invalidation engine 17 and wait for its
/// acknowledgement (up to 100 ms).
///
/// The engine drops only pages inside its `ADDR_RANGE`, which resets to 0..0, and acknowledges
/// either way: without the full range here a rewritten table is silently ignored. The values
/// are the ones AMD's driver leaves in all 18 engines (read back on Linux).
///
/// # Errors
/// [`EnableError::InvalidateTimeout`].
pub fn invalidate<R: Regs>(gc: &mut Block<'_, R>, vmid: u32) -> Result<(), EnableError> {
    gc.write(regs::GCVM_INVALIDATE_ENG17_ADDR_RANGE_LO32, 0xffff_ffff);
    gc.write(regs::GCVM_INVALIDATE_ENG17_ADDR_RANGE_HI32, 0x1f);
    gc.write(regs::GCVM_INVALIDATE_ENG17_REQ, invalidate_request(vmid));
    for _ in 0..10_000 {
        if gc.read(regs::GCVM_INVALIDATE_ENG17_ACK) & (1 << vmid) != 0 {
            return Ok(());
        }
        gc.regs.delay_us(10);
    }
    Err(EnableError::InvalidateTimeout)
}

/// Set the L2 TLB's "big K" class to fragments of `4 KiB << size`.
///
/// Writes `GCVM_L2_CNTL3`'s `L2_CACHE_BIGK_FRAGMENT_SIZE`; returns the register before and after. The firmware leaves
/// 0; AMD's `gfxhub_v11_5_0_init_cache_regs` (MIT) sets 9 for 2 MiB pages, else 6. Takes effect
/// for translations cached after it: call before [`enable`], which invalidates.
pub fn set_bigk_fragment<R: Regs>(gc: &mut Block<'_, R>, size: u32) -> (u32, u32) {
    let before = gc.read(regs::GCVM_L2_CNTL3);
    let mask = regs::GCVM_L2_CNTL3__L2_CACHE_BIGK_FRAGMENT_SIZE;
    let after = (before & !mask) | ((size << mask.trailing_zeros()) & mask);
    gc.write(regs::GCVM_L2_CNTL3, after);
    (before, after)
}
