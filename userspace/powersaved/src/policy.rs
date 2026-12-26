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
/// `policy=max`: the fastest setting of every knob, held whatever the input or load.
///
/// For benchmarks that must not depend on the governor (the Pop comparison in the gym repo);
/// it costs idle power (the fabric stays at its top level, ~3 W on the yoga7).
pub const MAX_KNOBS: Knobs = Knobs { deadline_bsp: 0, idlesleep: 0, netpark_ms: 10, pumppark_ms: 10 };
/// The fabric clock ceiling under `policy=max`: the firmware's top level (FCLK 2000 / MEMCLK 1000
/// on the yoga7), the setting that matched Pop's decode rate.
pub const FCLK_MAX: u64 = 2000;
/// CPPC preference under `policy=max`: 0, all performance (what Linux's `performance` EPP writes).
pub const EPP_MAX: u8 = 0;
/// CPPC ceiling under `policy=max` (`cppc_max=`), in the CPU's performance units.
///
/// The yoga7's thermal limit. Uncapped (196), 12-thread prefill held the package at ~42 W and ran the cores
/// from 45 to over 95 C in about a minute; Linux settles at 35-37 W. Capped here it holds ~37 W for
/// 5% of prefill throughput (docs/archive/YOGA7_THERMAL_RUN.md).
pub const CPPC_MAX_CAP: u8 = 160;

/// The `/dev/power` lines `policy=max` still has to write, given `/proc/power` as it stands.
///
/// Each knob that differs, `fclk_max=` where the GPU power driver is up (`fclk_max=` present),
/// and `epp=` and `cppc_max=` where CPPC is (`cppc=` present). Nothing once everything holds.
pub fn max_writes(text: &str, mut write: impl FnMut(&str, u64)) {
    let value = |key| crate::fact(text, key).and_then(|v| v.parse::<u64>().ok());
    let k = MAX_KNOBS;
    for (key, target) in [("deadline_bsp", k.deadline_bsp), ("idlesleep", k.idlesleep), ("netpark_ms", k.netpark_ms), ("pumppark_ms", k.pumppark_ms)] {
        if value(key) != Some(target) {
            write(key, target);
        }
    }
    if crate::fact(text, "fclk_max").is_some() && value("fclk_max") != Some(FCLK_MAX) {
        write("fclk_max", FCLK_MAX);
    }
    if crate::fact(text, "cppc").is_some() && value("epp") != Some(u64::from(EPP_MAX)) {
        write("epp", u64::from(EPP_MAX));
    }
    if crate::fact(text, "cppc").is_some() && value("cppc_max") != Some(u64::from(CPPC_MAX_CAP)) {
        write("cppc_max", u64::from(CPPC_MAX_CAP));
    }
}

/// Which policy a lap of `policy=auto` runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// [`max_writes`]: on the charger.
    Max,
    /// The adaptive governor ([`choose`] and [`Fabric`]): on battery, and whenever the power
    /// source is unknown, the side that cannot drain a battery by mistake.
    Trial,
}

/// `policy=auto`'s choice from `/proc/power`: [`Mode::Max`] only on `ac=1`.
#[must_use]
pub fn auto_mode(text: &str) -> Mode {
    if crate::fact(text, "ac") == Some("1") { Mode::Max } else { Mode::Trial }
}

/// The CPPC preference `policy=auto` holds on battery once one has been written: 191, Linux's
/// `balance_power` (what Pop's Battery profile writes on the yoga7).
///
/// CPPC, once on, cannot be handed back to the firmware, so after a charger session (`epp=0`)
/// battery needs a preference of its own. A boot on battery writes none and keeps the firmware's
/// P-state, the state the adaptive governor was calibrated in.
pub const EPP_BATTERY: u8 = 191;

/// On battery under `policy=auto`: the `epp=` to write, if CPPC is on with another preference.
#[must_use]
pub fn battery_epp(text: &str) -> Option<u64> {
    let epp = crate::fact(text, "epp")?.parse::<u64>().ok()?;
    (epp != u64::from(EPP_BATTERY)).then_some(u64::from(EPP_BATTERY))
}

