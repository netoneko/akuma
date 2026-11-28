//! The chip-address view of the register file: mt76's `mt7925_rr`,
//! `mt7925_wr` and `mt7925_rmw` over a raw [`Bus`], and the helpers
//! (`mt76_set`, `mt76_clear`, `mt76_rmw_field`, `____mt76_poll_msec`) built on
//! them.
//!
//! The card decodes 2 MiB of BAR0. A chip address below that is a BAR offset
//! already; above it, `__mt7925_reg_addr` looks it up in a fixed table of
//! windows, and an address in none of them goes through the **remap window**:
//! the high half of the address is written into `HIF_REMAP_L1` and the access
//! made at `HIF_REMAP_BASE_L1 + low half` (L1), or the whole address into
//! `HIF_REMAP_L2` (L2). The window's previous setting is remembered and put
//! back at the start of the *next* translated access, not at the end of this
//! one — the W0 trace shows exactly that order, so this does the same.

use crate::{Bus, regs};

/// One window of `fixed_map[]` in `__mt7925_reg_addr`: `phys` maps to BAR
/// offset `maps`, for `size` bytes (inclusive at the top, as mt76's `ofs >
/// size` test makes it).
struct Window {
    phys: u32,
    maps: u32,
    size: u32,
}

const fn w(phys: u32, maps: u32, size: u32) -> Window {
    Window { phys, maps, size }
}

