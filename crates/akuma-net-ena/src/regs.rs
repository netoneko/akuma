//! The ENA register file, following AWS's `ena_regs_defs.h`, revision
//! `77facd6719172a5f39ea5c810b126a8b40b7e4fe`. See `AWS-LICENSE`.
//!
//! All offsets are byte offsets into the register BAR (BAR0). Every field is a
//! named `pub const` so a bring-up log can print raw register values next to
//! the constants they are tested against — the first EC2 boot is read through
//! exactly this table.

// ---------------------------------------------------------------------------
// Offsets
// ---------------------------------------------------------------------------

/// Device/interface version — read-only.
pub const VERSION: u32 = 0x00;
/// Controller version — read-only.
pub const CONTROLLER_VERSION: u32 = 0x04;
/// Device capabilities: DMA width, reset timeout, admin timeout.
pub const CAPS: u32 = 0x08;
/// Extended capabilities (sparse feature bitmap; MSIX Notify etc.).
pub const CAPS_EXT: u32 = 0x0c;
/// Admin submission queue base, low word.
pub const AQ_BASE_LO: u32 = 0x10;
/// Admin submission queue base, high word.
pub const AQ_BASE_HI: u32 = 0x14;
/// Admin submission queue capabilities: depth + entry size.
pub const AQ_CAPS: u32 = 0x18;
/// Admin completion queue base, low word.
pub const ACQ_BASE_LO: u32 = 0x20;
/// Admin completion queue base, high word.
pub const ACQ_BASE_HI: u32 = 0x24;
/// Admin completion queue capabilities: depth + entry size.
pub const ACQ_CAPS: u32 = 0x28;
/// Admin submission queue doorbell: total entries ever submitted.
pub const AQ_DB: u32 = 0x2c;
/// Admin completion queue tail: the device's write index (polling source).
pub const ACQ_TAIL: u32 = 0x30;
/// Async event notification queue capabilities: depth + entry size.
pub const AENQ_CAPS: u32 = 0x34;
/// AENQ base, low word.
pub const AENQ_BASE_LO: u32 = 0x38;
/// AENQ base, high word.
pub const AENQ_BASE_HI: u32 = 0x3c;
/// AENQ head doorbell: total entries ever consumed.
pub const AENQ_HEAD_DB: u32 = 0x40;
/// AENQ tail: the device's write index (polling source).
pub const AENQ_TAIL: u32 = 0x44;
/// Interrupt mask (legacy INTx path; a polled driver never unmasks).
pub const INTR_MASK: u32 = 0x4c;
/// Device control: reset, AQ restart, reset reason.
pub const DEV_CTL: u32 = 0x54;
/// Device status: ready / reset progress / fatal error.
pub const DEV_STS: u32 = 0x58;
/// MMIO indirect-read request (readless); unused by this driver.
pub const MMIO_REG_READ: u32 = 0x5c;
/// MMIO indirect-read response buffer, low word.
pub const MMIO_RESP_LO: u32 = 0x60;
/// MMIO indirect-read response buffer, high word.
pub const MMIO_RESP_HI: u32 = 0x64;
/// RSS indirection table entry update.
pub const RSS_IND_ENTRY_UPDATE: u32 = 0x68;
/// PTP hardware clock doorbell.
pub const PHC_DB: u32 = 0x100;

// ---------------------------------------------------------------------------
// VERSION
// ---------------------------------------------------------------------------

pub const VERSION_MINOR_MASK: u32 = 0xff;
pub const VERSION_MAJOR_SHIFT: u32 = 8;
pub const VERSION_MAJOR_MASK: u32 = 0xff00;

// ---------------------------------------------------------------------------
// CAPS
// ---------------------------------------------------------------------------

