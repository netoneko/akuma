//! Register addresses and bits, named as mt76 names them
//! (`mt792x_regs.h`, `mt7925/regs.h`, `dma.h`).
//!
//! Addresses at or above `0x200000` are **chip addresses**, which
//! [`crate::hw::Hw`] translates into BAR offsets (`__mt7925_reg_addr`); below
//! it they already are BAR offsets. Which one a constant is follows mt76's
//! definition, so a register reads the same here as in the C.

/// `MT_CONN_ON_LPCTL`: driver/firmware ownership of the chip.
pub const CONN_ON_LPCTL: u32 = 0x7c06_0010;
pub const PCIE_LPCR_HOST_SET_OWN: u32 = 1 << 0;
pub const PCIE_LPCR_HOST_CLR_OWN: u32 = 1 << 1;
pub const PCIE_LPCR_HOST_OWN_SYNC: u32 = 1 << 2;

/// `MT_CONN_ON_MISC` and its `MT_TOP_MISC2_FW_N9_RDY` field: the WM CPU is up.
pub const CONN_ON_MISC: u32 = 0x7c06_00f0;
pub const TOP_MISC2_FW_N9_RDY: u32 = 0b11;

pub const HW_CHIPID: u32 = 0x7001_0200;
pub const HW_REV: u32 = 0x7001_0204;
pub const HW_EMI_CTL: u32 = 0x1801_1100;
pub const HW_EMI_CTL_SLPPROT_EN: u32 = 1 << 1;

/// `mt792x_wfsys_reset`'s register for everything but the MT7921.
pub const WFSYS_SW_RST: u32 = 0x7c00_0140;
pub const WFSYS_SW_RST_B: u32 = 1 << 0;
pub const WFSYS_SW_INIT_DONE: u32 = 1 << 4;

// ---- the L1/L2 remap window (BAR offsets) ----
pub const HIF_REMAP_L1: u32 = 0x15_5024;
pub const HIF_REMAP_L1_MASK: u32 = 0xffff_0000;
pub const HIF_REMAP_L1_OFFSET: u32 = 0x0000_ffff;
pub const HIF_REMAP_BASE_L1: u32 = 0x13_0000;
pub const HIF_REMAP_L2: u32 = 0x0120;
pub const HIF_REMAP_BASE_L2: u32 = 0x1850_0000;

// ---- PCIe MAC (BAR offsets) ----
pub const PCIE_MAC_INT_ENABLE: u32 = 0x1_0188;
pub const PCIE_MAC_PM: u32 = 0x1_0194;
pub const PCIE_MAC_PM_L0S_DIS: u32 = 1 << 8;

