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
/// `EMCD`: offset of the command mailbox (`ECCD` in the DSDT), after `EEPM` and `EMUI`.
const OFF_EMCD: usize = 0x18;
/// Header bytes a reader needs: through `EMCD`.
pub const HEADER_LEN: usize = 0x1A;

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

/// The EC command mailbox at `base + EMCD`: `ECCD` and the DSDT's `ERCD` method.
///
/// The firmware's own Lenovo WMI code calls it to read and set fan speeds: set `ECTB`, write the
/// command and six argument bytes, set `ECTE`; the EC clears `ECTE` when the eight answer
/// bytes are in (`ERCD` polls 100 times, 10 ms apart), then the caller clears `ECTB`.
pub mod mailbox {
    /// The flags byte: bit 0 `ECTB` (transaction open), bit 1 `ECTE` (execute; the EC clears it).
    pub const FLAGS: usize = 2;
    pub const ECTB: u8 = 1;
    pub const ECTE: u8 = 2;
    /// `ERN1..8`.
    pub const ANSWER: usize = 3;
    /// `ECMD`, then `EDT1..6`.
    pub const COMMAND: usize = 11;
    pub const ARGS: usize = 12;
    /// Bytes of the block a transaction touches.
    pub const LEN: usize = ARGS + 6;
    /// Polls before giving up, and the wait between them, as `ERCD`.
    pub const POLLS: u32 = 100;
    pub const POLL_US: u64 = 10_000;

    /// The fan-speed query (`0x46`) and its argument per fan: `0x81` for the first,
    /// `0x82` for the second (the firmware's `Fan1S` / `Fan2S`).
    pub const FAN_QUERY: u8 = 0x46;
    pub const FAN_IDS: [u8; 2] = [0x81, 0x82];
    /// Same command, setting: `0x85`/`0x86` with `rpm / 100` set a fan's target, `0x84` hands
    /// both back to the EC's own curve (the firmware's WMI set path, what Linux's
    /// `fanN_target` reaches).
    pub const FAN_SET_IDS: [u8; 2] = [0x85, 0x86];
    pub const FAN_AUTO: u8 = 0x84;

    /// The mailbox arguments for `fan_rpm=<rpm>`: `0` is one auto request, anything else one
    /// target per fan in hundreds of rpm (saturating at 25 500).
    #[must_use]
    pub fn fan_set_args(rpm: u16) -> [[u8; 6]; 2] {
        if rpm == 0 {
            return [[FAN_AUTO, 0, 0, 0, 0, 0], [0; 6]];
        }
        let h = u8::try_from(rpm / 100).unwrap_or(u8::MAX);
        FAN_SET_IDS.map(|id| [id, h, 0, 0, 0, 0])
    }

    /// The answer's first two bytes as rpm: the firmware computes `ERN1 * 100 + ERN2`.
    #[must_use]
    pub fn fan_rpm(answer: &[u8; 8]) -> u16 {
        u16::from(answer[0]) * 100 + u16::from(answer[1])
    }
}

/// Where the command mailbox sits in the window, from the header; `None` when `EMCD`
/// is unset or the block would run past the page.
#[must_use]
pub fn mailbox_at(header: &[u8; HEADER_LEN]) -> Option<usize> {
    let emcd = usize::from(u16::from_le_bytes([header[OFF_EMCD], header[OFF_EMCD + 1]]));
    (emcd != 0 && emcd + mailbox::LEN <= WINDOW_LEN).then_some(emcd)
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
