//! Counterfactual disk replay. Counts wake opportunities, not measured watts.
extern crate alloc;
use crate::trace::Sample;
use alloc::{collections::BTreeMap, string::String, vec::Vec};
use core::fmt::Write;

#[derive(Clone, Copy, Debug)]
pub struct Request {
    pub seq: u64,
    pub time_us: u64,
    pub pid: u32,
    pub op: u8,
}
impl Request {
    pub fn parse(line: &str) -> Result<Self, &'static str> {
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        if fields.len() != 6 {
            return Err("invalid disk request");
        }
        let _: u64 = fields[4].parse().map_err(|_| "invalid disk offset")?;
        let _: u64 = fields[5].parse().map_err(|_| "invalid disk bytes")?;
        Ok(Self {
            seq: fields[0].parse().map_err(|_| "invalid seq")?,
            time_us: fields[1].parse().map_err(|_| "invalid disk timestamp")?,
            pid: fields[2].parse().map_err(|_| "invalid disk pid")?,
            op: match fields[3] {
                "R" => b'R',
                "W" => b'W',
                "F" => b'F',
                _ => return Err("invalid disk op"),
            },
        })
    }
}
/// Fixed, boot-aligned batch boundaries; reads never delayed.
///
/// A flush barrier drains pending writes immediately.
/// Logger PIDs must be identified by caller.
/// Wakes are gaps >= APST timeout, with first request counted as one cold wake.
#[must_use]
pub fn replay(
    requests: &[Request],
    delay_us: u64,
    logger_us: u64,
    loggers: &[u32],
    apst_us: u64,
) -> u64 {
    let mut times = Vec::new();
    let mut pending = Vec::new();
    for r in requests {
        if r.op == b'R' {
            times.push(r.time_us);
            continue;
        }
        if r.op == b'F' && !(loggers.contains(&r.pid) && logger_us > 0) {
            for &t in &pending {
                times.push(core::cmp::min(t, r.time_us));
            }
            pending.clear();
            times.push(r.time_us);
            continue;
        }
        let delay = if loggers.contains(&r.pid) && logger_us > 0 {
            logger_us
        } else {
            delay_us
        };
        let t = r
            .time_us
            .saturating_add(delay.saturating_sub(1))
            .checked_div(delay)
            .map_or(r.time_us, |n| n.saturating_mul(delay));
        pending.push(t);
    }
    times.extend(pending);
    times.sort_unstable();
    if times.is_empty() {
        return 0;
    }
    1 + times
        .windows(2)
        .filter(|p| p[1] > p[0] && p[1] - p[0] >= apst_us)
        .count() as u64
}

pub fn disk_report(samples: &[Sample], start: u64, end: u64) -> Result<String, &'static str> {
    let mut requests: Vec<_> = samples
        .iter()
        .flat_map(|s| s.requests.iter().copied())
        .filter(|r| r.time_us >= start && r.time_us <= end)
        .collect();
    requests.sort_unstable_by_key(|r| r.seq);
    requests.dedup_by_key(|r| r.seq);
    if requests.is_empty() {
        return Ok(String::from("counted disk trace unavailable\n"));
    }
    let missing: u64 = requests
        .windows(2)
        .map(|p| p[1].seq.saturating_sub(p[0].seq + 1))
        .sum();
    let mut out = String::new();
    let _ = writeln!(
        out,
        "counted disk requests={} missing-sequence-requests={missing}; replay covers observed requests only",
        requests.len()
    );
    let mut writers = BTreeMap::new();
    for r in &requests {
        if r.op == b'W' {
            *writers.entry(r.pid).or_insert(0u64) += 1;
        }
    }
    for (pid, n) in writers {
        let _ = writeln!(
            out,
            "counted disk writer pid={pid} writes={n} writes/s={:.3}",
            n as f64 / ((end - start) as f64 / 1e6)
        );
    }
    let mut gaps = [0u64; 7];
    for p in requests.windows(2) {
        let dt = p[1].time_us.saturating_sub(p[0].time_us);
        let i = [10000, 100000, 1000000, 5000000, 30000000, 120000000]
            .iter()
            .position(|e| dt < *e)
            .unwrap_or(6);
        gaps[i] += 1;
    }
    let _ = writeln!(
        out,
        "counted observed gap bins (<10,100,1000,5000,30000,120000 ms,rest)={gaps:?}; missing requests bias gaps upward"
    );
    let loggers: Vec<_> = samples
        .iter()
        .flat_map(|s| s.processes.keys())
        .filter(|(_, n)| n == "klogd" || n == "powerlog")
        .map(|(p, _)| *p)
        .collect();
    for delay in [0, 1, 5, 30] {
        for logger in [0, 60, 120] {
            let n = replay(
                &requests,
                delay * 1_000_000,
                logger * 1_000_000,
                &loggers,
                100_000,
            );
            let _ = writeln!(
                out,
                "attributed disk replay writeback_s={delay} logger_flush_s={logger} APST_ms=100 wakes={n} (first cold; fixed batch grid; barriers drain writes; no cache coalescing)"
            );
        }
    }
    Ok(out)
}

