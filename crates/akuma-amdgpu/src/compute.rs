//! GC 11.5 compute bring-up after the RLC autoload.
//!
//! The GFX hub's VMID 0, the MEC, one compute queue programmed straight into its HQD
//! registers (no MES, no KIQ), the doorbell aperture, and the PM4 packets the first tests send.
//!
//! The sequences follow AMD's `gfxhub_v11_5_0.c` (`gart_enable`), `gfx_v11_0.c`
//! (`cp_compute_enable`, `compute_mqd_init`, `kiq_init_register`, `ring_test_ring`),
//! `soc21.c` (`soc21_grbm_select`), `nbio_v7_11.c` (`enable_doorbell_aperture`) and
//! `gmc_v11_0.c` (`get_vm_pde`); register offsets and masks are generated from
//! `gc_11_5_0_offset.h`/`gc_11_5_0_sh_mask.h`, PM4 opcodes from `nvd.h`, `MTYPE_UC` from
//! `soc21_enum.h`. All MIT, via OpenBSD's import.
#![allow(non_upper_case_globals)]

use crate::Regs;
use crate::discovery::Ip;

/// GC registers as `(segment, offset)` and their field masks.
#[allow(missing_docs)]
pub mod regs {
    // (segment, offset) from gc_11_5_0_offset.h
    pub const GCMC_VM_MX_L1_TLB_CNTL: (usize, u32) = (0, 0x1683);
    pub const GCVM_L2_CNTL: (usize, u32) = (0, 0x15c0);
    pub const GCVM_L2_CNTL2: (usize, u32) = (0, 0x15c1);
    pub const GCVM_CONTEXT0_CNTL: (usize, u32) = (0, 0x168c);
    pub const GCMC_VM_AGP_BASE: (usize, u32) = (0, 0x1680);
    pub const GCMC_VM_AGP_BOT: (usize, u32) = (0, 0x167f);
    pub const GCMC_VM_AGP_TOP: (usize, u32) = (0, 0x167e);
    pub const GCMC_VM_SYSTEM_APERTURE_LOW_ADDR: (usize, u32) = (0, 0x1681);
    pub const GCMC_VM_SYSTEM_APERTURE_HIGH_ADDR: (usize, u32) = (0, 0x1682);
    pub const GCMC_VM_SYSTEM_APERTURE_DEFAULT_ADDR_LSB: (usize, u32) = (0, 0x15a8);
    pub const GCMC_VM_SYSTEM_APERTURE_DEFAULT_ADDR_MSB: (usize, u32) = (0, 0x15a9);
    pub const GCVM_L2_PROTECTION_FAULT_DEFAULT_ADDR_LO32: (usize, u32) = (0, 0x15cf);
    pub const GCVM_L2_PROTECTION_FAULT_DEFAULT_ADDR_HI32: (usize, u32) = (0, 0x15d0);
    pub const GCVM_CONTEXT0_PAGE_TABLE_BASE_ADDR_LO32: (usize, u32) = (0, 0x16f7);
    pub const GCVM_CONTEXT0_PAGE_TABLE_BASE_ADDR_HI32: (usize, u32) = (0, 0x16f8);
    pub const GCVM_CONTEXT0_PAGE_TABLE_START_ADDR_LO32: (usize, u32) = (0, 0x1717);
    pub const GCVM_CONTEXT0_PAGE_TABLE_START_ADDR_HI32: (usize, u32) = (0, 0x1718);
    pub const GCVM_CONTEXT0_PAGE_TABLE_END_ADDR_LO32: (usize, u32) = (0, 0x1737);
    pub const GCVM_CONTEXT0_PAGE_TABLE_END_ADDR_HI32: (usize, u32) = (0, 0x1738);
    pub const CP_MEC_CNTL: (usize, u32) = (1, 0x0802);
    pub const GRBM_GFX_CNTL: (usize, u32) = (1, 0x0900);
    pub const CP_PQ_WPTR_POLL_CNTL: (usize, u32) = (0, 0x1e23);
    pub const CP_PQ_STATUS: (usize, u32) = (0, 0x1e58);
    pub const CP_HQD_EOP_BASE_ADDR: (usize, u32) = (0, 0x1fce);
    pub const CP_HQD_EOP_BASE_ADDR_HI: (usize, u32) = (0, 0x1fcf);
    pub const CP_HQD_EOP_CONTROL: (usize, u32) = (0, 0x1fd0);
    pub const CP_HQD_PQ_DOORBELL_CONTROL: (usize, u32) = (0, 0x1fb8);
    pub const CP_HQD_ACTIVE: (usize, u32) = (0, 0x1fab);
    pub const CP_HQD_DEQUEUE_REQUEST: (usize, u32) = (0, 0x1fc1);
    pub const SPI_COMPUTE_QUEUE_RESET: (usize, u32) = (0, 0x1f73);
    pub const RLC_SAFE_MODE: (usize, u32) = (1, 0x0980);
    pub const RLC_SAFE_MODE__CMD: u32 = 0x0000_0001;
    pub const RLC_SAFE_MODE__MESSAGE: u32 = 0x0000_001e;
    pub const CP_HQD_PQ_RPTR: (usize, u32) = (0, 0x1fb3);
    pub const CP_HQD_PQ_WPTR_LO: (usize, u32) = (0, 0x1fdf);
    pub const CP_HQD_PQ_WPTR_HI: (usize, u32) = (0, 0x1fe0);
    pub const CP_MQD_BASE_ADDR: (usize, u32) = (0, 0x1fa9);
    pub const CP_MQD_BASE_ADDR_HI: (usize, u32) = (0, 0x1faa);
    pub const CP_MQD_CONTROL: (usize, u32) = (0, 0x1fcb);
    pub const CP_HQD_PQ_BASE: (usize, u32) = (0, 0x1fb1);
    pub const CP_HQD_PQ_BASE_HI: (usize, u32) = (0, 0x1fb2);
    pub const CP_HQD_PQ_CONTROL: (usize, u32) = (0, 0x1fba);
    pub const CP_HQD_PQ_RPTR_REPORT_ADDR: (usize, u32) = (0, 0x1fb4);
    pub const CP_HQD_PQ_RPTR_REPORT_ADDR_HI: (usize, u32) = (0, 0x1fb5);
    pub const CP_HQD_PQ_WPTR_POLL_ADDR: (usize, u32) = (0, 0x1fb6);
    pub const CP_HQD_PQ_WPTR_POLL_ADDR_HI: (usize, u32) = (0, 0x1fb7);
    pub const CP_MEC_DOORBELL_RANGE_LOWER: (usize, u32) = (0, 0x1dfc);
    pub const CP_MEC_DOORBELL_RANGE_UPPER: (usize, u32) = (0, 0x1dfd);
    pub const CP_HQD_VMID: (usize, u32) = (0, 0x1fac);
    pub const CP_HQD_PERSISTENT_STATE: (usize, u32) = (0, 0x1fad);
    pub const SCRATCH_REG0: (usize, u32) = (1, 0x2040);
    // field masks from gc_11_5_0_sh_mask.h
    pub const GCMC_VM_MX_L1_TLB_CNTL__ENABLE_L1_TLB: u32 = 0x00000001;
    pub const GCMC_VM_MX_L1_TLB_CNTL__SYSTEM_ACCESS_MODE: u32 = 0x00000018;
    pub const GCMC_VM_MX_L1_TLB_CNTL__SYSTEM_APERTURE_UNMAPPED_ACCESS: u32 = 0x00000020;
    pub const GCMC_VM_MX_L1_TLB_CNTL__ENABLE_ADVANCED_DRIVER_MODEL: u32 = 0x00000040;
    pub const GCMC_VM_MX_L1_TLB_CNTL__ECO_BITS: u32 = 0x00000780;
    pub const GCMC_VM_MX_L1_TLB_CNTL__MTYPE: u32 = 0x00003800;
    pub const GCVM_L2_CNTL__ENABLE_L2_CACHE: u32 = 0x00000001;
    pub const GCVM_L2_CNTL__ENABLE_L2_FRAGMENT_PROCESSING: u32 = 0x00000002;
    pub const GCVM_L2_CNTL__ENABLE_DEFAULT_PAGE_OUT_TO_SYSTEM_MEMORY: u32 = 0x00000800;
    pub const GCVM_L2_CNTL__L2_PDE0_CACHE_TAG_GENERATION_MODE: u32 = 0x00000100;
    pub const GCVM_L2_CNTL__PDE_FAULT_CLASSIFICATION: u32 = 0x00040000;
    pub const GCVM_L2_CNTL__CONTEXT1_IDENTITY_ACCESS_MODE: u32 = 0x00180000;
    pub const GCVM_L2_CNTL__IDENTITY_MODE_FRAGMENT_SIZE: u32 = 0x03e00000;
    pub const GCVM_L2_CNTL2__INVALIDATE_ALL_L1_TLBS: u32 = 0x00000001;
    pub const GCVM_L2_CNTL2__INVALIDATE_L2_CACHE: u32 = 0x00000002;
    pub const GCVM_CONTEXT0_CNTL__ENABLE_CONTEXT: u32 = 0x00000001;
    pub const GCVM_CONTEXT0_CNTL__PAGE_TABLE_DEPTH: u32 = 0x00000006;
    pub const GCVM_CONTEXT0_CNTL__RETRY_PERMISSION_OR_INVALID_PAGE_FAULT: u32 = 0x00000080;
    pub const CP_MEC_CNTL__MEC_ME1_HALT: u32 = 0x40000000;
    pub const CP_MEC_CNTL__MEC_ME2_HALT: u32 = 0x10000000;
    pub const GRBM_GFX_CNTL__PIPEID: u32 = 0x00000003;
    pub const GRBM_GFX_CNTL__MEID: u32 = 0x0000000c;
    pub const GRBM_GFX_CNTL__VMID: u32 = 0x000000f0;
    pub const GRBM_GFX_CNTL__QUEUEID: u32 = 0x00000700;
    pub const CP_PQ_WPTR_POLL_CNTL__EN: u32 = 0x80000000;
    pub const CP_PQ_STATUS__DOORBELL_ENABLE: u32 = 0x00000002;
    pub const CP_HQD_EOP_CONTROL__EOP_SIZE: u32 = 0x0000003f;
    pub const CP_HQD_PQ_DOORBELL_CONTROL__DOORBELL_OFFSET: u32 = 0x0ffffffc;
    pub const CP_HQD_PQ_DOORBELL_CONTROL__DOORBELL_SOURCE: u32 = 0x10000000;
    pub const CP_HQD_PQ_DOORBELL_CONTROL__DOORBELL_EN: u32 = 0x40000000;
    pub const CP_HQD_PQ_DOORBELL_CONTROL__DOORBELL_HIT: u32 = 0x80000000;
    pub const CP_MQD_CONTROL__VMID: u32 = 0x0000000f;
    pub const CP_HQD_PQ_CONTROL__QUEUE_SIZE: u32 = 0x0000003f;
    pub const CP_HQD_PQ_CONTROL__RPTR_BLOCK_SIZE: u32 = 0x00003f00;
    pub const CP_HQD_PQ_CONTROL__UNORD_DISPATCH: u32 = 0x10000000;
    pub const CP_HQD_PQ_CONTROL__TUNNEL_DISPATCH: u32 = 0x20000000;
    pub const CP_HQD_PQ_CONTROL__PRIV_STATE: u32 = 0x40000000;
    pub const CP_HQD_PQ_CONTROL__KMD_QUEUE: u32 = 0x80000000;
    pub const CP_HQD_PERSISTENT_STATE__PRELOAD_SIZE: u32 = 0x0003ff00;
}