/// The fabric clock ceiling while the CPUs idle, MHz: the lowest level, where Linux idles
/// (yoga7 socket 5.7 -> 2.7 W).
pub const FCLK_IDLE: u64 = 400;
/// The ceiling under CPU load: the firmware's second level (MEMCLK 800).
///
/// Swept on the yoga7 (docs/archive/POWER_EXPERIMENT_YOGA7.md § The fabric ladder): 4-core work
/// runs as fast as with no ceiling (6.1-6.7 s vs 6.2 s) at about 8 W less socket power, and
/// memory-bound work about 9 % slower. Asked for 600 or 800, the firmware picks 1000 too.
pub const FCLK_LOAD: u64 = 1000;
/// The ceiling under heavy memory traffic: matches no ceiling within 4 % on every workload.
pub const FCLK_WIDE: u64 = 1200;
/// Aggregate busy (percent of all online CPUs) counted as load: about two-thirds of one core of
/// eight, so single-threaded work counts. Idle measures ~2.6 %.
pub const FCLK_OPEN_AT_PCT: u64 = 8;
/// Busy at or above this opens the ceiling on a single lap.
///
/// Below it, only [`FCLK_OPEN_AFTER_LAPS`] consecutive laps at [`FCLK_OPEN_AT_PCT`] do. A lone 100 ms lap
/// over 8 % is a burst (one fork, one log flush), and opening for it cost ~4 s at the top
/// clock every ~10 s on the yoga7 (0.4 W of a 3.2 W package).
pub const FCLK_OPEN_NOW_PCT: u64 = 50;
/// Consecutive busy laps that open the ceiling (300 ms at the trial policy's period).
pub const FCLK_OPEN_AFTER_LAPS: u32 = 3;
/// Below this the ceiling may close again ...
pub const FCLK_CLOSE_BELOW_PCT: u64 = 5;
/// ... after this many consecutive quiet laps (2 s at the trial policy's 100 ms period).
pub const FCLK_CLOSE_AFTER_LAPS: u32 = 20;
/// DRAM traffic (reads + writes, MB/s) that widens the ceiling to [`FCLK_WIDE`].
///
/// The firmware's counter, after [`FCLK_OPEN_AFTER_LAPS`] laps at [`FCLK_LOAD`]. At 1000 MHz memory-bound
/// work moved 17-20 GB/s and 4-core compute work 9 GB/s.
pub const DRAM_WIDEN_MBS: u64 = 14_000;
/// Below this for [`FCLK_CLOSE_AFTER_LAPS`] laps the ceiling narrows back to [`FCLK_LOAD`].
pub const DRAM_NARROW_MBS: u64 = 8_000;

/// GPU power (`gfx_mw`) that counts as GPU work, mW: the ceiling opens to [`FCLK_WIDE`] on one such lap.
///
/// The yoga7's GPU idles at 0.4-0.7 W with no clock floor and decodes at 25 W. CPU load cannot stand in for
/// it: the thread waiting for the GPU is all there is, one core of twelve (8.3 %) if it spins, none if it sleeps.
pub const GFX_OPEN_MW: u64 = 2_000;
/// Below this the GPU is idle again, and the CPU and DRAM rules decide.
pub const GFX_CLOSE_MW: u64 = 1_000;

/// The fabric clock ceiling as a three-step ladder, one [`Fabric::step`] per lap.
///
/// Idle -> [`FCLK_IDLE`]; sustained CPU load -> [`FCLK_LOAD`]; heavy DRAM traffic on top, or GPU work ->
/// [`FCLK_WIDE`]. Every move up and down has a band and a dwell, so bursts do not flap it. The
/// firmware left alone jumps to its top level for any load, which costs power and buys nothing
/// below memory saturation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Fabric {
    busy_laps: u32,
    quiet_laps: u32,
    hot_laps: u32,
    cool_laps: u32,
    gpu: bool,
}