/// Package model depends on measured simultaneous idle residency, never the
/// product of per-core idle fractions. Calibration is specific to a knob set.
#[derive(Clone, Copy, Debug)]
pub struct Model {
    pub idle_w: f64,
    pub active_w: f64,
    pub rest_w: f64,
    pub wakes_s: f64,
}
impl Model {
    // Preserve the original floating-point rounding and overflow behavior.
    #[allow(clippy::manual_midpoint)]
    pub fn fit(a: Observation, b: Observation) -> Result<Self, &'static str> {
        let d = a.all_idle_fraction - b.all_idle_fraction;
        if d.abs() < 0.01 {
            return Err("insufficient overlap variation for fit");
        }
        let slope = (a.package_w - b.package_w) / d;
        let active = a.package_w - slope * a.all_idle_fraction;
        let model = Self {
            idle_w: active + slope,
            active_w: active,
            rest_w: (a.rest_w + b.rest_w) / 2.0,
            wakes_s: (a.wakes_s + b.wakes_s) / 2.0,
        };
        if !model.idle_w.is_finite()
            || !model.active_w.is_finite()
            || model.idle_w < 0.0
            || model.active_w < model.idle_w
        {
            return Err("nonphysical fit");
        }
        Ok(model)
    }
    #[must_use]
    pub fn predict(&self, overlap: f64) -> f64 {
        self.rest_w + self.idle_w * overlap + self.active_w * (1.0 - overlap)
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Observation {
    pub busy_cores: f64,
    pub all_idle_fraction: f64,
    pub package_w: f64,
    pub rest_w: f64,
    pub wakes_s: f64,
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn batching_and_barriers() {
        let req = |seq, time_us, op| Request {
            seq,
            time_us,
            pid: 6,
            op,
        };
        let r = [req(1, 0, b'W'), req(2, 500000, b'W'), req(3, 1500000, b'R')];
        assert_eq!(replay(&r, 0, 0, &[], 100000), 3);
        assert_eq!(replay(&r, 1000000, 0, &[], 100000), 3); // t=0 stays at boundary
        assert_eq!(replay(&r, 0, 2000000, &[6], 100000), 3);
        let r = [req(1, 100, b'W'), req(2, 200, b'W'), req(3, 300, b'F')];
        assert_eq!(replay(&r, 1000000, 0, &[], 100000), 1);
    }
    #[test]
    fn overlap_fit() {
        let a = Observation {
            busy_cores: 0.0,
            all_idle_fraction: 0.8,
            package_w: 2.0,
            rest_w: 4.0,
            wakes_s: 100.0,
        };
        let b = Observation {
            all_idle_fraction: 0.2,
            package_w: 5.0,
            ..a
        };
        let m = Model::fit(a, b).unwrap();
        assert!((m.predict(0.5) - 7.5).abs() < 1e-9);
        assert!(Model::fit(a, a).is_err());
    }
}

/// Actual sample boundaries, strict battery-only constant package controls.
/// APST affects platform rest and must be held constant for this package fit.
pub fn observation(samples: &[Sample], start: u64, end: u64) -> Result<Observation, &'static str> {
    let selected: Vec<_> = samples
        .iter()
        .filter(|s| s.time_us >= start && s.time_us <= end)
        .collect();
    let a = *selected.first().ok_or("empty model window")?;
    let b = *selected.last().ok_or("empty model window")?;
    let dt = b
        .time_us
        .checked_sub(a.time_us)
        .filter(|v| *v > 0)
        .ok_or("short model window")?;
    for s in &selected {
        if s.value("ac") != Some(0) || s.value("valid") != Some(1) {
            return Err("model needs battery-only valid gauge");
        }
        for key in [
            "deadline_bsp",
            "idlesleep",
            "netpark_ms",
            "pumppark_ms",
            "idleio",
            "idlemwait",
            "aspm",
            "dim",
            "backlight",
            "online_cpus",
        ] {
            if s.power.get(key) != a.power.get(key) {
                return Err("mixed model configuration");
            }
        }
        if s.disk.get("apst_ms") != a.disk.get("apst_ms") {
            return Err("mixed APST configuration");
        }
    }
    let delta = |key| {
        b.value(key)
            .zip(a.value(key))
            .and_then(|(b, a)| b.checked_sub(a))
            .ok_or("missing or reset model counter")
    };
    let overlap = delta("all_idle_ms")? as f64 * 1000.0 / dt as f64;
    if !(0.0..=1.0).contains(&overlap) {
        return Err("invalid all-core overlap");
    }
    let package = delta("pkg_energy_uj")? as f64 / dt as f64;
    let energy = a
        .value("energy_now_mwh")
        .zip(b.value("energy_now_mwh"))
        .and_then(|(a, b)| a.checked_sub(b))
        .ok_or("missing battery discharge")?;
    let cores = a.value("online_cpus").ok_or("missing core count")? as f64;
    let busy_cores = (cores - delta("halted_ms")? as f64 * 1000.0 / dt as f64).clamp(0.0, cores);
    Ok(Observation {
        busy_cores,
        all_idle_fraction: overlap,
        package_w: package,
        rest_w: energy as f64 * 3_600_000.0 / dt as f64 - package,
        wakes_s: delta("cpu_irqs")? as f64 * 1e6 / dt as f64,
    })
}