use regs::*;

/// `MTYPE_UC` (`soc21_enum.h`).
pub const MTYPE_UC: u32 = 3;
/// `regCP_*_DEFAULT` values `gfx_v11_0.c` starts each HQD field from.
pub const CP_HQD_EOP_CONTROL_DEFAULT: u32 = 0x0000_0006;
pub const CP_MQD_CONTROL_DEFAULT: u32 = 0x0000_0100;
pub const CP_HQD_PQ_CONTROL_DEFAULT: u32 = 0x0030_8509;
pub const CP_HQD_PERSISTENT_STATE_DEFAULT: u32 = 0x0be0_5501;
/// `GFX11_MEC_HPD_SIZE`: the EOP buffer, bytes.
pub const EOP_BYTES: u64 = 2048;
/// NBIO `RCC_DEV0_EPF0_0_RCC_DOORBELL_APER_EN` (segment 2) and its enable bit.
pub const NBIO_DOORBELL_APER_EN: (usize, u32) = (2, 0xc0);
pub const BIF_DOORBELL_APER_EN: u32 = 1;
/// `PACKET3_SET_UCONFIG_REG_START`: `SET_UCONFIG_REG` names a register relative to this.
pub const UCONFIG_REG_START: u32 = 0xc000;

/// `value` placed in the field `mask` selects.
#[must_use]
pub const fn field(mask: u32, value: u32) -> u32 {
    (value << mask.trailing_zeros()) & mask
}