/// `fixed_map[]`, in mt76's order — first match wins, and the order matters
/// where windows overlap (`0x7c500000` lies inside no earlier one, but the
/// trailing `{0, 0, 0}` entry matches address 0).
const FIXED: [Window; 52] = [
    w(0x830c_0000, 0x00_0000, 0x000_1000), // WF_MCU_BUS_CR_REMAP
    w(0x5400_0000, 0x00_2000, 0x000_1000), // WFDMA PCIE0 MCU DMA0
    w(0x5500_0000, 0x00_3000, 0x000_1000), // WFDMA PCIE0 MCU DMA1
    w(0x5600_0000, 0x00_4000, 0x000_1000), // WFDMA reserved
    w(0x5700_0000, 0x00_5000, 0x000_1000), // WFDMA MCU wrap CR
    w(0x5800_0000, 0x00_6000, 0x000_1000), // WFDMA PCIE1 MCU DMA0 (MEM_DMA)
    w(0x5900_0000, 0x00_7000, 0x000_1000), // WFDMA PCIE1 MCU DMA1
    w(0x820c_0000, 0x00_8000, 0x000_4000), // WF_UMAC_TOP (PLE)
    w(0x820c_8000, 0x00_c000, 0x000_2000), // WF_UMAC_TOP (PSE)
    w(0x820c_c000, 0x00_e000, 0x000_2000), // WF_UMAC_TOP (PP)
    w(0x7403_0000, 0x01_0000, 0x000_1000), // PCIe MAC
    w(0x820e_0000, 0x02_0000, 0x000_0400), // WF_LMAC_TOP BN0 (WF_CFG)
    w(0x820e_1000, 0x02_0400, 0x000_0200), // WF_LMAC_TOP BN0 (WF_TRB)
    w(0x820e_2000, 0x02_0800, 0x000_0400), // WF_LMAC_TOP BN0 (WF_AGG)
    w(0x820e_3000, 0x02_0c00, 0x000_0400), // WF_LMAC_TOP BN0 (WF_ARB)
    w(0x820e_4000, 0x02_1000, 0x000_0400), // WF_LMAC_TOP BN0 (WF_TMAC)
    w(0x820e_5000, 0x02_1400, 0x000_0800), // WF_LMAC_TOP BN0 (WF_RMAC)
    w(0x820c_e000, 0x02_1c00, 0x000_0200), // WF_LMAC_TOP (WF_SEC)
    w(0x820e_7000, 0x02_1e00, 0x000_0200), // WF_LMAC_TOP BN0 (WF_DMA)
    w(0x820c_f000, 0x02_2000, 0x000_1000), // WF_LMAC_TOP (WF_PF)
    w(0x820e_9000, 0x02_3400, 0x000_0200), // WF_LMAC_TOP BN0 (WF_WTBLOFF)
    w(0x820e_a000, 0x02_4000, 0x000_0200), // WF_LMAC_TOP BN0 (WF_ETBF)
    w(0x820e_b000, 0x02_4200, 0x000_0400), // WF_LMAC_TOP BN0 (WF_LPON)
    w(0x820e_c000, 0x02_4600, 0x000_0200), // WF_LMAC_TOP BN0 (WF_INT)
    w(0x820e_d000, 0x02_4800, 0x000_0800), // WF_LMAC_TOP BN0 (WF_MIB)
    w(0x820c_a000, 0x02_6000, 0x000_2000), // WF_LMAC_TOP BN0 (WF_MUCOP)
    w(0x820d_0000, 0x03_0000, 0x001_0000), // WF_LMAC_TOP (WF_WTBLON)
    w(0x4000_0000, 0x07_0000, 0x001_0000), // WF_UMAC_SYSRAM
    w(0x0040_0000, 0x08_0000, 0x001_0000), // WF_MCU_SYSRAM
    w(0x0041_0000, 0x09_0000, 0x001_0000), // WF_MCU_SYSRAM (configure register)
    w(0x820f_0000, 0x0a_0000, 0x000_0400), // WF_LMAC_TOP BN1 (WF_CFG)
    w(0x820f_1000, 0x0a_0600, 0x000_0200), // WF_LMAC_TOP BN1 (WF_TRB)
    w(0x820f_2000, 0x0a_0800, 0x000_0400), // WF_LMAC_TOP BN1 (WF_AGG)
    w(0x820f_3000, 0x0a_0c00, 0x000_0400), // WF_LMAC_TOP BN1 (WF_ARB)
    w(0x820f_4000, 0x0a_1000, 0x000_0400), // WF_LMAC_TOP BN1 (WF_TMAC)
    w(0x820f_5000, 0x0a_1400, 0x000_0800), // WF_LMAC_TOP BN1 (WF_RMAC)
    w(0x820f_7000, 0x0a_1e00, 0x000_0200), // WF_LMAC_TOP BN1 (WF_DMA)
    w(0x820f_9000, 0x0a_3400, 0x000_0200), // WF_LMAC_TOP BN1 (WF_WTBLOFF)
    w(0x820f_a000, 0x0a_4000, 0x000_0200), // WF_LMAC_TOP BN1 (WF_ETBF)
    w(0x820f_b000, 0x0a_4200, 0x000_0400), // WF_LMAC_TOP BN1 (WF_LPON)
    w(0x820f_c000, 0x0a_4600, 0x000_0200), // WF_LMAC_TOP BN1 (WF_INT)
    w(0x820f_d000, 0x0a_4800, 0x000_0800), // WF_LMAC_TOP BN1 (WF_MIB)
    w(0x820c_4000, 0x0a_8000, 0x000_4000), // WF_LMAC_TOP BN1 (WF_MUCOP)
    w(0x820b_0000, 0x0a_e000, 0x000_1000), // [APB2] WFSYS_ON
    w(0x8002_0000, 0x0b_0000, 0x001_0000), // WF_TOP_MISC_OFF
    w(0x8102_0000, 0x0c_0000, 0x001_0000), // WF_TOP_MISC_ON
    w(0x7c02_0000, 0x0d_0000, 0x001_0000), // CONN_INFRA, wfdma
    w(0x7c06_0000, 0x0e_0000, 0x001_0000), // CONN_INFRA, conn_host_csr_top
    w(0x7c00_0000, 0x0f_0000, 0x001_0000), // CONN_INFRA
    w(0x7002_0000, 0x1f_0000, 0x001_0000), // Reserved for CBTOP, can't switch
    w(0x7c50_0000, 0x06_0000, 0x200_0000), // remap
    w(0, 0, 0),                            // End
];

/// The register file seen through chip addresses. Owns the [`Bus`] and the
/// remap window's saved settings (`dev->backup_l1`, `dev->backup_l2`).
pub struct Hw<B> {
    pub bus: B,
    backup_l1: u32,
    backup_l2: u32,
}

impl<B: Bus> Hw<B> {
    pub const fn new(bus: B) -> Self {
        Self { bus, backup_l1: 0, backup_l2: 0 }
    }

