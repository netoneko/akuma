//! The eDP panel's backlight registers in its DPCD, as yoga7's panel (`LEN140WUXGA`, eDP
//! 1.5) answers them, and the one write that sets its luminance.
//!
//! Measured 2026-11-29 under Pop: `amdgpu` sets the backlight by a native write of six
//! bytes at [`SOURCE_LUMINANCE`] — the target in millinits, 24-bit little-endian, then
//! `00 32 00` — and the panel reports what it is showing at [`TARGET_LUMINANCE`]
//! (`300000` requested → `273576` written → `a8 2c 04` read back). Linux's `max_brightness`
//! there is 400000, i.e. 400 nits.

/// DPCD revision (`0x14` = DP 1.4 on yoga7).
pub const DPCD_REV: u32 = 0x000;
/// eDP DPCD revision (`0x05` = eDP 1.5).
pub const EDP_DPCD_REV: u32 = 0x700;
/// eDP general capability 1 (`0x9b`).
pub const EDP_GENERAL_CAP_1: u32 = 0x701;
/// Backlight adjustment capability (`0x86`): bit 1, brightness set over AUX.
pub const EDP_BACKLIGHT_ADJUSTMENT_CAP: u32 = 0x702;
pub const BACKLIGHT_AUX_SET_CAP: u8 = 1 << 1;
/// Backlight mode (`0x01` under Linux).
pub const EDP_BACKLIGHT_MODE_SET: u32 = 0x721;
/// The luminance the panel is showing, millinits, 24-bit little-endian.
pub const TARGET_LUMINANCE: u32 = 0x734;
/// Where the source writes the luminance it wants.
pub const SOURCE_LUMINANCE: u32 = 0x320;

/// The bytes after the 24-bit value in every [`SOURCE_LUMINANCE`] write the capture holds.
/// Their meaning was not measured (plausibly a transition time); they are sent verbatim.
pub const SOURCE_LUMINANCE_TAIL: [u8; 3] = [0x00, 0x32, 0x00];

/// The six-byte [`SOURCE_LUMINANCE`] payload for `millinits` (clamped to 24 bits).
#[must_use]
pub fn source_luminance(millinits: u32) -> [u8; 6] {
    let v = millinits.min(0xFF_FFFF);
    let t = SOURCE_LUMINANCE_TAIL;
    [v as u8, (v >> 8) as u8, (v >> 16) as u8, t[0], t[1], t[2]]
}

/// Decode a 24-bit little-endian luminance ([`TARGET_LUMINANCE`]).
#[must_use]
pub fn luminance(b: [u8; 3]) -> u32 {
    u32::from(b[0]) | u32::from(b[1]) << 8 | u32::from(b[2]) << 16
}

/// What the probe reads before the driver will write anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps {
    pub dpcd_rev: u8,
    pub edp_rev: u8,
    pub cap1: u8,
    pub bl_cap: u8,
    pub mode: u8,
}

impl Caps {
    /// The panel is eDP and says its brightness is set over AUX: the only shape this crate
    /// has measured. Anything else is left alone.
    #[must_use]
    pub fn aux_luminance(&self) -> bool {
        self.dpcd_rev >= 0x11 && self.edp_rev >= 0x05 && self.bl_cap & BACKLIGHT_AUX_SET_CAP != 0
    }
}