/// `old` with the field `mask` replaced by `value` (`REG_SET_FIELD`).
#[must_use]
pub const fn set(old: u32, mask: u32, value: u32) -> u32 {
    (old & !mask) | field(mask, value)
}

/// Register access through an IP block's segment bases.
pub struct Block<'a, R: Regs> {
    pub regs: &'a mut R,
    pub ip: &'a Ip,
}

impl<R: Regs> Block<'_, R> {
    /// The absolute dword index of `(segment, offset)`.
    ///
    /// # Panics
    /// A segment the IP does not have: the register tables are wrong for this chip.
    #[must_use]
    pub fn index(&self, (seg, off): (usize, u32)) -> u32 {
        self.ip.reg(seg, off).expect("register segment missing from IP discovery")
    }
    pub fn read(&mut self, r: (usize, u32)) -> u32 {
        let i = self.index(r);
        self.regs.read(i)
    }
    pub fn write(&mut self, r: (usize, u32), v: u32) {
        let i = self.index(r);
        self.regs.write(i, v);
    }
    pub fn modify(&mut self, r: (usize, u32), f: impl FnOnce(u32) -> u32) {
        let v = self.read(r);
        self.write(r, f(v));
    }
}

/// Where VMID 0's fault and default pages and its (empty) page table are, as system physical
/// addresses, page aligned.
#[derive(Clone, Copy, Debug)]
pub struct Hub {
    /// Unmapped accesses inside the system aperture land here.
    pub default_page: u64,
    /// Protection faults land here.
    pub fault_page: u64,
    /// A zeroed page: context 0's single-level page table, every entry invalid.
    pub page_table: u64,
}