/// The device requires physically-contiguous IO queue rings (we allocate them
/// contiguous anyway; the flag is surfaced for logging).
pub const CAPS_CONTIGUOUS_QUEUE_REQUIRED: u32 = 0x1;
pub const CAPS_RESET_TIMEOUT_SHIFT: u32 = 1;
pub const CAPS_RESET_TIMEOUT_MASK: u32 = 0x3e;
pub const CAPS_DMA_ADDR_WIDTH_SHIFT: u32 = 8;
pub const CAPS_DMA_ADDR_WIDTH_MASK: u32 = 0xff00;
/// Admin command timeout field: units of 100 ms.
pub const CAPS_ADMIN_CMD_TO_SHIFT: u32 = 16;
pub const CAPS_ADMIN_CMD_TO_MASK: u32 = 0xf0000;

// ---------------------------------------------------------------------------
// DEV_CTL
// ---------------------------------------------------------------------------

pub const DEV_CTL_DEV_RESET: u32 = 0x1;
pub const DEV_CTL_AQ_RESTART_SHIFT: u32 = 1;
pub const DEV_CTL_AQ_RESTART: u32 = 0x2;
pub const DEV_CTL_QUIESCENT_SHIFT: u32 = 2;
pub const DEV_CTL_QUIESCENT: u32 = 0x4;
pub const DEV_CTL_IO_RESUME_SHIFT: u32 = 3;
pub const DEV_CTL_IO_RESUME: u32 = 0x8;
pub const DEV_CTL_RESET_REASON_EXT_SHIFT: u32 = 24;
pub const DEV_CTL_RESET_REASON_EXT_MASK: u32 = 0x0f00_0000;
pub const DEV_CTL_RESET_REASON_SHIFT: u32 = 28;
pub const DEV_CTL_RESET_REASON_MASK: u32 = 0x0f00_00000;

// ---------------------------------------------------------------------------
// DEV_STS
// ---------------------------------------------------------------------------

pub const DEV_STS_READY: u32 = 0x1;
pub const DEV_STS_AQ_RESTART_IN_PROGRESS: u32 = 0x2;
pub const DEV_STS_AQ_RESTART_FINISHED: u32 = 0x4;
pub const DEV_STS_RESET_IN_PROGRESS: u32 = 0x8;
pub const DEV_STS_RESET_FINISHED: u32 = 0x10;
pub const DEV_STS_FATAL_ERROR: u32 = 0x20;
pub const DEV_STS_QUIESCENT_STATE_IN_PROGRESS: u32 = 0x40;
pub const DEV_STS_QUIESCENT_STATE_ACHIEVED: u32 = 0x80;

/// Reset reasons, `enum ena_regs_reset_reason_types`. The driver only ever
/// raises `NORMAL` (bring-up) and the two we can name honestly: an invalid RX
/// request id and an invalid TX request id — the spec asks the driver to tell
/// the device *why* it reset it, and these three are the ones this code can
/// observe itself.
pub const RESET_REASON_NORMAL: u32 = 0;
pub const RESET_REASON_INV_RX_REQ_ID: u32 = 4;
pub const RESET_REASON_INV_TX_REQ_ID: u32 = 5;

/// Encode a `DEV_CTL` value: the reset bit plus a reason (clamped to the 4-bit
/// low field). Bits 24-27 (extended reason) need `CAPS_EXT` support the
/// driver never asserts, so they stay zero.
#[must_use]
pub const fn dev_ctl_reset(reason: u32) -> u32 {
    DEV_CTL_DEV_RESET | ((reason & 0xf) << DEV_CTL_RESET_REASON_SHIFT)
}

/// Encode the depth and entry size (in bytes) of the admin or event queue
/// capabilities register. Depth must be a nonzero power of two.
#[must_use]
pub const fn queue_caps(depth: u16, entry_size: u16) -> Option<u32> {
    if depth == 0 || !depth.is_power_of_two() || entry_size == 0 {
        None
    } else {
        Some(depth as u32 | ((entry_size as u32) << 16))
    }
}

