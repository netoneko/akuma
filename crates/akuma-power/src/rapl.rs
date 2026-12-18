//! The CPU package energy counter (AMD RAPL), as a running total.
//!
//! Source: AMD's *Processor Programming Reference* for families 19h/1Ah (public):
//! `RAPL_PWR_UNIT` (`MSRC001_0299`) bits 12:8 are the energy status unit `ESU`,
//! one count being `1 / 2^ESU` joule; `PKG_ENERGY_STAT` (`MSRC001_029B`) bits
//! 31:0 count package energy in those units and wrap. CPUID `8000_0007h` EDX
//! bit 14 says the counters exist. The kernel does the reads; this module only
//! turns raw 32-bit samples into microjoules.
//!
//! The counter is 32 bits wide: at ESU 16 (15.3 uJ a count) it wraps after
//! about 65.7 kJ, i.e. 36 minutes at 30 W. A total is right as long as two
//! samples are never a whole wrap apart, which the kernel guarantees by also
//! sampling from its 30 s statistics sweep.

use core::sync::atomic::{AtomicU64, Ordering};

/// No sample yet.
const NONE: u64 = u64::MAX;

/// Microjoules per count for a `RAPL_PWR_UNIT` value, times 2^16 so a
/// fractional unit keeps its precision: `uj = counts * scaled >> 16`.
#[must_use]
pub fn uj_per_count_scaled(pwr_unit: u64) -> u64 {
    let esu = (pwr_unit >> 8) & 0x1f;
    // 1e6 uJ / 2^esu, scaled by 2^16.
    (1_000_000u64 << 16) >> esu
}

/// Running total over wrapping 32-bit samples. Lock-free: each delta is
/// claimed by exactly one sampler through the `swap`, so concurrent readers
/// on different cores neither lose nor double-count energy.
pub struct EnergyTotal {
    last_raw: AtomicU64,
    /// Total in counts (not microjoules), so rounding never accumulates.
    counts: AtomicU64,
}

impl EnergyTotal {
    #[must_use]
    pub const fn new() -> Self {
        Self { last_raw: AtomicU64::new(NONE), counts: AtomicU64::new(0) }
    }

    /// Feed one raw `PKG_ENERGY_STAT` value (low 32 bits used).
    pub fn sample(&self, raw: u64) {
        let raw = raw & 0xffff_ffff;
        let prev = self.last_raw.swap(raw, Ordering::AcqRel);
        if prev == NONE {
            return;
        }
        let delta = (raw as u32).wrapping_sub(prev as u32);
        self.counts.fetch_add(u64::from(delta), Ordering::Relaxed);
    }

    /// The total in microjoules for a given [`uj_per_count_scaled`].
    #[must_use]
    pub fn microjoules(&self, scaled: u64) -> u64 {
        let c = u128::from(self.counts.load(Ordering::Relaxed));
        ((c * u128::from(scaled)) >> 16) as u64
    }
}

impl Default for EnergyTotal {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{uj_per_count_scaled, EnergyTotal};

    #[test]
    fn esu_16_is_15_26_uj() {
        // ESU 16 in bits 12:8 (0x1000), as Zen parts report.
        let s = uj_per_count_scaled(0x000A_1003);
        // 1e6 / 65536 = 15.258..., scaled by 65536 = 1e6.
        assert_eq!(s, 1_000_000);
        let t = EnergyTotal::new();
        t.sample(100);
        t.sample(100 + 65_536);
        assert_eq!(t.microjoules(s), 1_000_000);
    }

    #[test]
    fn first_sample_only_sets_the_base() {
        let t = EnergyTotal::new();
        t.sample(5_000_000);
        assert_eq!(t.microjoules(1 << 16), 0);
        t.sample(5_000_010);
        assert_eq!(t.microjoules(1 << 16), 10);
    }

    #[test]
    fn wrap_is_a_small_delta_not_a_huge_one() {
        let t = EnergyTotal::new();
        t.sample(0xffff_fff0);
        t.sample(0x10);
        assert_eq!(t.microjoules(1 << 16), 0x20);
        // High bits of the MSR are reserved and ignored.
        t.sample(0xdead_0000_0000_0020);
        assert_eq!(t.microjoules(1 << 16), 0x30);
    }
}