/// `gfxhub_v11_5_0_gart_enable` for a driver that only uses the system aperture.
///
/// The firmware already set the FB window and the aperture (both read back nonzero once GFX is
/// up), so this disables AGP, sets the default and fault pages, turns on the L1 TLB in
/// system-access mode 3, the L2 cache, and context 0 with an empty one-page table over page
/// 0 (the GART is not used), then invalidates.
pub fn hub_enable<R: Regs>(gc: &mut Block<'_, R>, h: &Hub) {
    // No AGP aperture: BOT above TOP. The firmware left it covering system pages 0..16 MiB.
    gc.write(GCMC_VM_AGP_BASE, 0);
    gc.write(GCMC_VM_AGP_BOT, 0x00ff_ffff);
    gc.write(GCMC_VM_AGP_TOP, 0);
    gc.write(GCMC_VM_SYSTEM_APERTURE_DEFAULT_ADDR_LSB, (h.default_page >> 12) as u32);
    gc.write(GCMC_VM_SYSTEM_APERTURE_DEFAULT_ADDR_MSB, (h.default_page >> 44) as u32);
    gc.write(GCVM_L2_PROTECTION_FAULT_DEFAULT_ADDR_LO32, (h.fault_page >> 12) as u32);
    gc.write(GCVM_L2_PROTECTION_FAULT_DEFAULT_ADDR_HI32, (h.fault_page >> 44) as u32);

    gc.modify(GCMC_VM_MX_L1_TLB_CNTL, |v| {
        let v = set(v, GCMC_VM_MX_L1_TLB_CNTL__ENABLE_L1_TLB, 1);
        let v = set(v, GCMC_VM_MX_L1_TLB_CNTL__SYSTEM_ACCESS_MODE, 3);
        let v = set(v, GCMC_VM_MX_L1_TLB_CNTL__ENABLE_ADVANCED_DRIVER_MODEL, 1);
        let v = set(v, GCMC_VM_MX_L1_TLB_CNTL__SYSTEM_APERTURE_UNMAPPED_ACCESS, 0);
        let v = set(v, GCMC_VM_MX_L1_TLB_CNTL__ECO_BITS, 0);
        set(v, GCMC_VM_MX_L1_TLB_CNTL__MTYPE, MTYPE_UC)
    });
    gc.modify(GCVM_L2_CNTL, |v| {
        let v = set(v, GCVM_L2_CNTL__ENABLE_L2_CACHE, 1);
        let v = set(v, GCVM_L2_CNTL__ENABLE_L2_FRAGMENT_PROCESSING, 0);
        let v = set(v, GCVM_L2_CNTL__ENABLE_DEFAULT_PAGE_OUT_TO_SYSTEM_MEMORY, 1);
        let v = set(v, GCVM_L2_CNTL__L2_PDE0_CACHE_TAG_GENERATION_MODE, 0);
        let v = set(v, GCVM_L2_CNTL__PDE_FAULT_CLASSIFICATION, 0);
        let v = set(v, GCVM_L2_CNTL__CONTEXT1_IDENTITY_ACCESS_MODE, 1);
        set(v, GCVM_L2_CNTL__IDENTITY_MODE_FRAGMENT_SIZE, 0)
    });

    // Context 0: a one-level table at `page_table` (a PDE: physical address | VALID) over
    // the page range [0, 0].
    let pd = h.page_table | 1;
    gc.write(GCVM_CONTEXT0_PAGE_TABLE_BASE_ADDR_LO32, pd as u32);
    gc.write(GCVM_CONTEXT0_PAGE_TABLE_BASE_ADDR_HI32, (pd >> 32) as u32);
    gc.write(GCVM_CONTEXT0_PAGE_TABLE_START_ADDR_LO32, 0);
    gc.write(GCVM_CONTEXT0_PAGE_TABLE_START_ADDR_HI32, 0);
    gc.write(GCVM_CONTEXT0_PAGE_TABLE_END_ADDR_LO32, 0);
    gc.write(GCVM_CONTEXT0_PAGE_TABLE_END_ADDR_HI32, 0);
    gc.modify(GCVM_CONTEXT0_CNTL, |v| {
        let v = set(v, GCVM_CONTEXT0_CNTL__ENABLE_CONTEXT, 1);
        let v = set(v, GCVM_CONTEXT0_CNTL__PAGE_TABLE_DEPTH, 0);
        set(v, GCVM_CONTEXT0_CNTL__RETRY_PERMISSION_OR_INVALID_PAGE_FAULT, 0)
    });
    gc.modify(GCVM_L2_CNTL2, |v| {
        let v = set(v, GCVM_L2_CNTL2__INVALIDATE_ALL_L1_TLBS, 1);
        set(v, GCVM_L2_CNTL2__INVALIDATE_L2_CACHE, 1)
    });
}

/// Let the MEC run (`gfx_v11_0_cp_compute_enable`, non-RS64, no MES KIQ): clear both halts.
pub fn mec_unhalt<R: Regs>(gc: &mut Block<'_, R>) {
    gc.modify(CP_MEC_CNTL, |v| set(set(v, CP_MEC_CNTL__MEC_ME1_HALT, 0), CP_MEC_CNTL__MEC_ME2_HALT, 0));
    gc.regs.delay_us(50);
}

