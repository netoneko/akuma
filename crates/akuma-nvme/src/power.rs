//! NVMe power management.
//!
//! The controller's power-state table (Identify Controller), the Get/Set
//! Features commands for the current state and for Autonomous Power State
//! Transition (APST), and the APST table this driver writes.
//!
//! Sources: the NVM Express Base Specification — Identify Controller bytes
//! 263 (`NPSS`), 265 (`APSTA`) and 2048.. (Power State Descriptors, 32 bytes
//! each); Feature `02h` (Power Management) and `0Ch` (APST, a 256-byte table
//! of 64-bit entries: bits 7:3 the state to go to, bits 31:8 the idle
//! milliseconds before going).

use crate::cmd::{sqe, Sqe};

/// Admin opcodes.
pub const SET_FEATURES: u8 = 0x09;
pub const GET_FEATURES: u8 = 0x0A;

/// Feature identifiers.
pub const FID_POWER_MANAGEMENT: u8 = 0x02;
pub const FID_APST: u8 = 0x0C;

/// Most power states a controller can describe.
pub const MAX_STATES: usize = 32;
/// Bytes in the APST data structure.
pub const APST_TABLE_BYTES: usize = 256;

/// One Power State Descriptor, in units a reader can compare.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct State {
    /// Maximum power in this state, microwatts.
    pub max_power_uw: u32,
    /// Typical idle power, microwatts; `None` when the descriptor does not say.
    pub idle_power_uw: Option<u32>,
    /// Non-operational: the controller processes no I/O here, and an I/O
    /// command moves it back to an operational state.
    pub non_operational: bool,
    /// Entry latency, microseconds.
    pub entry_us: u32,
    /// Exit latency, microseconds.
    pub exit_us: u32,
}

/// The controller's power states and whether it can step between them alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct States {
    /// Number of valid entries in [`Self::states`] (`NPSS + 1`).
    pub count: u8,
    /// APST supported (`APSTA` bit 0).
    pub apst: bool,
    pub states: [State; MAX_STATES],
}

impl States {
    /// Decode from an Identify Controller page. `None` for a short page.
    #[must_use]
    pub fn parse(page: &[u8]) -> Option<Self> {
        if page.len() < 2048 + 32 * MAX_STATES {
            return None;
        }
        let count = page[263].saturating_add(1).min(MAX_STATES as u8);
        let mut states = [State::default(); MAX_STATES];
        for (i, s) in states.iter_mut().enumerate().take(usize::from(count)) {
            let d = &page[2048 + 32 * i..2048 + 32 * (i + 1)];
            let mp = u32::from(u16::from_le_bytes([d[0], d[1]]));
            // MXPS (byte 3 bit 0): 0 = units of 0.01 W, 1 = 0.0001 W.
            let max_power_uw = if d[3] & 1 == 0 { mp * 10_000 } else { mp * 100 };
            let idlp = u32::from(u16::from_le_bytes([d[16], d[17]]));
            // IPS (byte 18 bits 7:6): 0 not reported, 1 = 0.0001 W, 2 = 0.01 W.
            let idle_power_uw = match d[18] >> 6 {
                1 => Some(idlp * 100),
                2 => Some(idlp * 10_000),
                _ => None,
            };
            *s = State {
                max_power_uw,
                idle_power_uw,
                non_operational: d[3] & 2 != 0,
                entry_us: u32::from_le_bytes([d[4], d[5], d[6], d[7]]),
                exit_us: u32::from_le_bytes([d[8], d[9], d[10], d[11]]),
            };
        }
        Some(Self { count, apst: page[265] & 1 != 0, states })
    }

    /// The valid states.
    #[must_use]
    pub fn valid(&self) -> &[State] {
        &self.states[..usize::from(self.count)]
    }

    /// The deepest non-operational state whose exit latency is at most
    /// `max_exit_us`: the one APST should end in. `None` when there is none.
    #[must_use]
    pub fn deepest_idle(&self, max_exit_us: u32) -> Option<u8> {
        self.valid()
            .iter()
            .enumerate()
            .filter(|(_, s)| s.non_operational && s.exit_us <= max_exit_us)
            .map(|(i, _)| i as u8)
            .next_back()
    }
}

/// The APST table for `target` after `idle_ms`.
///
/// Every state shallower than `target` moves to `target` after `idle_ms` of
/// idleness; `target` and deeper states stay where they are. Entries are little-endian 64-bit words, as the controller reads them.
#[must_use]
pub fn apst_table(target: u8, idle_ms: u32) -> [u8; APST_TABLE_BYTES] {
    let mut out = [0u8; APST_TABLE_BYTES];
    let itpt = idle_ms.min(0x00FF_FFFF);
    let entry = (u64::from(itpt) << 8) | (u64::from(target & 0x1F) << 3);
    for i in 0..usize::from(target).min(MAX_STATES) {
        out[8 * i..8 * i + 8].copy_from_slice(&entry.to_le_bytes());
    }
    out
}

/// Get Features `fid`, current value (`SEL = 0`), with an optional data
/// buffer at `prp1` (APST returns its table there).
#[must_use]
pub const fn get_features(cid: u16, fid: u8, prp1: u64) -> Sqe {
    let mut e = sqe(GET_FEATURES, cid, 0, prp1, 0);
    e[10] = fid as u32;
    e
}

/// Set Features `fid` to `dw11`, not saved across a power cycle (`SV = 0`),
/// with an optional data buffer at `prp1`.
#[must_use]
pub const fn set_features(cid: u16, fid: u8, dw11: u32, prp1: u64) -> Sqe {
    let mut e = sqe(SET_FEATURES, cid, 0, prp1, 0);
    e[10] = fid as u32;
    e[11] = dw11;
    e
}