// ---- WFDMA0 (BAR offsets, `MT_WFDMA0(ofs)` = 0xd4000 + ofs) ----
pub const WFDMA0_BASE: u32 = 0xd_4000;
pub const WFDMA0_RST: u32 = WFDMA0_BASE + 0x100;
pub const WFDMA0_RST_LOGIC_RST: u32 = 1 << 4;
pub const WFDMA0_RST_DMASHDL_ALL_RST: u32 = 1 << 5;
/// `MT_MCU_CMD`: MCU-to-host software interrupt status.
pub const MCU_CMD: u32 = WFDMA0_BASE + 0x1f0;
pub const MCU_CMD_WAKE_RX_PCIE: u32 = 1 << 0;
pub const MCU2HOST_SW_INT_ENA: u32 = WFDMA0_BASE + 0x1f4;
pub const WFDMA0_HOST_INT_STA: u32 = WFDMA0_BASE + 0x200;
pub const WFDMA0_HOST_INT_ENA: u32 = WFDMA0_BASE + 0x204;
pub const WFDMA0_GLO_CFG: u32 = WFDMA0_BASE + 0x208;
pub const GLO_CFG_TX_DMA_EN: u32 = 1 << 0;
pub const GLO_CFG_TX_DMA_BUSY: u32 = 1 << 1;
pub const GLO_CFG_RX_DMA_EN: u32 = 1 << 2;
pub const GLO_CFG_RX_DMA_BUSY: u32 = 1 << 3;
pub const GLO_CFG_DMA_SIZE: u32 = 0b11 << 4;
pub const GLO_CFG_TX_WB_DDONE: u32 = 1 << 6;
pub const GLO_CFG_FIFO_DIS_CHECK: u32 = 1 << 11;
pub const GLO_CFG_FIFO_LITTLE_ENDIAN: u32 = 1 << 12;
pub const GLO_CFG_RX_WB_DDONE: u32 = 1 << 13;
pub const GLO_CFG_CSR_DISP_BASE_PTR_CHAIN_EN: u32 = 1 << 15;
pub const GLO_CFG_OMIT_RX_INFO_PFET2: u32 = 1 << 21;
pub const GLO_CFG_OMIT_RX_INFO: u32 = 1 << 27;
pub const GLO_CFG_OMIT_TX_INFO: u32 = 1 << 28;
pub const GLO_CFG_CLK_GAT_DIS: u32 = 1 << 30;
pub const WFDMA0_RST_DTX_PTR: u32 = WFDMA0_BASE + 0x20c;
pub const WFDMA0_RST_DRX_PTR: u32 = WFDMA0_BASE + 0x280;
pub const WFDMA0_INT_RX_PRI: u32 = WFDMA0_BASE + 0x298;
pub const WFDMA0_INT_TX_PRI: u32 = WFDMA0_BASE + 0x29c;
pub const WFDMA0_GLO_CFG_EXT0: u32 = WFDMA0_BASE + 0x2b0;
pub const WFDMA0_CSR_TX_DMASHDL_ENABLE: u32 = 1 << 6;
pub const WFDMA0_PRI_DLY_INT_CFG0: u32 = WFDMA0_BASE + 0x2f0;
/// `MT_WFDMA0_TX_RING<n>_EXT_CTRL`.
#[must_use]
pub const fn tx_ring_ext_ctrl(n: u32) -> u32 {
    WFDMA0_BASE + 0x600 + 4 * n
}
/// `MT_WFDMA0_RX_RING<n>_EXT_CTRL`.
#[must_use]
pub const fn rx_ring_ext_ctrl(n: u32) -> u32 {
    WFDMA0_BASE + 0x680 + 4 * n
}
/// mt792x's `PREFETCH(base, depth)`.
#[must_use]
pub const fn prefetch(base: u32, depth: u32) -> u32 {
    (base << 16) | depth
}
/// `MT_TX_RING_BASE`, `MT_RX_EVENT_RING_BASE` (= `MT_RX_DATA_RING_BASE`):
/// ring `n`'s four registers are at `base + 0x10 * n`.
pub const TX_RING_BASE: u32 = WFDMA0_BASE + 0x300;
pub const RX_RING_BASE: u32 = WFDMA0_BASE + 0x500;

/// `MT_UWFDMA0_GLO_CFG_EXT1` (a chip address: `0x7c024000 + ofs`).
pub const UWFDMA0_GLO_CFG_EXT1: u32 = 0x7c02_42b4;
/// `MT_DMASHDL_SW_CONTROL` and `MT_DMASHDL_DMASHDL_BYPASS`.
pub const DMASHDL_SW_CONTROL: u32 = 0x7c02_6004;
pub const DMASHDL_BYPASS: u32 = 1 << 28;
/// `MT_WFDMA_DUMMY_CR` (`MT_MCU_WPDMA0(0x120)`) and `MT_WFDMA_NEED_REINIT`.
pub const WFDMA_DUMMY_CR: u32 = 0x5400_0120;
pub const WFDMA_NEED_REINIT: u32 = 1 << 1;

// ---- interrupt bits (the IRQ map in `mt7925_pci_probe`) ----
pub const HOST_RX_DONE_INT_ENA0: u32 = 1 << 0;
pub const HOST_RX_DONE_INT_ENA2: u32 = 1 << 2;
pub const HOST_TX_DONE_INT_ENA0: u32 = 1 << 4;
pub const HOST_TX_DONE_INT_ENA15: u32 = 1 << 25;
pub const HOST_TX_DONE_INT_ENA16: u32 = 1 << 26;
pub const HOST_TX_DONE_INT_ENA17: u32 = 1 << 27;
/// `MT_INT_MCU_CMD` (`MCU2HOST_SW_INT_ENA`).
pub const INT_MCU_CMD: u32 = 1 << 29;