/// `SH_MEM_CONFIG`, `GRBM_CNTL` and `TCP_CNTL` (GC segment 1, 0, 1) and their fields.
pub const SH_MEM_CONFIG: (usize, u32) = (1, 0x09e4);
pub const SH_MEM_BASES: (usize, u32) = (1, 0x09e3);
pub const SH_MEM_BASES__PRIVATE_BASE: u32 = 0x0000_ffff;
pub const SH_MEM_BASES__SHARED_BASE: u32 = 0xffff_0000;
/// The apertures AMD gives every compute VMID, as bits 63:48 of each base.
///
/// From `gfx_v11_0_init_compute_vmid`: `LDS_APP_BASE` 0x1, `SCRATCH_APP_BASE` 0x2. Generic (flat) pointers
/// to LDS land in 0x0001_xxxx_xxxx_xxxx and to scratch in 0x0002_xxxx_xxxx_xxxx, far above the
/// GART window.
pub const LDS_APP_BASE: u32 = 0x1;
pub const SCRATCH_APP_BASE: u32 = 0x2;
pub const SH_MEM_CONFIG__ADDRESS_MODE: u32 = 0x0000_0001;
pub const SH_MEM_CONFIG__ALIGNMENT_MODE: u32 = 0x0000_000c;
pub const SH_MEM_CONFIG__INITIAL_INST_PREFETCH: u32 = 0x0000_c000;
/// `SH_MEM_ADDRESS_MODE_64`, `SH_MEM_ALIGNMENT_MODE_UNALIGNED` (`soc21_enum.h`).
pub const SH_MEM_ADDRESS_MODE_64: u32 = 0;
pub const SH_MEM_ALIGNMENT_MODE_UNALIGNED: u32 = 3;
pub const GRBM_CNTL: (usize, u32) = (0, 0x0da0);
pub const GRBM_CNTL__READ_TIMEOUT: u32 = 0x0000_00ff;
pub const TCP_CNTL: (usize, u32) = (1, 0x19a2);
/// `golden_settings_gc_11_0`: `TCP_CNTL` bit 29 set.
pub const TCP_CNTL_GOLDEN: u32 = 0x2000_0000;

/// `DEFAULT_SH_MEM_CONFIG` (`gfx_v11_0.c`): 64-bit addressing, unaligned access allowed,
/// instruction prefetch 3.
#[must_use]
pub const fn default_sh_mem_config() -> u32 {
    field(SH_MEM_CONFIG__ADDRESS_MODE, SH_MEM_ADDRESS_MODE_64)
        | field(SH_MEM_CONFIG__ALIGNMENT_MODE, SH_MEM_ALIGNMENT_MODE_UNALIGNED)
        | field(SH_MEM_CONFIG__INITIAL_INST_PREFETCH, 3)
}

/// What shaders need before the first dispatch, for VMID 0.
///
/// The GC 11 golden `TCP_CNTL` bit
/// (`gfx_v11_0_init_golden_registers`), `GRBM_CNTL.READ_TIMEOUT`, `SH_MEM_CONFIG`
/// (`gfx_v11_0_constants_init`) and `SH_MEM_BASES`.
///
/// AMD leaves VMID 0's bases at 0 because it
/// runs no compute there; we do, and with both bases 0 the LDS and scratch apertures coincide at
/// address 0, so a kernel that reaches scratch through a generic pointer faults at page 0. VMID
/// 0 gets the compute VMIDs' apertures instead. Idempotent.
pub fn shader_setup<R: Regs>(gc: &mut Block<'_, R>) {
    gc.modify(TCP_CNTL, |v| v | TCP_CNTL_GOLDEN);
    gc.modify(GRBM_CNTL, |v| set(v, GRBM_CNTL__READ_TIMEOUT, 0xff));
    grbm_select(gc, 0, 0, 0);
    gc.write(SH_MEM_CONFIG, default_sh_mem_config());
    gc.write(SH_MEM_BASES, field(SH_MEM_BASES__SHARED_BASE, LDS_APP_BASE) | field(SH_MEM_BASES__PRIVATE_BASE, SCRATCH_APP_BASE));
}

/// `soc21_grbm_select`: which ME/pipe/queue the banked `CP_HQD_*` registers address.
pub fn grbm_select<R: Regs>(gc: &mut Block<'_, R>, me: u32, pipe: u32, queue: u32) {
    let v = field(GRBM_GFX_CNTL__PIPEID, pipe) | field(GRBM_GFX_CNTL__MEID, me) | field(GRBM_GFX_CNTL__QUEUEID, queue);
    gc.write(GRBM_GFX_CNTL, v);
}

