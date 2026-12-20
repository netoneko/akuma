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
/// The fabric clock ceiling while the CPUs work, MHz: the yoga7's top FCLK level.
pub const FCLK_OPEN: u64 = 2000;
/// The ceiling while they idle: the lowest level, where Linux idles (socket 5.7 -> 2.7 W).
pub const FCLK_IDLE: u64 = 400;
/// Aggregate busy (percent of all online CPUs) that opens the ceiling: about two-thirds of one
/// core of eight, so single-threaded work counts. Idle measures ~2.6 %.
pub const FCLK_OPEN_AT_PCT: u64 = 8;
/// Busy at or above this opens the ceiling on a single lap; below it, only
/// [`FCLK_OPEN_AFTER_LAPS`] consecutive laps at [`FCLK_OPEN_AT_PCT`] do. A lone 100 ms lap
/// over 8 % is a burst (one fork, one log flush), and opening for it cost ~4 s at the top
/// clock every ~10 s on the yoga7 (0.4 W of a 3.2 W package).
pub const FCLK_OPEN_NOW_PCT: u64 = 50;
/// Consecutive busy laps that open the ceiling (300 ms at the trial policy's period).
pub const FCLK_OPEN_AFTER_LAPS: u32 = 3;
/// Below this the ceiling may close again ...
pub const FCLK_CLOSE_BELOW_PCT: u64 = 5;
/// ... after this many consecutive quiet laps (2 s at the trial policy's 100 ms period).
pub const FCLK_CLOSE_AFTER_LAPS: u32 = 20;

/// The fabric clock ceiling for this lap: open (`FCLK_OPEN`) under sustained CPU load, closed
/// (`FCLK_IDLE`) once the CPUs have stayed quiet. A band (open at 8 %, quiet below 5 %) and two
/// dwells (`busy_laps` to open, `quiet_laps` to close, both counted by the caller) keep bursts
/// from flapping it; heavy load (50 %) opens it at once.
#[must_use]
pub fn fclk_max(open: bool, busy_fraction: f64, busy_laps: u32, quiet_laps: u32) -> u64 {
    let busy_pct = if busy_fraction.is_finite() { (busy_fraction * 100.0) as u64 } else { 100 };
    if busy_pct >= FCLK_OPEN_NOW_PCT || (busy_pct >= FCLK_OPEN_AT_PCT && busy_laps >= FCLK_OPEN_AFTER_LAPS) {
        return FCLK_OPEN;
    }
    if open && (busy_pct >= FCLK_CLOSE_BELOW_PCT || quiet_laps < FCLK_CLOSE_AFTER_LAPS) {
        return FCLK_OPEN;
    }
    FCLK_IDLE
}

/// Count of consecutive laps at or above [`FCLK_OPEN_AT_PCT`], for [`fclk_max`].
#[must_use]
pub fn busy_laps(previous: u32, busy_fraction: f64) -> u32 {
    let busy = !busy_fraction.is_finite() || busy_fraction * 100.0 >= FCLK_OPEN_AT_PCT as f64;
    if busy { previous.saturating_add(1) } else { 0 }
}

/// Count of consecutive laps below [`FCLK_CLOSE_BELOW_PCT`], for [`fclk_max`].
#[must_use]
pub fn quiet_laps(previous: u32, busy_fraction: f64) -> u32 {
    let quiet = busy_fraction.is_finite() && busy_fraction * 100.0 < FCLK_CLOSE_BELOW_PCT as f64;
    if quiet { previous.saturating_add(1) } else { 0 }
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

    #[test]
    fn fclk_opens_at_once_and_closes_after_quiet() {
        // Idle at boot (ceiling never set = treated as open): closes only after the dwell.
        assert_eq!(fclk_max(true, 0.026, 0, 0), FCLK_OPEN);
        assert_eq!(fclk_max(true, 0.026, 0, FCLK_CLOSE_AFTER_LAPS), FCLK_IDLE);
        // A lone burst lap does not open it; sustained load does; heavy load at once.
        assert_eq!(fclk_max(false, 0.10, 1, 0), FCLK_IDLE);
        assert_eq!(fclk_max(false, 0.10, FCLK_OPEN_AFTER_LAPS, 0), FCLK_OPEN);
        assert_eq!(fclk_max(false, 0.60, 1, 0), FCLK_OPEN);
        assert_eq!(fclk_max(false, f64::NAN, 1, 0), FCLK_OPEN);
        // Inside the band it holds whatever it was.
        assert_eq!(fclk_max(false, 0.06, 0, 100), FCLK_IDLE);
        assert_eq!(fclk_max(true, 0.06, 0, 100), FCLK_OPEN);
        // The open counter.
        assert_eq!(busy_laps(busy_laps(0, 0.10), 0.10), 2);
        assert_eq!(busy_laps(5, 0.02), 0);
        // The dwell counter.
        let mut q = 0;
        for _ in 0..FCLK_CLOSE_AFTER_LAPS {
            q = quiet_laps(q, 0.02);
        }
        assert_eq!(q, FCLK_CLOSE_AFTER_LAPS);
        assert_eq!(quiet_laps(q, 0.06), 0);
        assert_eq!(quiet_laps(q, f64::NAN), 0);
    }
}
