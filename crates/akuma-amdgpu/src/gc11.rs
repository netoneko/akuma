//! GC 11.5 registers the driver reads to see how the graphics block is doing, as
//! `(segment, offset)` in GC's register segments (IP discovery gives each segment's base).
//!
//! Offsets from AMD's `gc_11_5_0_offset.h`; the bootload status register's GC 11.5 location
//! (`regRLC_RLCS_BOOTLOAD_STATUS_gc_11_0_1`) and its completion test from `gfx_v11_0.c`
//! (`gfx_v11_0_wait_for_rlc_autoload_complete`); field masks from `gc_11_0_0_sh_mask.h`. All
//! MIT, via OpenBSD's import.

/// `GRBM_STATUS`: bit 31 `GUI_ACTIVE` is the graphics block busy.
pub const GRBM_STATUS: (usize, u32) = (0, 0x0da4);
pub const GRBM_GUI_ACTIVE: u32 = 1 << 31;
/// `CP_STAT`: 0 when the command processor is idle.
pub const CP_STAT: (usize, u32) = (0, 0x0f40);
/// `GCVM_L2_PROTECTION_FAULT_STATUS`: nonzero after a GPU page fault.
pub const GCVM_L2_PROTECTION_FAULT_STATUS: (usize, u32) = (0, 0x15cc);
/// `RLC_RLCS_BOOTLOAD_STATUS` on GC 11.0.1/11.0.4/11.5.x.
pub const RLC_RLCS_BOOTLOAD_STATUS: (usize, u32) = (1, 0x4e7e);
pub const BOOTLOAD_GFX_INIT_DONE: u32 = 1 << 0;
pub const BOOTLOAD_RLC_GPM_IRAM_LOADED: u32 = 1 << 3;
pub const BOOTLOAD_RLC_GPM_IRAM_DONE: u32 = 1 << 4;
pub const BOOTLOAD_COMPLETE: u32 = 1 << 31;

/// RLC autoload has finished: every firmware piece is in place and the CP is idle.
#[must_use]
pub const fn autoload_complete(bootload_status: u32, cp_stat: u32) -> bool {
    cp_stat == 0 && bootload_status & BOOTLOAD_COMPLETE != 0
}