/// One compute queue: its slot and where its pieces are, as GPU (MC) addresses.
#[derive(Clone, Copy, Debug)]
pub struct Queue {
    pub me: u32,
    pub pipe: u32,
    pub queue: u32,
    /// The ring, `ring_bytes` long, a power of two of at least 256 bytes, 256-aligned.
    pub ring: u64,
    pub ring_bytes: u32,
    /// [`EOP_BYTES`], 256-aligned.
    pub eop: u64,
    /// The MQD's page (the firmware saves queue state there).
    pub mqd: u64,
    /// Where the CP reports its read pointer, 8 bytes.
    pub rptr_report: u64,
    /// The write-pointer poll address (polling stays off), 8 bytes.
    pub wptr_poll: u64,
    /// The doorbell, in dwords from the start of the doorbell BAR.
    pub doorbell_dw: u32,
}

/// Why [`Queue`] was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueError {
    RingSize(u32),
    Unaligned(&'static str),
    /// The HQD stayed active through a dequeue request and a queue reset.
    Busy,
}

/// `order_base_2(n)` for a power of two.
const fn log2(n: u64) -> u32 {
    n.ilog2()
}

impl Queue {
    fn check(&self) -> Result<(), QueueError> {
        if self.ring_bytes < 256 || !self.ring_bytes.is_power_of_two() {
            return Err(QueueError::RingSize(self.ring_bytes));
        }
        for (name, a, align) in [("ring", self.ring, 256), ("eop", self.eop, 256), ("mqd", self.mqd, 4096), ("rptr_report", self.rptr_report, 8), ("wptr_poll", self.wptr_poll, 8)] {
            if a % align != 0 {
                return Err(QueueError::Unaligned(name));
            }
        }
        Ok(())
    }

    /// `CP_HQD_PQ_CONTROL` (`gfx_v11_0_compute_mqd_init`, a kernel queue).
    #[must_use]
    pub const fn pq_control(&self) -> u32 {
        let v = set(CP_HQD_PQ_CONTROL_DEFAULT, CP_HQD_PQ_CONTROL__QUEUE_SIZE, log2(self.ring_bytes as u64 / 4) - 1);
        let v = set(v, CP_HQD_PQ_CONTROL__RPTR_BLOCK_SIZE, log2(4096 / 4) - 1);
        let v = set(v, CP_HQD_PQ_CONTROL__UNORD_DISPATCH, 1);
        let v = set(v, CP_HQD_PQ_CONTROL__TUNNEL_DISPATCH, 0);
        let v = set(v, CP_HQD_PQ_CONTROL__PRIV_STATE, 1);
        set(v, CP_HQD_PQ_CONTROL__KMD_QUEUE, 1)
    }

    /// `CP_HQD_PQ_DOORBELL_CONTROL` with the doorbell on.
    #[must_use]
    pub const fn doorbell_control(&self) -> u32 {
        field(CP_HQD_PQ_DOORBELL_CONTROL__DOORBELL_OFFSET, self.doorbell_dw) | field(CP_HQD_PQ_DOORBELL_CONTROL__DOORBELL_EN, 1)
    }

    /// `CP_HQD_EOP_CONTROL`: `EOP_SIZE` such that 2^(EOP_SIZE+1) dwords = [`EOP_BYTES`].
    #[must_use]
    pub const fn eop_control() -> u32 {
        set(CP_HQD_EOP_CONTROL_DEFAULT, CP_HQD_EOP_CONTROL__EOP_SIZE, log2(EOP_BYTES / 4) - 1)
    }
}

/// Program and activate `q`, then point GRBM back at ME0/pipe 0/queue 0.
///
/// `gfx_v11_0_kiq_init_register`'s order, values from `gfx_v11_0_compute_mqd_init`. The doorbell
/// range opens from dword 0 up to the MEC's current upper bound.
///
/// # Errors
/// A malformed queue, or an HQD that stays active after a dequeue request.
pub fn hqd_load<R: Regs>(gc: &mut Block<'_, R>, q: &Queue) -> Result<(), QueueError> {
    q.check()?;
    grbm_select(gc, q.me, q.pipe, q.queue);
    let r = hqd_load_selected(gc, q);
    grbm_select(gc, 0, 0, 0);
    r
}

/// How [`queue_stop`] ended the queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stopped {
    /// It was not active.
    Idle,
    /// It finished what it was running.
    Drained,
    /// It was running something that did not end; the queue reset killed it.
    Reset,
}

/// Stop queue (`me`, `pipe`, `queue`), killing what it runs if it does not finish in [`STOP_US`].
///
/// To be called **before** the memory the queue uses is touched: a running queue still fetches from its ring and writes
/// its pointers.
///
/// # Errors
/// [`QueueError::Busy`] if even the reset leaves it active.
pub fn queue_stop<R: Regs>(gc: &mut Block<'_, R>, me: u32, pipe: u32, queue: u32) -> Result<Stopped, QueueError> {
    grbm_select(gc, me, pipe, queue);
    let r = stop_selected(gc);
    grbm_select(gc, 0, 0, 0);
    r
}

/// How long a queue may take to go idle after each request, microseconds.
pub const STOP_US: u32 = 100_000;