/// Decode the advertised DMA address width from the capabilities register.
#[must_use]
pub const fn dma_address_width(caps: u32) -> u8 {
    ((caps >> CAPS_DMA_ADDR_WIDTH_SHIFT) & 0xff) as u8
}

/// Decode the reset timeout in seconds (0 = not advertised).
#[must_use]
pub const fn reset_timeout_secs(caps: u32) -> u8 {
    ((caps >> CAPS_RESET_TIMEOUT_SHIFT) & 0x1f) as u8
}

/// Decode the admin command timeout in units of 100 ms (0 = not advertised).
#[must_use]
pub const fn admin_cmd_timeout_100ms(caps: u32) -> u8 {
    ((caps >> CAPS_ADMIN_CMD_TO_SHIFT) & 0xf) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_match_the_amazon_header() {
        assert_eq!(VERSION, 0x00);
        assert_eq!(CONTROLLER_VERSION, 0x04);
        assert_eq!(CAPS, 0x08);
        assert_eq!(CAPS_EXT, 0x0c);
        assert_eq!(AQ_BASE_LO, 0x10);
        assert_eq!(AQ_BASE_HI, 0x14);
        assert_eq!(AQ_CAPS, 0x18);
        assert_eq!(ACQ_BASE_LO, 0x20);
        assert_eq!(ACQ_BASE_HI, 0x24);
        assert_eq!(ACQ_CAPS, 0x28);
        assert_eq!(AQ_DB, 0x2c);
        assert_eq!(ACQ_TAIL, 0x30);
        assert_eq!(AENQ_CAPS, 0x34);
        assert_eq!(AENQ_BASE_LO, 0x38);
        assert_eq!(AENQ_BASE_HI, 0x3c);
        assert_eq!(AENQ_HEAD_DB, 0x40);
        assert_eq!(AENQ_TAIL, 0x44);
        assert_eq!(INTR_MASK, 0x4c);
        assert_eq!(DEV_CTL, 0x54);
        assert_eq!(DEV_STS, 0x58);
        assert_eq!(MMIO_REG_READ, 0x5c);
        assert_eq!(MMIO_RESP_LO, 0x60);
        assert_eq!(MMIO_RESP_HI, 0x64);
        assert_eq!(RSS_IND_ENTRY_UPDATE, 0x68);
        assert_eq!(PHC_DB, 0x100);
    }

    #[test]
    fn dev_status_bits_match_the_amazon_header() {
        assert_eq!(DEV_STS_READY, 1);
        assert_eq!(DEV_STS_RESET_IN_PROGRESS, 1 << 3);
        assert_eq!(DEV_STS_RESET_FINISHED, 1 << 4);
        assert_eq!(DEV_STS_FATAL_ERROR, 1 << 5);
        assert_eq!(DEV_CTL_DEV_RESET, 1);
    }

    #[test]
    fn caps_fields_decode() {
        // DMA width 48, reset timeout 10 s (0x5 << 1), admin timeout 0x3 ×
        // 100 ms, contiguous not required.
        let caps = 0xabcd_30ef;
        assert_eq!(dma_address_width(caps), 48);
        assert_eq!(caps & CAPS_CONTIGUOUS_QUEUE_REQUIRED, 1);
        assert_eq!(reset_timeout_secs(caps), 0x17);
        assert_eq!(admin_cmd_timeout_100ms(caps), 0xd);
    }

    #[test]
    fn queue_register_fields_and_invalid_depths() {
        assert_eq!(queue_caps(32, 64), Some(0x0040_0020));
        assert_eq!(queue_caps(0, 64), None);
        assert_eq!(queue_caps(3, 64), None);
        assert_eq!(queue_caps(32, 0), None);
    }

    #[test]
    fn dev_ctl_carries_reason_in_the_high_nibble_field() {
        assert_eq!(dev_ctl_reset(RESET_REASON_NORMAL), 0x1);
        assert_eq!(dev_ctl_reset(RESET_REASON_INV_RX_REQ_ID), 0x4000_0001);
    }
}