impl Fabric {
    /// The ceiling for this lap, from the one in force (`current`, MHz; `None` = never set,
    /// treated as open), the aggregate busy fraction, and the last sample's DRAM traffic in MB/s and
    /// GPU power in mW.
    pub fn step(&mut self, current: Option<u64>, busy_fraction: f64, dram_mbs: Option<u64>, gfx_mw: Option<u64>) -> u64 {
        let busy_pct = if busy_fraction.is_finite() { (busy_fraction * 100.0) as u64 } else { 100 };
        self.busy_laps = if busy_pct >= FCLK_OPEN_AT_PCT { self.busy_laps.saturating_add(1) } else { 0 };
        self.quiet_laps = if busy_pct < FCLK_CLOSE_BELOW_PCT { self.quiet_laps.saturating_add(1) } else { 0 };
        let dram = dram_mbs.unwrap_or(0);
        self.hot_laps = if dram >= DRAM_WIDEN_MBS { self.hot_laps.saturating_add(1) } else { 0 };
        self.cool_laps = if dram < DRAM_NARROW_MBS { self.cool_laps.saturating_add(1) } else { 0 };

        // A lost sample keeps the last answer: closing under a running GPU costs it most of its speed.
        self.gpu = gfx_mw.map_or(self.gpu, |mw| mw >= if self.gpu { GFX_CLOSE_MW } else { GFX_OPEN_MW });
        if self.gpu {
            self.quiet_laps = 0;
            self.cool_laps = 0;
            return FCLK_WIDE;
        }

        let open = current.is_none_or(|c| c > FCLK_IDLE);
        let wide = current.is_none_or(|c| c > FCLK_LOAD);
        let loaded = busy_pct >= FCLK_OPEN_NOW_PCT || self.busy_laps >= FCLK_OPEN_AFTER_LAPS;
        let stays_open = open && (busy_pct >= FCLK_CLOSE_BELOW_PCT || self.quiet_laps < FCLK_CLOSE_AFTER_LAPS);
        if !loaded && !stays_open {
            return FCLK_IDLE;
        }
        // Memory: only measured while open; widen on sustained traffic, narrow when it fades.
        if self.hot_laps >= FCLK_OPEN_AFTER_LAPS || (wide && self.cool_laps < FCLK_CLOSE_AFTER_LAPS) {
            FCLK_WIDE
        } else {
            FCLK_LOAD
        }
    }
}

/// `dram_mbs:R/W` out of `/proc/power`'s `smu_metrics=` line: reads plus writes, MB/s.
#[must_use]
pub fn dram_mbs(metrics_line: &str) -> Option<u64> {
    let v = metrics_line.split(' ').find_map(|f| f.strip_prefix("dram_mbs:"))?;
    let (r, w) = v.split_once('/')?;
    Some(r.parse::<u64>().ok()?.saturating_add(w.parse::<u64>().ok()?))
}

/// `gfx_mw:<mW>` out of `/proc/power`'s `smu_metrics=` line: what the GPU draws.
#[must_use]
pub fn gfx_mw(metrics_line: &str) -> Option<u64> {
    metrics_line.split(' ').find_map(|f| f.strip_prefix("gfx_mw:"))?.parse().ok()
}

/// The core temperature at which [`FanGuard`] runs the fans at full speed, C.
///
/// 13 C of runway under Tjmax (100 C). The EC's own curve tops out near 4300 rpm whatever the core does; full speed
/// (5700) is reachable only by an explicit target.
pub const FAN_HOT_C: f64 = 87.0;
/// Back to the EC's curve once the hottest core is under this, C, and [`FAN_HOLD_MS`] has passed.
pub const FAN_COOL_C: f64 = 75.0;
/// Least time at full speed since the last hot lap, for the temperature to settle.
///
/// The hottest
/// core swings 10-15 C within seconds under load (full fans pulled it from 98 to 84 C in one lap
/// on the yoga7, then it climbed straight back), so a temperature gap alone flapped the fans.
pub const FAN_HOLD_MS: u64 = 20_000;
/// `fan_rpm=` for full speed: the yoga7's first fan maximum (5700; the second's is 5400 and the
/// EC holds it there).
pub const FAN_FULL_RPM: u64 = 5700;

/// `core_max_c:<c>` out of `/proc/power`'s `smu_thermal=` line.
#[must_use]
pub fn core_max_c(thermal_line: &str) -> Option<f64> {
    thermal_line.split(' ').find_map(|f| f.strip_prefix("core_max_c:"))?.parse().ok()
}

/// Fans at full speed from [`FAN_HOT_C`] until under [`FAN_COOL_C`], the EC's curve otherwise.
/// Independent of the policy: it runs every lap where the kernel can set the fans.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FanGuard {
    /// When the fans went to full (`now_ms`), while they are there.
    pub forced_at: Option<u64>,
}