fn wait_inactive<R: Regs>(gc: &mut Block<'_, R>) -> bool {
    for _ in 0..STOP_US {
        if gc.read(CP_HQD_ACTIVE) & 1 == 0 {
            return true;
        }
        gc.regs.delay_us(1);
    }
    false
}

/// A dequeue request (1) waits for the waves in flight. If they do not end: request 2 and `SPI_COMPUTE_QUEUE_RESET`,
/// with the RLC in safe mode, as `mes_v11_0_reset_queue_mmio` does for a compute queue.
fn stop_selected<R: Regs>(gc: &mut Block<'_, R>) -> Result<Stopped, QueueError> {
    if gc.read(CP_HQD_ACTIVE) & 1 == 0 {
        return Ok(Stopped::Idle);
    }
    gc.write(CP_HQD_DEQUEUE_REQUEST, 1);
    if wait_inactive(gc) {
        return Ok(Stopped::Drained);
    }
    gc.write(RLC_SAFE_MODE, field(RLC_SAFE_MODE__CMD, 1) | field(RLC_SAFE_MODE__MESSAGE, 1));
    for _ in 0..STOP_US {
        if gc.read(RLC_SAFE_MODE) & RLC_SAFE_MODE__CMD == 0 {
            break;
        }
        gc.regs.delay_us(1);
    }
    gc.write(CP_HQD_DEQUEUE_REQUEST, 2);
    gc.write(SPI_COMPUTE_QUEUE_RESET, 1);
    let stopped = wait_inactive(gc);
    gc.write(RLC_SAFE_MODE, RLC_SAFE_MODE__CMD);
    if stopped { Ok(Stopped::Reset) } else { Err(QueueError::Busy) }
}

fn hqd_load_selected<R: Regs>(gc: &mut Block<'_, R>, q: &Queue) -> Result<(), QueueError> {
    gc.modify(CP_PQ_WPTR_POLL_CNTL, |v| set(v, CP_PQ_WPTR_POLL_CNTL__EN, 0));
    let eop = q.eop >> 8;
    gc.write(CP_HQD_EOP_BASE_ADDR, eop as u32);
    gc.write(CP_HQD_EOP_BASE_ADDR_HI, (eop >> 32) as u32);
    gc.write(CP_HQD_EOP_CONTROL, Queue::eop_control());
    gc.write(CP_HQD_PQ_DOORBELL_CONTROL, q.doorbell_control());
    stop_selected(gc)?;
    // Whether or not this call stopped it: a request left pending would take the new queue down as soon as it is active.
    gc.write(CP_HQD_DEQUEUE_REQUEST, 0);
    gc.write(CP_HQD_PQ_RPTR, 0);
    gc.write(CP_HQD_PQ_WPTR_LO, 0);
    gc.write(CP_HQD_PQ_WPTR_HI, 0);
    gc.write(CP_MQD_BASE_ADDR, (q.mqd as u32) & 0xffff_fffc);
    gc.write(CP_MQD_BASE_ADDR_HI, (q.mqd >> 32) as u32);
    gc.write(CP_MQD_CONTROL, set(CP_MQD_CONTROL_DEFAULT, CP_MQD_CONTROL__VMID, 0));
    let ring = q.ring >> 8;
    gc.write(CP_HQD_PQ_BASE, ring as u32);
    gc.write(CP_HQD_PQ_BASE_HI, (ring >> 32) as u32);
    gc.write(CP_HQD_PQ_CONTROL, q.pq_control());
    gc.write(CP_HQD_PQ_RPTR_REPORT_ADDR, (q.rptr_report as u32) & 0xffff_fffc);
    gc.write(CP_HQD_PQ_RPTR_REPORT_ADDR_HI, ((q.rptr_report >> 32) as u32) & 0xffff);
    gc.write(CP_HQD_PQ_WPTR_POLL_ADDR, (q.wptr_poll as u32) & 0xffff_fffc);
    gc.write(CP_HQD_PQ_WPTR_POLL_ADDR_HI, ((q.wptr_poll >> 32) as u32) & 0xffff);
    gc.write(CP_MEC_DOORBELL_RANGE_LOWER, 0);
    gc.write(CP_HQD_PQ_DOORBELL_CONTROL, q.doorbell_control());
    gc.write(CP_HQD_PQ_WPTR_LO, 0);
    gc.write(CP_HQD_PQ_WPTR_HI, 0);
    gc.write(CP_HQD_VMID, 0);
    gc.write(CP_HQD_PERSISTENT_STATE, set(CP_HQD_PERSISTENT_STATE_DEFAULT, CP_HQD_PERSISTENT_STATE__PRELOAD_SIZE, 0x55));
    gc.write(CP_HQD_ACTIVE, 1);
    gc.modify(CP_PQ_STATUS, |v| set(v, CP_PQ_STATUS__DOORBELL_ENABLE, 1));
    Ok(())
}

/// PM4 packets (`nvd.h`).
pub mod pm4 {
    use crate::GpuAddr;