/// Conditional replay error: uses held-out observed overlap. This is not a
/// counterfactual predictor of how unseen knobs change overlap or interrupts.
pub fn validation(samples: &[Sample], ranges: [(u64, u64); 3]) -> Result<String, &'static str> {
    let a = observation(samples, ranges[0].0, ranges[0].1)?;
    let b = observation(samples, ranges[1].0, ranges[1].1)?;
    let h = observation(samples, ranges[2].0, ranges[2].1)?;

    let first = |r: (u64, u64)| {
        samples
            .iter()
            .find(|s| s.time_us >= r.0 && s.time_us <= r.1)
            .ok_or("empty calibration")
    };
    let setting_a = first(ranges[0])?;
    let setting_b = first(ranges[1])?;
    let setting_h = first(ranges[2])?;
    let settings = [
        KnobSetting::from_sample(setting_a)?,
        KnobSetting::from_sample(setting_b)?,
    ];
    let source = KnobSetting::from_sample(setting_h)?;
    let mut simulator = Simulator::fit([
        Candidate {
            setting: settings[0],
            observation: a,
        },
        Candidate {
            setting: settings[1],
            observation: b,
        },
    ])?;
    let mut training = Vec::new();
    let mut interrupt_models = [(0.0, 0.0); 2];
    for (index, range) in ranges[..2].iter().enumerate() {
        let mut points = Vec::new();
        for pair in samples.windows(2) {
            if pair[0].time_us >= range.0 && pair[1].time_us <= range.1 {
                points.push(observation(pair, pair[0].time_us, pair[1].time_us)?);
            }
        }
        let count = points.len() as f64;
        let mx = points.iter().map(|o| o.busy_cores).sum::<f64>() / count;
        let my = points.iter().map(|o| o.wakes_s).sum::<f64>() / count;
        let var = points
            .iter()
            .map(|o| {
                let x = o.busy_cores - mx;
                x * x
            })
            .sum::<f64>();
        let cov = points
            .iter()
            .map(|o| (o.busy_cores - mx) * (o.wakes_s - my))
            .sum::<f64>();
        let slope = if var > 1e-8 { cov / var } else { 0.0 };
        interrupt_models[index] = ((my - slope * mx).max(0.0), slope);
        training.extend(points);
    }
    simulator.activity = Some(ActivityModel::fit(&training)?);
    simulator.interrupt_models = Some(interrupt_models);
    let model = simulator;
    let prediction = simulator.predict(h, source, source)?;
    let pred = prediction.battery_w;
    let actual = h.package_w + h.rest_w;
    let mut out = String::new();
    let losses: u64 = samples.iter().map(|s| s.invalid_disk_rows).sum();
    let _ = writeln!(
        out,
        "counted malformed auxiliary disk rows in input={losses}; fit uses unchanged power counters"
    );

    let _ = writeln!(
        out,
        "attributed fit {model:?}; training observations {a:?} {b:?}"
    );
    let _ = writeln!(
        out,
        "measured held-out battery W={actual:.6}; attributed prediction W={pred:.6}; derived error W={:.6} percent={:.3}",
        pred - actual,
        (pred - actual) * 100.0 / actual
    );
    let _ = writeln!(
        out,
        "counted held-out interrupts/s={:.3}; attributed fitted interrupts/s={:.3}; derived error percent={:.3}",
        h.wakes_s,
        prediction.interrupts_s,
        (prediction.interrupts_s - h.wakes_s) * 100.0 / h.wakes_s
    );
    for (index, target) in settings.iter().enumerate() {
        let p = simulator.predict(h, source, *target)?;
        let _ = writeln!(
            out,
            "attributed counterfactual candidate {index} {target:?}: battery W={:.6} interrupts/s={:.3} all-idle={:.6}",
            p.battery_w, p.interrupts_s, p.all_idle_fraction
        );
    }
    out.push_str("Conditional on held-out counted overlap; interrupts are not thread wakeups. Counterfactual overlap shifts by the calibrated A/B difference; unseen settings are refused. Candidate transfer outside the observed load range is unvalidated.\n");
    Ok(out)
}

