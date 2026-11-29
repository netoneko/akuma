//! Backlight levels: the user's brightness, the power daemon's dim factor, and the panel
//! luminance they come to.
//!
//! Two inputs set the light, and they must not fight:
//!
//! - the **user level** (percent, `1..=100`): the brightness keys and `backlight=<pct>` on
//!   `/dev/power`;
//! - the **dim factor** (percent, `1..=100`): `powersaved`'s idle staircase, `dim=<pct>`.
//!
//! What the panel shows is their product, so the daemon dimming an idle screen never
//! forgets where the user left it, and a key press while dimmed moves the level the
//! screen returns to. Percent maps to luminance on a square law ([`millinits`]): equal
//! steps in percent look like roughly equal steps in brightness, where a linear map
//! spends the top half of the range on differences the eye barely sees.

/// The brightness-key ladder, percent. Finer at the bottom, where each step is a larger
/// share of the light.
pub const LADDER: [u8; 13] = [1, 3, 5, 10, 20, 30, 40, 50, 60, 70, 80, 90, 100];

/// The next level up from `pct`: the first rung above it (100 stays 100).
#[must_use]
pub fn step_up(pct: u8) -> u8 {
    LADDER.iter().copied().find(|&r| r > pct).unwrap_or(100)
}

/// The next level down from `pct`: the last rung below it (1 stays 1).
#[must_use]
pub fn step_down(pct: u8) -> u8 {
    LADDER.iter().rev().copied().find(|&r| r < pct).unwrap_or(1)
}

/// The percent the panel shows: `user × dim / 100`, never below 1.
#[must_use]
pub fn effective(user_pct: u8, dim_pct: u8) -> u8 {
    let p = u32::from(user_pct.clamp(1, 100)) * u32::from(dim_pct.clamp(1, 100)) / 100;
    p.max(1) as u8
}

/// A panel's luminance range, millinits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub min: u32,
    pub max: u32,
}

impl Range {
    /// yoga7's panel: Linux's `amdgpu_bl1` reports `max_brightness=400000` (400 nits) and
    /// read back ~1 nit at its lowest setting. 2 nits is the floor here, so an idle-dimmed
    /// screen at the lowest user level is dark but still legible.
    pub const YOGA7: Self = Self { min: 2_000, max: 400_000 };
}

/// Percent → millinits on a square law: `min + (max − min) · (pct/100)²`.
#[must_use]
pub fn millinits(pct: u8, r: Range) -> u32 {
    let p = u64::from(pct.clamp(1, 100));
    let span = u64::from(r.max.saturating_sub(r.min));
    r.min + (span * p * p / 10_000) as u32
}

/// Millinits → percent, the inverse of [`millinits`] rounded to the nearest percent, for
/// adopting whatever the boot firmware left the panel at as the user level.
#[must_use]
pub fn pct_of(mnits: u32, r: Range) -> u8 {
    let span = u64::from(r.max.saturating_sub(r.min));
    if span == 0 {
        return 100;
    }
    let v = u64::from(mnits.clamp(r.min, r.max) - r.min);
    // pct = 100 · sqrt(v / span), searched (100 candidates, no floats in the kernel).
    let best = (1..=100u64)
        .min_by_key(|&p| (span * p * p / 10_000).abs_diff(v))
        .unwrap_or(100);
    best as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ladder_steps() {
        assert_eq!(step_up(1), 3);
        assert_eq!(step_up(45), 50);
        assert_eq!(step_up(100), 100);
        assert_eq!(step_down(100), 90);
        assert_eq!(step_down(4), 3);
        assert_eq!(step_down(1), 1);
        assert!(LADDER.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn effective_is_the_product_with_a_floor() {
        assert_eq!(effective(100, 100), 100);
        assert_eq!(effective(80, 60), 48);
        assert_eq!(effective(1, 10), 1);
        assert_eq!(effective(0, 0), 1, "out-of-range inputs clamp");
    }

    #[test]
    fn square_law_endpoints_and_middle() {
        let r = Range::YOGA7;
        assert_eq!(millinits(100, r), 400_000);
        assert_eq!(millinits(1, r), 2_039);
        assert_eq!(millinits(50, r), 2_000 + 398_000 / 4);
        assert!((1..100).all(|p| millinits(p, r) < millinits(p + 1, r)), "strictly increasing");
    }

    #[test]
    fn inverse_round_trips() {
        let r = Range::YOGA7;
        for p in 1..=100 {
            assert_eq!(pct_of(millinits(p, r), r), p);
        }
        // What Linux left the panel at before the 2026-11-29 capture: 137 786 mnits.
        assert_eq!(pct_of(137_786, r), 58);
        assert_eq!(pct_of(0, r), 1);
        assert_eq!(pct_of(u32::MAX, r), 100);
    }
}
