//! Experimental two-candidate policy. Calibration and validation live in the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Knobs {
    pub deadline_bsp: u64,
    pub idlesleep: u64,
    pub netpark_ms: u64,
    pub pumppark_ms: u64,
}
/// Recent input and >50% aggregate CPU busy select unrestricted settings.
///
/// Low battery enters the waiting candidate after 2 s rather than 10 s.
/// Both candidates retain pump=10: longer parks caused TUI flicker in the
/// concurrent human experiment. First-key latency still needs a physical check.
#[must_use]
pub fn choose(idle_ms: u64, battery_pct: u64, busy_fraction: f64) -> Knobs {
    let quiet_after = if battery_pct <= 20 { 2000 } else { 10000 };
    if idle_ms < quiet_after || !busy_fraction.is_finite() || busy_fraction > 0.5 {
        Knobs {
            deadline_bsp: 0,
            idlesleep: 0,
            netpark_ms: 10,
            pumppark_ms: 10,
        }
    } else {
        Knobs {
            deadline_bsp: 1,
            idlesleep: 0,
            netpark_ms: 10,
            pumppark_ms: 10,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn input_and_compile_override_battery() {
        assert_eq!(choose(0, 10, 0.0).deadline_bsp, 0);
        assert_eq!(choose(9000, 10, 0.6).deadline_bsp, 0);
        assert_eq!(choose(9000, 10, 0.0).deadline_bsp, 1);
        assert_eq!(choose(9000, 10, 0.3).deadline_bsp, 1);
        assert_eq!(choose(9000, 50, 0.0).deadline_bsp, 0);
        assert_eq!(choose(10000, 50, 0.0).deadline_bsp, 1);
        assert_eq!(choose(9000, 50, f64::NAN).netpark_ms, 10);
        for idle in [0, 9000, 10000, 100000] {
            assert_eq!(choose(idle, 10, 0.0).pumppark_ms, 10);
        }
    }
}