/// Exact observed configuration. Constructed from a recorded snapshot; predictions
/// are available only for settings in the calibration pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KnobSetting([u64; 10]);
impl KnobSetting {
    pub fn from_sample(s: &Sample) -> Result<Self, &'static str> {
        let mut values = [0; 10];
        for (i, key) in [
            "deadline_bsp",
            "idlesleep",
            "netpark_ms",
            "pumppark_ms",
            "idleio",
            "idlemwait",
            "dim",
            "backlight",
            "online_cpus",
        ]
        .iter()
        .enumerate()
        {
            values[i] = s.value(key).ok_or("missing calibration knob")?;
        }
        values[9] = s
            .disk
            .get("apst_ms")
            .and_then(|v| v.parse().ok())
            .ok_or("missing APST knob")?;
        if values[5] != 0 {
            return Err("MWAIT calibration is forbidden");
        }
        Ok(Self(values))
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Candidate {
    pub setting: KnobSetting,
    pub observation: Observation,
}
#[derive(Clone, Copy, Debug)]
pub struct Prediction {
    pub battery_w: f64,
    pub interrupts_s: f64,
    pub all_idle_fraction: f64,
}
#[derive(Clone, Copy, Debug)]
pub struct Simulator {
    pub model: Model,
    pub candidates: [Candidate; 2],
    pub activity: Option<ActivityModel>,
    pub interrupt_models: Option<[(f64, f64); 2]>,
}
impl Simulator {
    // Preserve the original floating-point rounding and overflow behavior.
    #[allow(clippy::manual_midpoint)]
    pub fn fit(candidates: [Candidate; 2]) -> Result<Self, &'static str> {
        let changes: Vec<_> = (0..10)
            .filter(|i| candidates[0].setting.0[*i] != candidates[1].setting.0[*i])
            .collect();
        if changes.len() != 1 || !(changes[0] <= 4 || changes[0] == 9) {
            return Err("calibration must flip exactly one allowed knob");
        }
        let a = candidates[0].observation;
        let b = candidates[1].observation;
        let floor = (a.package_w + b.package_w) / 2.0;
        let model = Model::fit(a, b).unwrap_or(Model {
            idle_w: floor,
            active_w: floor,
            rest_w: (a.rest_w + b.rest_w) / 2.0,
            wakes_s: (a.wakes_s + b.wakes_s) / 2.0,
        });
        Ok(Self {
            model,
            candidates,
            activity: None,
            interrupt_models: None,
        })
    }
    /// Transfer the empirical all-core overlap difference to this recorded trace.
    /// This is a local counterfactual model, not independent-core probabilities.
    /// Interrupts are a per-setting mean (a proxy, not actual thread wakeups).
    pub fn predict(
        &self,
        trace: Observation,
        source: KnobSetting,
        target: KnobSetting,
    ) -> Result<Prediction, &'static str> {
        let source = self
            .candidates
            .iter()
            .find(|c| c.setting == source)
            .ok_or("unseen source setting")?;
        let target = self
            .candidates
            .iter()
            .find(|c| c.setting == target)
            .ok_or("unseen target setting")?;
        let overlap = (trace.all_idle_fraction + target.observation.all_idle_fraction
            - source.observation.all_idle_fraction)
            .clamp(0.0, 1.0);
        let busy = (trace.busy_cores + target.observation.busy_cores
            - source.observation.busy_cores)
            .max(0.0);
        let adjusted = Observation {
            busy_cores: busy,
            all_idle_fraction: overlap,
            ..trace
        };
        let package = self
            .activity
            .map_or_else(
                || self.model.predict(overlap) - self.model.rest_w,
                |m| m.predict(adjusted),
            );
        let target_index = self
            .candidates
            .iter()
            .position(|c| c.setting == target.setting)
            .unwrap();
        let interrupts = self
            .interrupt_models
            .map_or(target.observation.wakes_s, |m| {
                (m[target_index].0 + m[target_index].1 * busy).max(0.0)
            });
        Ok(Prediction {
            battery_w: package + target.observation.rest_w,
            interrupts_s: interrupts,
            all_idle_fraction: overlap,
        })
    }
}