    pub const NOP: u32 = 0x10;
    pub const WRITE_DATA: u32 = 0x37;
    pub const SET_UCONFIG_REG: u32 = 0x79;
    /// `WRITE_DATA` `DST_SEL` 5: memory, written directly.
    pub const DST_SEL_MEMORY: u32 = 5;
    pub const WR_CONFIRM: u32 = 1 << 20;

    /// `PACKET3(op, n)`: `n` is the payload length less one.
    #[must_use]
    pub const fn header(op: u32, payload_dwords: u32) -> u32 {
        (3 << 30) | (((payload_dwords - 1) & 0x3fff) << 16) | ((op & 0xff) << 8)
    }

    /// Write `value` to the uconfig register at absolute dword index `reg`.
    #[must_use]
    pub const fn set_uconfig_reg(reg: u32, value: u32) -> [u32; 3] {
        [header(SET_UCONFIG_REG, 2), reg - super::UCONFIG_REG_START, value]
    }

    pub const RELEASE_MEM: u32 = 0x49;
    /// `CACHE_FLUSH_AND_INV_TS_EVENT` (`soc21_enum.h`).
    pub const CACHE_FLUSH_AND_INV_TS_EVENT: u32 = 0x14;

    /// A fence (`gfx_v11_0_ring_emit_fence`, 64-bit, no interrupt): once all earlier work is
    /// done, write back GL2 and write `seq` to `addr` (8-byte aligned).
    #[must_use]
    pub const fn release_mem(addr: GpuAddr, seq: u64) -> [u32; 8] {
        let addr = addr.get();
        let gcr_seq = 1 << 22;
        let gcr_gl2_wb = 1 << 21;
        let gcr_glm_inv = 1 << 13;
        let gcr_glm_wb = 1 << 12;
        let cache_policy = 3 << 25;
        let event = CACHE_FLUSH_AND_INV_TS_EVENT | (5 << 8);
        let data_sel_64 = 2 << 29;
        [
            header(RELEASE_MEM, 7),
            gcr_seq | gcr_gl2_wb | gcr_glm_inv | gcr_glm_wb | cache_policy | event,
            data_sel_64,
            addr as u32,
            (addr >> 32) as u32,
            seq as u32,
            (seq >> 32) as u32,
            0,
        ]
    }

    pub const EVENT_WRITE: u32 = 0x46;
    /// `CS_PARTIAL_FLUSH` (`soc21_enum.h`) and its `EVENT_INDEX` (`nvd.h`).
    pub const CS_PARTIAL_FLUSH: u32 = 0x07;
    pub const EVENT_INDEX_CS_PARTIAL_FLUSH: u32 = 4;

    /// Make the CP wait until every earlier dispatch on the queue has finished before it reads
    /// on: the barrier between two dependent kernels queued back to back.
    #[must_use]
    pub const fn cs_partial_flush() -> [u32; 2] {
        [header(EVENT_WRITE, 1), CS_PARTIAL_FLUSH | (EVENT_INDEX_CS_PARTIAL_FLUSH << 8)]
    }

    pub const ACQUIRE_MEM: u32 = 0x58;
    /// `PACKET3_ACQUIRE_MEM_GCR_CNTL_*` (`nvd.h`): what an acquire invalidates or writes back.
    pub mod gcr {
        pub const GLI_INV: u32 = 1 << 0;
        pub const GLM_WB: u32 = 1 << 4;
        pub const GLM_INV: u32 = 1 << 5;
        pub const GLK_WB: u32 = 1 << 6;
        pub const GLK_INV: u32 = 1 << 7;
        pub const GLV_INV: u32 = 1 << 8;
        pub const GL1_INV: u32 = 1 << 9;
        pub const GL2_INV: u32 = 1 << 14;
        pub const GL2_WB: u32 = 1 << 15;
        /// Everything: the instruction (GLI), scalar (GLK), vector (GLV), GL1, metadata (GLM)
        /// and GL2 caches.
        pub const ALL: u32 = GLI_INV | GLM_WB | GLM_INV | GLK_WB | GLK_INV | GLV_INV | GL1_INV | GL2_INV | GL2_WB;
    }

    /// Invalidate (and write back) the shader caches over the whole address space.
    ///
    /// What an HSA dispatch packet's acquire fence does. Without it a kernel
    /// loaded where another one was runs the old one's instructions out of the instruction
    /// cache, and reads the old kernel arguments out of the scalar cache.
    #[must_use]
    pub const fn acquire_mem(gcr_cntl: u32) -> [u32; 8] {
        [header(ACQUIRE_MEM, 7), 0, 0xffff_ffff, 0x00ff_ffff, 0, 0, 0x0000_000a, gcr_cntl & 0x7ffff]
    }

    /// Write `value` to GPU address `addr` (dword aligned), waiting for the write to land.
    #[must_use]
    pub const fn write_data(addr: GpuAddr, value: u32) -> [u32; 5] {
        let addr = addr.get();
        [header(WRITE_DATA, 4), (DST_SEL_MEMORY << 8) | WR_CONFIRM, (addr as u32) & !3, (addr >> 32) as u32, value]
    }
}