    /// `mt7925_reg_remap_restore`.
    fn restore(&mut self) {
        if self.backup_l1 != 0 {
            self.bus.wr(regs::HIF_REMAP_L1, self.backup_l1);
            self.backup_l1 = 0;
        }
        if self.backup_l2 != 0 {
            self.bus.wr(regs::HIF_REMAP_L2, self.backup_l2);
            self.backup_l2 = 0;
        }
    }

    /// `mt76_mmio_rmw` on a BAR offset: always a read and a write.
    fn raw_rmw(&mut self, off: u32, mask: u32, val: u32) -> u32 {
        let v = val | (self.bus.rr(off) & !mask);
        self.bus.wr(off, v);
        v
    }

    /// `mt7925_reg_map_l1`.
    fn map_l1(&mut self, addr: u32) -> u32 {
        let offset = addr & regs::HIF_REMAP_L1_OFFSET;
        let base = addr >> 16;
        self.backup_l1 = self.bus.rr(regs::HIF_REMAP_L1);
        self.raw_rmw(regs::HIF_REMAP_L1, regs::HIF_REMAP_L1_MASK, base << 16);
        // "use read to push write"
        self.bus.rr(regs::HIF_REMAP_L1);
        regs::HIF_REMAP_BASE_L1 + offset
    }

    /// `mt7925_reg_map_l2`.
    fn map_l2(&mut self, addr: u32) -> u32 {
        let base = regs::HIF_REMAP_BASE_L2 >> 16;
        self.backup_l2 = self.bus.rr(regs::HIF_REMAP_L1);
        self.raw_rmw(regs::HIF_REMAP_L1, regs::HIF_REMAP_L1_MASK, base << 16);
        self.bus.wr(regs::HIF_REMAP_L2, addr);
        self.bus.rr(regs::HIF_REMAP_L1);
        regs::HIF_REMAP_BASE_L1
    }

    /// `__mt7925_reg_addr`: the BAR offset to access for chip address `addr`.
    /// May touch the remap window (and restore it from the previous call).
    pub fn translate(&mut self, addr: u32) -> u32 {
        if addr < 0x20_0000 {
            return addr;
        }
        self.restore();
        for win in &FIXED {
            if addr < win.phys {
                continue;
            }
            let ofs = addr - win.phys;
            if ofs > win.size {
                continue;
            }
            return win.maps + ofs;
        }
        if (0x1800_0000..0x18c0_0000).contains(&addr)
            || (0x7000_0000..0x7800_0000).contains(&addr)
            || (0x7c00_0000..0x7c40_0000).contains(&addr)
        {
            return self.map_l1(addr);
        }
        self.map_l2(addr)
    }

    /// `mt76_rr`.
    pub fn rr(&mut self, addr: u32) -> u32 {
        let off = self.translate(addr);
        self.bus.rr(off)
    }

    /// `mt76_wr`.
    pub fn wr(&mut self, addr: u32, v: u32) {
        let off = self.translate(addr);
        self.bus.wr(off, v);
    }

    /// `mt76_rmw`: `val | (old & !mask)`, written back. Returns the new value.
    pub fn rmw(&mut self, addr: u32, mask: u32, val: u32) -> u32 {
        let off = self.translate(addr);
        self.raw_rmw(off, mask, val)
    }

    /// `mt76_set`.
    pub fn set(&mut self, addr: u32, bits: u32) {
        self.rmw(addr, 0, bits);
    }

    /// `mt76_clear`.
    pub fn clear(&mut self, addr: u32, bits: u32) {
        self.rmw(addr, bits, 0);
    }

    /// `mt76_rmw_field`.
    pub fn rmw_field(&mut self, addr: u32, field: u32, val: u32) {
        self.rmw(addr, field, crate::field_prep(field, val));
    }

    /// `____mt76_poll_msec(dev, addr, mask, val, timeout_ms, tick_ms)`: read
    /// until `(v & mask) == val`, sleeping `tick_ms` between reads, at most
    /// `timeout_ms / tick_ms + 1` reads. Returns the last value read.
    ///
    /// # Errors
    ///
    /// `Err(last value)` when every read missed.
    pub fn poll(&mut self, addr: u32, mask: u32, val: u32, timeout_ms: u32, tick_ms: u32) -> Result<u32, u32> {
        let mut left = timeout_ms / tick_ms.max(1);
        loop {
            let v = self.rr(addr);
            if v & mask == val {
                return Ok(v);
            }
            self.bus.delay_us(1000 * tick_ms);
            if left == 0 {
                return Err(v);
            }
            left -= 1;
        }
    }