impl FanGuard {
    /// The `fan_rpm=` to write this lap, if the state changes. No reading changes nothing.
    pub fn step(&mut self, now_ms: u64, core_c: Option<f64>) -> Option<u64> {
        let c = core_c?;
        match self.forced_at {
            None if c >= FAN_HOT_C => {
                self.forced_at = Some(now_ms);
                Some(FAN_FULL_RPM)
            }
            // A hot lap while held restarts the hold.
            Some(_) if c >= FAN_HOT_C => {
                self.forced_at = Some(now_ms);
                None
            }
            Some(t) if c < FAN_COOL_C && now_ms.saturating_sub(t) >= FAN_HOLD_MS => {
                self.forced_at = None;
                Some(0)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fans_full_at_87_auto_under_75_after_20s() {
        let line = "soc_c:89.12 gfx_c:80.00 skin_c:0.00 core_max_c:97.25 stapm:51 throttle:prochot:0";
        assert_eq!(core_max_c(line), Some(97.25));
        assert_eq!(core_max_c("soc_c:1"), None);
        let mut g = FanGuard::default();
        assert_eq!(g.step(0, None), None);
        assert_eq!(g.step(1_000, Some(86.9)), None);
        assert_eq!(g.step(2_000, Some(87.0)), Some(FAN_FULL_RPM));
        assert_eq!(g.step(3_000, Some(70.0)), None, "cool, but inside the hold (the yoga7's flap)");
        assert_eq!(g.step(10_000, Some(99.0)), None, "already full; restarts the hold");
        assert_eq!(g.step(10_000 + FAN_HOLD_MS - 1, Some(60.0)), None);
        assert_eq!(g.step(10_000 + FAN_HOLD_MS, Some(76.0)), None, "held long enough, not cool enough");
        assert_eq!(g.step(10_000 + FAN_HOLD_MS, None), None, "a lost reading keeps the fans up");
        assert_eq!(g.step(10_000 + FAN_HOLD_MS, Some(74.9)), Some(0));
        assert_eq!(g.step(10_000 + FAN_HOLD_MS + 1_000, Some(74.0)), None);
    }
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

    fn run(f: &mut Fabric, cur: &mut Option<u64>, laps: u32, busy: f64, dram: u64) -> u64 {
        for _ in 0..laps {
            let sample = cur.is_none_or(|c| c > FCLK_IDLE).then_some(dram);
            *cur = Some(f.step(*cur, busy, sample, Some(400)));
        }
        cur.unwrap()
    }

    #[test]
    fn fabric_ladder() {
        let (mut f, mut c) = (Fabric::default(), None);
        // Boot (never set) idles closed only after the quiet dwell.
        assert_eq!(run(&mut f, &mut c, 1, 0.026, 0), FCLK_WIDE);
        assert_eq!(run(&mut f, &mut c, FCLK_CLOSE_AFTER_LAPS, 0.026, 0), FCLK_IDLE);
        // A lone burst lap does not open it; sustained load opens to the load level only.
        assert_eq!(run(&mut f, &mut c, 1, 0.10, 0), FCLK_IDLE);
        assert_eq!(run(&mut f, &mut c, 1, 0.02, 0), FCLK_IDLE);
        assert_eq!(run(&mut f, &mut c, FCLK_OPEN_AFTER_LAPS, 0.10, 0), FCLK_LOAD);
        // Heavy memory traffic widens after the dwell, then narrows when it fades.
        assert_eq!(run(&mut f, &mut c, 2, 0.30, 16_000), FCLK_LOAD);
        assert_eq!(run(&mut f, &mut c, 1, 0.30, 16_000), FCLK_WIDE);
        assert_eq!(run(&mut f, &mut c, 5, 0.30, 10_000), FCLK_WIDE);
        assert_eq!(run(&mut f, &mut c, FCLK_CLOSE_AFTER_LAPS, 0.30, 5_000), FCLK_LOAD);
        // Quiet closes it.
        assert_eq!(run(&mut f, &mut c, FCLK_CLOSE_AFTER_LAPS, 0.02, 0), FCLK_IDLE);
        // Heavy CPU load opens at once; garbage busy counts as load.
        assert_eq!(run(&mut f, &mut c, 1, 0.60, 0), FCLK_LOAD);
        let (mut g, mut d) = (Fabric::default(), Some(FCLK_IDLE));
        assert_eq!(run(&mut g, &mut d, 1, f64::NAN, 0), FCLK_LOAD);
    }

    #[test]
    fn fabric_follows_the_gpu() {
        let mut f = Fabric::default();
        // Closed, CPUs idle: one lap of GPU work opens it wide, whatever the CPU does.
        assert_eq!(f.step(Some(FCLK_IDLE), 0.02, Some(600), Some(700)), FCLK_IDLE);
        assert_eq!(f.step(Some(FCLK_IDLE), 0.02, Some(600), Some(GFX_OPEN_MW)), FCLK_WIDE);
        // It stays through a long decode with sleeping CPUs, a DRAM counter that reads low, and a lost sample.
        for _ in 0..10 * FCLK_CLOSE_AFTER_LAPS {
            assert_eq!(f.step(Some(FCLK_WIDE), 0.0, Some(600), Some(25_000)), FCLK_WIDE);
        }
        assert_eq!(f.step(Some(FCLK_WIDE), 0.0, None, None), FCLK_WIDE);
        assert_eq!(f.step(Some(FCLK_WIDE), 0.0, None, Some(1_500)), FCLK_WIDE, "inside the band");
        // GPU idle: the usual quiet dwell, then closed.
        for _ in 1..FCLK_CLOSE_AFTER_LAPS {
            assert_ne!(f.step(Some(FCLK_WIDE), 0.0, Some(600), Some(500)), FCLK_IDLE);
        }
        assert_eq!(f.step(Some(FCLK_LOAD), 0.0, Some(600), Some(500)), FCLK_IDLE);
        assert_eq!(gfx_mw("fclk:400 socclk:600 memclk:400 gfxclk:0 socket_mw:2716 gfx_mw:403 cores_mw:113"), Some(403));
        assert_eq!(gfx_mw("fclk:400"), None);
    }

    fn writes(text: &str) -> Vec<(String, u64)> {
        let mut w = Vec::new();
        max_writes(text, |k, v| w.push((k.to_string(), v)));
        w
    }

    #[test]
    fn max_writes_only_what_differs() {
        // Boot state on the yoga7: deadline tick on, fabric never set, CPPC untouched.
        let boot = "deadline_bsp=1\nidlesleep=0\nnetpark_ms=10\npumppark_ms=10\nfclk_max=boot\ncppc=0\nepp=none\n";
        let want = [("deadline_bsp", 0), ("fclk_max", FCLK_MAX), ("epp", 0), ("cppc_max", u64::from(CPPC_MAX_CAP))]
            .map(|(k, v)| (k.to_string(), v));
        assert_eq!(writes(boot), want);
        // Once applied, nothing.
        assert!(writes("deadline_bsp=0\nidlesleep=0\nnetpark_ms=10\npumppark_ms=10\nfclk_max=2000\ncppc=1\nepp=0\ncppc_max=160\n").is_empty());
        // No GPU power driver and no CPPC (QEMU, Firecracker): only the knobs.
        assert_eq!(writes("deadline_bsp=0\nidlesleep=1\nnetpark_ms=10\npumppark_ms=10\n"), [("idlesleep".to_string(), 0)]);
    }

    #[test]
    fn auto_follows_the_charger() {
        assert_eq!(auto_mode("source=ec\nac=1\n"), Mode::Max);
        assert_eq!(auto_mode("source=ec\nac=0\n"), Mode::Trial);
        // No power source (QEMU) or a garbled line: battery behaviour.
        assert_eq!(auto_mode("source=none\n"), Mode::Trial);
        assert_eq!(auto_mode("ac=yes\n"), Mode::Trial);
        // Battery after the charger: back from max's epp=0; already there, nothing.
        assert_eq!(battery_epp("cppc=1\nepp=0\n"), Some(191));
        assert_eq!(battery_epp("cppc=1\nepp=191\n"), None);
        // Never written (a boot on battery) or no CPPC: the firmware keeps its P-state.
        assert_eq!(battery_epp("cppc=0\nepp=none\n"), None);
        assert_eq!(battery_epp("ac=0\n"), None);
    }

    #[test]
    fn dram_from_metrics() {
        let line = "fclk:400 socclk:600 memclk:400 gfxclk:0 socket_mw:2716 gfx_mw:0 cores_mw:113 dram_mbs:7235/3873";
        assert_eq!(dram_mbs(line), Some(11_108));
        assert_eq!(dram_mbs("fclk:400"), None);
        assert_eq!(dram_mbs("dram_mbs:x/1"), None);
    }
}
