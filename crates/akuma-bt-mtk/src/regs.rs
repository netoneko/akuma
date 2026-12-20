// SPDX-License-Identifier: ISC
// Copyright (C) 2021 MediaTek Inc.
//
// Adapted from Linux v6.18: drivers/bluetooth/btmtk.h (the register map) and
// drivers/bluetooth/btmtk.c (btmtk_usb_reg_read, btmtk_usb_uhw_reg_read,
// btmtk_usb_uhw_reg_write). Rust translation and Akuma integration.
//! Registers and the vendor control requests that reach them.
//!
//! Two windows: chip registers read with vendor request `0x63`, and the
//! "UHW" (USB host wrapper) registers read with `0x01` / written with `0x02`,
//! whose `bmRequestType` values (`0xde`, `0x5e`) are MediaTek's own.

/// Chip id on the older parts (`0x7663`); zero or other on MT79xx.
pub const LEGACY_ID: u32 = 0x8000_0008;
/// Chip id on MT79xx (`0x7925` on yoga7).
pub const DEV_ID: u32 = 0x7001_0200;
/// Firmware version; its low byte picks the file (`_1_<n>_`).
pub const FW_VERSION: u32 = 0x8002_1004;
/// Bit 7 is the "flavor" (selects `_1a_` files on MT7961).
pub const FW_FLAVOR: u32 = 0x7001_0020;

/// `MTK_BT_MISC`: bit 8 reports a finished subsystem reset.
pub const BT_MISC: u32 = 0x7000_2510;
/// `MTK_BT_RST_DONE` in [`BT_MISC`].
pub const BT_RST_DONE: u32 = 0x0000_0100;
/// `MTK_BT_SUBSYS_RST`.
pub const BT_SUBSYS_RST: u32 = 0x7000_2610;
/// `MTK_UDMA_INT_STA_BT`.
pub const UDMA_INT_STA_BT: u32 = 0x7400_0024;
/// `MTK_UDMA_INT_STA_BT1`.
pub const UDMA_INT_STA_BT1: u32 = 0x7400_0308;
/// `MTK_BT_WDT_STATUS`.
pub const BT_WDT_STATUS: u32 = 0x7400_03a0;
/// `MTK_EP_RST_OPT`, the device endpoint reset option register.
pub const EP_RST_OPT: u32 = 0x7401_1890;
/// `MTK_EP_RST_IN_OUT_OPT`, written to [`EP_RST_OPT`].
pub const EP_RST_IN_OUT_OPT: u32 = 0x0001_0001;
/// `MTK_BT_RESET_REG_CONNV3`, the MT7925's subsystem reset.
pub const BT_RESET_REG_CONNV3: u32 = 0x7002_8610;

/// `USB_TYPE_VENDOR | USB_DIR_IN`.
const VENDOR_IN: u8 = 0xc0;

const fn split(reg: u32) -> (u16, u16) {
    ((reg >> 16) as u16, (reg & 0xffff) as u16)
}

const fn setup(request_type: u8, request: u8, value: u16, index: u16, length: u16) -> [u8; 8] {
    let (v, i, l) = (value.to_le_bytes(), index.to_le_bytes(), length.to_le_bytes());
    [request_type, request, v[0], v[1], i[0], i[1], l[0], l[1]]
}

/// Read chip register `reg` (4 bytes IN).
#[must_use]
pub const fn reg_read(reg: u32) -> [u8; 8] {
    let (v, i) = split(reg);
    setup(VENDOR_IN, 0x63, v, i, 4)
}

/// Read UHW register `reg` (4 bytes IN).
#[must_use]
pub const fn uhw_read(reg: u32) -> [u8; 8] {
    let (v, i) = split(reg);
    setup(0xde, 0x01, v, i, 4)
}

/// Write UHW register `reg` (4 bytes OUT, the value little-endian).
#[must_use]
pub const fn uhw_write(reg: u32) -> [u8; 8] {
    let (v, i) = split(reg);
    setup(0x5e, 0x02, v, i, 4)
}

/// Collect a pending WMT event: vendor IN, request 1, value 48, 64 bytes.
/// A zero-length answer means "none yet".
pub const WMT_EVENT: [u8; 8] = setup(VENDOR_IN, 0x01, 48, 0, 64);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_split_the_register_into_value_and_index() {
        assert_eq!(reg_read(DEV_ID), [0xc0, 0x63, 0x01, 0x70, 0x00, 0x02, 4, 0]);
        assert_eq!(uhw_read(BT_MISC), [0xde, 0x01, 0x00, 0x70, 0x10, 0x25, 4, 0]);
        assert_eq!(uhw_write(EP_RST_OPT), [0x5e, 0x02, 0x01, 0x74, 0x90, 0x18, 4, 0]);
        assert_eq!(WMT_EVENT, [0xc0, 0x01, 48, 0, 0, 0, 64, 0]);
    }
}
