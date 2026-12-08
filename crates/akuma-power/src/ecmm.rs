//! The second EC layout: a 4 KiB memory mirror whose header points at its sections.
//!
//! # Layout — measured, one machine
//!
//! Lenovo Yoga Slim 7 14AGP11 (`83QS`, BIOS `TFCN21WW`). Its DSDT declares the EC's
//! `ERAM` in the **EmbeddedControl** space (ports 0x62/0x66), which [`crate::aml`]
//! rightly does not take for a memory window. The battery is not there: it is read
//! through `OperationRegion (EMMT, SystemMemory, 0xFC7E0000, 0x1000)`, the same page
//! the EC's `_CRS` lists as `Memory32Fixed`. The page starts with a header of `u16`
//! section offsets, and every battery field is in a region at `base + ETBY`:
//!
//! ```text
//!   header (base + 0x00)
//!     +0x10 u16  ENVS   offset of the flags section
//!     +0x12 u16  ETBY   offset of the battery section
//!   flags   (base + ENVS)
//!     +0xA3 u8   bit7 ADPT (AC adapter online)
//!   battery (base + ETBY + 0x40; offsets below are within this block)
//!     +0x00 u8   bit0 BTY0, bit1 BAM0 (0: capacities in 10 mWh, current in mA)
//!     +0x01 u8   BST0   ACPI _BST state: bit0 discharging, bit1 charging, bit2 critical
//!     +0x02 u16  BRC0   remaining capacity
//!     +0x06 u16  BPV0   present voltage (mV)
//!     +0x08 u16  BDV0   design voltage (mV)
//!     +0x0A u16  BDC0   design capacity
//!     +0x0C u16  BFC0   last full capacity
//!     +0x0E u8   GAU0   gauge (%)
//!     +0x12 u16  BAC0   present current (mA, two's complement)
//!     +0x16 u16  BFCB   last full capacity, used instead of BFC0 when ORRF
//!     +0x1A u8   bit0 BOL0 (battery present)
//!     +0x1B u8   bit0 ORRF
//!     +0x1E u16  BCYC   cycle count
//! ```
//!
//! The field names and positions are the DSDT's (`EC0`'s `EMMT`, `ECMM`, `ECM2`
//! fields; `BAT1._BST`, `BAT1.BIFX`, `ACAD._PSR` read them). They were checked on
//! 2026-12-05 by reading the page from Pop through `/dev/mem` next to `BAT1`'s
//! uevent, on AC and charging: header `ENVS=0x100 ETBY=0x200`; remaining 6449
//! (64 490 mWh = `ENERGY_NOW`), 17 756 mV (`VOLTAGE_NOW`), 1337 mA × 17.756 V =
//! 23 739 mW (`POWER_NOW`), design and full 7000 (70 000 mWh), GAU0 92
//! (`CAPACITY`), BST0 2 (`Charging`), ADPT 1 (`ACAD` online), BCYC 4
//! (`CYCLE_COUNT`). Discharging is from the `_BST` convention, not yet observed.
//!
//! Unlike [`crate::ec`]'s block, the units are stated by the EC (`BAM0`). Only
//! `BAM0 = 0` (10 mWh) has been seen; a `BAM0 = 1` pack (mAh) decodes with zero
//! capacities, which [`Reading::validate`] refuses, rather than with a guessed
//! voltage conversion.

use crate::ec::{Reading, State};

/// The name of the region in the DSDT.
pub const REGION: &[u8; 4] = b"EMMT";
/// Bytes of the mirror the region declares, and the kernel maps.
pub const WINDOW_LEN: usize = 0x1000;

const OFF_ENVS: usize = 0x10;
const OFF_ETBY: usize = 0x12;
/// Header bytes a reader needs: through `ETBY`.
pub const HEADER_LEN: usize = 0x14;

/// Where the battery block sits inside the battery section.
pub const BATTERY_AT: usize = 0x40;
/// Bytes of the battery block.
pub const BLOCK_LEN: usize = 0x20;
/// Where the AC flag sits inside the flags section.
pub const ADPT_AT: usize = 0xA3;

/// Bytes a sample carries: the battery block, then the `ADPT` byte. This is what
/// `/proc/power` prints as `ec_raw=`.
pub const SAMPLE_LEN: usize = BLOCK_LEN + 1;

/// Where in the window to read the battery block and the AC byte, from the header.
///
/// `None` when the header points outside the page: an EC that has not filled the
/// mirror reads all `0x00` or all `0xFF`, and neither must be followed.
#[must_use]
pub fn sections(header: &[u8; HEADER_LEN]) -> Option<(usize, usize)> {
    let envs = usize::from(u16::from_le_bytes([header[OFF_ENVS], header[OFF_ENVS + 1]]));
    let etby = usize::from(u16::from_le_bytes([header[OFF_ETBY], header[OFF_ETBY + 1]]));
    let battery = etby.checked_add(BATTERY_AT)?;
    let adpt = envs.checked_add(ADPT_AT)?;
    if envs == 0 || etby == 0 || battery + BLOCK_LEN > WINDOW_LEN || adpt >= WINDOW_LEN {
        return None;
    }
    Some((battery, adpt))
}

fn u16_at(b: &[u8; SAMPLE_LEN], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

/// Decode a sample (the battery block followed by the `ADPT` byte). Never fails:
/// garbage decodes to a [`Reading`] that [`Reading::validate`] refuses.
#[must_use]
pub fn decode(s: &[u8; SAMPLE_LEN]) -> Reading {
    let ac = s[BLOCK_LEN] & 0x80 != 0;
    let battery_present = s[0x1A] & 1 != 0;
    let mwh_units = s[0x00] & 0b10 == 0;
    let bst = s[0x01];
    let state = if bst & 1 != 0 {
        State::Discharging
    } else if bst & 2 != 0 {
        State::Charging
    } else if ac {
        State::NotCharging
    } else {
        State::Unknown
    };
    let full = if s[0x1B] & 1 != 0 { u16_at(s, 0x16) } else { u16_at(s, 0x0C) };
    // `_BST`: a set top bit is a negative (discharging) current; the magnitude is
    // what `Reading` carries, the sign is in `state`.
    let current = u16_at(s, 0x12);
    let current_ma = if current & 0x8000 != 0 { current.wrapping_neg() } else { current };
    let cap = |raw: u16| if mwh_units { u32::from(raw) * 10 } else { 0 };
    Reading {
        ac,
        battery_present,
        btst: bst,
        state,
        design_mwh: cap(u16_at(s, 0x0A)),
        full_mwh: cap(full),
        remaining_mwh: cap(u16_at(s, 0x02)),
        design_mv: u16_at(s, 0x08),
        voltage_mv: u16_at(s, 0x06),
        current_ma,
        rsoc: s[0x0E],
    }
}