#[cfg(test)]
mod calibration_tests {
    use super::*;
    #[test]
    fn calibrated_transfer_and_unseen_settings() {
        let zero = KnobSetting([0; 10]);
        let mut other = zero;
        other.0[0] = 1;
        let a = Observation {
            busy_cores: 0.0,
            all_idle_fraction: 0.2,
            package_w: 5.0,
            rest_w: 4.0,
            wakes_s: 500.0,
        };
        let b = Observation {
            all_idle_fraction: 0.8,
            package_w: 2.0,
            wakes_s: 100.0,
            ..a
        };
        let s = Simulator::fit([
            Candidate {
                setting: zero,
                observation: a,
            },
            Candidate {
                setting: other,
                observation: b,
            },
        ])
        .unwrap();
        let p = s.predict(a, zero, other).unwrap();
        assert!((p.battery_w - 6.0).abs() < 1e-9);
        assert!((p.all_idle_fraction - 0.8).abs() < 1e-9);
        assert_eq!(p.interrupts_s, 100.0);
        let mut unseen = other;
        unseen.0[1] = 100;
        assert!(s.predict(a, zero, unseen).is_err());
        assert!(
            Simulator::fit([
                s.candidates[0],
                Candidate {
                    setting: unseen,
                    observation: b
                }
            ])
            .is_err()
        );
    }
}