    /// `mt76_poll_msec` (tick 10 ms).
    ///
    /// # Errors
    ///
    /// As [`Hw::poll`].
    pub fn poll_msec(&mut self, addr: u32, mask: u32, val: u32, timeout_ms: u32) -> Result<u32, u32> {
        self.poll(addr, mask, val, timeout_ms, 10)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::vec::Vec;

    use super::*;

    /// Records every access; reads return `read_val`.
    struct Log {
        ops: Vec<(char, u32, u32)>,
        read_val: u32,
    }

    impl Bus for Log {
        fn rr(&mut self, off: u32) -> u32 {
            self.ops.push(('R', off, self.read_val));
            self.read_val
        }
        fn wr(&mut self, off: u32, v: u32) {
            self.ops.push(('W', off, v));
        }
        fn delay_us(&mut self, _: u32) {}
    }

    fn hw(read_val: u32) -> Hw<Log> {
        Hw::new(Log { ops: Vec::new(), read_val })
    }

    #[test]
    fn fixed_windows_translate_without_touching_the_bus() {
        let mut h = hw(0);
        assert_eq!(h.translate(regs::CONN_ON_LPCTL), 0xe_0010);
        assert_eq!(h.translate(regs::WFSYS_SW_RST), 0xf_0140);
        assert_eq!(h.translate(regs::UWFDMA0_GLO_CFG_EXT1), 0xd_42b4);
        assert_eq!(h.translate(regs::DMASHDL_SW_CONTROL), 0xd_6004);
        assert_eq!(h.translate(regs::WFDMA_DUMMY_CR), 0x2120);
        assert_eq!(h.translate(0xd_4208), 0xd_4208, "a BAR offset passes through");
        assert_eq!(h.bus.ops, []);
    }

    /// The chip id read at the start of the W0 trace, access for access:
    /// save, rmw, push-read, the read itself; the restore comes with the
    /// next translated access.
    #[test]
    fn l1_remap_matches_the_w0_trace() {
        let mut h = hw(0x184e_184d);
        let off = h.translate(regs::HW_CHIPID);
        assert_eq!(off, 0x13_0200);
        assert_eq!(
            h.bus.ops,
            [('R', 0x15_5024, 0x184e_184d), ('R', 0x15_5024, 0x184e_184d), ('W', 0x15_5024, 0x7001_184d), ('R', 0x15_5024, 0x184e_184d)]
        );
        h.bus.ops.clear();
        let _ = h.translate(regs::CONN_ON_LPCTL);
        assert_eq!(h.bus.ops, [('W', 0x15_5024, 0x184e_184d)], "the window is put back first");
        h.bus.ops.clear();
        let _ = h.translate(regs::CONN_ON_LPCTL);
        assert_eq!(h.bus.ops, [], "and only once");
    }

    #[test]
    fn emi_ctl_goes_through_l1() {
        let mut h = hw(0x184e_184d);
        assert_eq!(h.translate(regs::HW_EMI_CTL), 0x13_1100);
        assert_eq!(h.bus.ops[2], ('W', 0x15_5024, 0x1801_184d));
    }

    #[test]
    fn poll_reads_timeout_over_tick_plus_one_times() {
        let mut h = hw(0);
        assert_eq!(h.poll(0xd_4208, 1, 1, 50, 1), Err(0));
        assert_eq!(h.bus.ops.len(), 51);
        let mut h = hw(4);
        assert_eq!(h.poll(regs::CONN_ON_LPCTL, 4, 4, 50, 1), Ok(4));
        assert_eq!(h.bus.ops.len(), 1);
    }

    #[test]
    fn set_and_clear_are_a_read_and_a_write() {
        let mut h = hw(0x1010_b860);
        h.clear(0xd_4208, 0x1010_0005);
        assert_eq!(h.bus.ops, [('R', 0xd_4208, 0x1010_b860), ('W', 0xd_4208, 0x0000_b860)]);
    }
}