// ---- `mt7925_mac_init` (chip addresses; band 1 is band 0 + 0x10000) ----
/// `MT_MDP_DCR0` / `MT_MDP_DCR0_DAMSDU_EN` and `MT_MDP_DCR1` / `_MAX_RX_LEN`.
pub const MDP_DCR0: u32 = 0x820c_c800;
pub const MDP_DCR0_DAMSDU_EN: u32 = 1 << 15;
pub const MDP_DCR1: u32 = 0x820c_c804;
pub const MDP_DCR1_MAX_RX_LEN: u32 = 0xfff8; // GENMASK(15, 3)
/// `MT_WTBL_UPDATE`: `_WLAN_IDX`, `_ADM_COUNT_CLEAR`, `_BUSY`.
pub const WTBL_UPDATE: u32 = 0x820d_4380;
pub const WTBL_UPDATE_WLAN_IDX: u32 = 0xfff;
pub const WTBL_UPDATE_ADM_COUNT_CLEAR: u32 = 1 << 14;
pub const WTBL_UPDATE_BUSY: u32 = 1 << 31;
/// `MT_WTBL_ITCR` / `_WR` / `_EXEC`, `MT_WTBL_ITDR0`, `MT_WTBL_ITDR1` and
/// `MT_WTBL_SPE_IDX_SEL`: the fixed-rate table.
pub const WTBL_ITCR: u32 = 0x820d_43b0;
pub const WTBL_ITCR_WR: u32 = 1 << 16;
pub const WTBL_ITCR_EXEC: u32 = 1 << 31;
pub const WTBL_ITDR0: u32 = 0x820d_43b8;
pub const WTBL_ITDR1: u32 = 0x820d_43bc;
pub const WTBL_SPE_IDX_SEL: u32 = 1 << 6;
/// `MT792x_WTBL_SIZE`, `MT792x_BASIC_RATES_TBL`.
pub const WTBL_SIZE: u32 = 20;
pub const BASIC_RATES_TBL: u32 = 11;

/// The per-band block base: `(band) ? 0x820fx000 : 0x820ex000`.
const fn band(b: u32, base0: u32) -> u32 {
    base0 + b * 0x10_000
}
/// `MT_TMAC_CTCR0(band)`: `_INS_DDLMT_REFTIME` (5:0), `_EN` (17), `_VHT_SMPDU_EN` (18).
#[must_use]
pub const fn tmac_ctcr0(b: u32) -> u32 {
    band(b, 0x820e_4000) + 0x0f4
}
pub const TMAC_CTCR0_INS_DDLMT_REFTIME: u32 = 0x3f;
pub const TMAC_CTCR0_INS_DDLMT_EN: u32 = 1 << 17;
pub const TMAC_CTCR0_INS_DDLMT_VHT_SMPDU_EN: u32 = 1 << 18;
/// `MT_WF_RMAC_MIB_TIME0(band)`, `MT_WF_RMAC_MIB_AIRTIME0(band)`, `_RXTIME_EN`.
#[must_use]
pub const fn rmac_mib_time0(b: u32) -> u32 {
    band(b, 0x820e_5000) + 0x3c4
}
#[must_use]
pub const fn rmac_mib_airtime0(b: u32) -> u32 {
    band(b, 0x820e_5000) + 0x380
}
pub const RMAC_MIB_RXTIME_EN: u32 = 1 << 30;
/// `MT_MIB_SCR1(band)`: `MT_MIB_TXDUR_EN`, `MT_MIB_RXDUR_EN`.
#[must_use]
pub const fn mib_scr1(b: u32) -> u32 {
    band(b, 0x820e_d000) + 0x004
}
pub const MIB_TXDUR_EN: u32 = 1 << 8;
pub const MIB_RXDUR_EN: u32 = 1 << 9;
/// `MT_DMA_DCR0(band)`: `_MAX_RX_LEN` (15:3), `_RXD_G5_EN` (23).
#[must_use]
pub const fn dma_dcr0(b: u32) -> u32 {
    band(b, 0x820e_7000)
}
pub const DMA_DCR0_MAX_RX_LEN: u32 = 0xfff8;
pub const DMA_DCR0_RXD_G5_EN: u32 = 1 << 23;
/// `MT_WTBLOFF_TOP_RSCR(band)`: `_RCPI_MODE` (31:30), `_RCPI_PARAM` (25:24).
#[must_use]
pub const fn wtbloff_rscr(b: u32) -> u32 {
    band(b, 0x820e_9000) + 0x008
}
pub const WTBLOFF_RSCR_RCPI_MODE: u32 = 0xc000_0000;
pub const WTBLOFF_RSCR_RCPI_PARAM: u32 = 0x0300_0000;