/// Nonnegative package fit: floor + busy core time + not-all-idle residency.
/// The last feature captures package eligibility without summing wake costs.
#[derive(Clone, Copy, Debug)]
pub struct ActivityModel {
    pub coefficients: [f64; 3],
}
impl ActivityModel {
    #[must_use]
    pub fn predict(&self, o: Observation) -> f64 {
        self.coefficients[0]
            + self.coefficients[1] * o.busy_cores
            + self.coefficients[2] * (1.0 - o.all_idle_fraction)
    }
    pub fn fit(data: &[Observation]) -> Result<Self, &'static str> {
        if data.len() < 3 {
            return Err("need three package observations");
        }
        let mut best = None;
        let mut best_error = f64::INFINITY;
        // Exhaust all active coefficient sets: three variables, eight faces.
        for mask in 1..8 {
            let active: Vec<usize> = (0..3).filter(|i| mask & (1 << i) != 0).collect();
            let n = active.len();
            let mut normal = [[0.0; 4]; 3];
            for o in data {
                let x = [1.0, o.busy_cores, 1.0 - o.all_idle_fraction];
                for (i, &a) in active.iter().enumerate() {
                    for (j, &b) in active.iter().enumerate() {
                        normal[i][j] += x[a] * x[b];
                    }
                    normal[i][n] += x[a] * o.package_w;
                }
            }
            let mut singular = false;
            for col in 0..n {
                let pivot = (col..n)
                    .max_by(|a, b| normal[*a][col].abs().total_cmp(&normal[*b][col].abs()))
                    .unwrap();
                if normal[pivot][col].abs() < 1e-10 {
                    singular = true;
                    break;
                }
                normal.swap(col, pivot);
                let scale = normal[col][col];
                for value in &mut normal[col][col..=n] {
                    *value /= scale;
                }
                for row in 0..n {
                    if row == col {
                        continue;
                    }
                    let scale = normal[row][col];
                    for j in col..=n {
                        normal[row][j] -= scale * normal[col][j];
                    }
                }
            }
            if singular {
                continue;
            }
            let mut coefficients = [0.0; 3];
            for (i, &a) in active.iter().enumerate() {
                coefficients[a] = normal[i][n];
            }
            if coefficients.iter().any(|v| !v.is_finite() || *v < -1e-9) {
                continue;
            }
            for c in &mut coefficients {
                *c = c.max(0.0);
            }
            let model = Self { coefficients };
            let error: f64 = data
                .iter()
                .map(|o| {
                    let e = model.predict(*o) - o.package_w;
                    e * e
                })
                .sum();
            if error < best_error {
                best = Some(model);
                best_error = error;
            }
        }
        best.ok_or("package fit singular or nonfinite")
    }
}

#[cfg(test)]
mod activity_tests {
    use super::*;
    #[test]
    fn separate_busy_energy_and_package_eligibility() {
        let make = |busy, idle| Observation {
            busy_cores: busy,
            all_idle_fraction: idle,
            package_w: 4.0 + 3.0 * busy + 2.0 * (1.0 - idle),
            rest_w: 4.0,
            wakes_s: 100.0,
        };
        let data = [
            make(0.1, 0.8),
            make(0.1, 0.5),
            make(2.0, 0.1),
            make(1.0, 0.2),
        ];
        let m = ActivityModel::fit(&data).unwrap();
        for (actual, expected) in m.coefficients.iter().zip([4.0, 3.0, 2.0]) {
            assert!((actual - expected).abs() < 1e-8);
        }
        assert!((m.predict(make(0.0, 1.0)) - 4.0).abs() < 1e-8);
    }
}
