//! Read-only analysis of complete powerlog samples. No energy is assigned to a PID:
//! CPU time does not identify package residency or device power.
extern crate alloc;
use alloc::{
    collections::BTreeMap,
    format,
    string::{String, ToString},
    vec::Vec,
};
use core::fmt::Write;

#[derive(Debug)]
pub struct Sample {
    pub time_us: u64,
    pub power: BTreeMap<String, String>,
    pub processes: BTreeMap<(u32, String), u64>,
    pub busy_ticks: u64,
    pub switches: BTreeMap<(u32, String), u64>,
    pub disk: BTreeMap<String, String>,
    pub requests: Vec<crate::simulator::Request>,
    pub invalid_disk_rows: u64,
}
impl Sample {
    #[must_use]
    pub fn value(&self, key: &str) -> Option<u64> {
        self.power.get(key)?.parse().ok()
    }
}
/// Discard torn samples; reject malformed complete samples rather than invent zeros.
pub fn parse(text: &str) -> Result<Vec<Sample>, &'static str> {
    let mut result = Vec::new();
    let mut start = None;
    let mut offset = 0;
    for raw in text.split_inclusive('\n') {
        let line = raw.trim_end_matches('\n').trim_end_matches('\r');
        if line.starts_with("sample ") {
            start = Some(offset);
        }
        if line == "end" {
            let begin = start.take().ok_or("end without sample")?;
            result.append(&mut parse_complete(&text[begin..offset + raw.len()])?);
        }
        offset += raw.len();
    }
    Ok(result)
}

// Validate only after the end marker: a growing file may end at any byte.
fn parse_complete(text: &str) -> Result<Vec<Sample>, &'static str> {
    let mut result = Vec::new();
    let mut current = None;
    let mut section = "";
    let mut busy = None;
    for line in text.lines() {
        if line.starts_with("sample ") {
            let time_us = line
                .split_ascii_whitespace()
                .find_map(|s| s.strip_prefix("t_us="))
                .and_then(|s| s.parse().ok())
                .ok_or("invalid timestamp")?;
            current = Some(Sample {
                time_us,
                power: BTreeMap::new(),
                processes: BTreeMap::new(),
                busy_ticks: 0,
                switches: BTreeMap::new(),
                disk: BTreeMap::new(),
                requests: Vec::new(),
                invalid_disk_rows: 0,
            });
            busy = None;
        } else if line == "end" {
            let mut sample = current.take().ok_or("end without sample")?;
            sample.busy_ticks = busy.ok_or("missing aggregate cpu")?;
            result.push(sample);
        } else if line.starts_with('[') {
            section = line;
        } else if let Some(s) = current.as_mut() {
            match section {
                "[power]" => {
                    if let Some((k, v)) = line.split_once('=') {
                        s.power.insert(k.to_string(), v.to_string());
                    }
                }
                "[procs]" => {
                    let (pid, rest) = line.split_once(' ').ok_or("invalid process")?;
                    let (prefix, last) = rest.rsplit_once(' ').ok_or("invalid process")?;
                    let (name, ticks, switches) = match prefix.rsplit_once(' ') {
                        Some((name, ticks)) if ticks.parse::<u64>().is_ok() => {
                            (name, ticks, last.parse().ok())
                        }
                        _ => (prefix, last, None),
                    };
                    let id = (pid.parse().map_err(|_| "invalid pid")?, name.to_string());
                    if let Some(n) = switches {
                        s.switches.insert(id.clone(), n);
                    }
                    s.processes
                        .insert(id, ticks.parse().map_err(|_| "invalid ticks")?);
                }
                "[disk]" => {
                    if let Some((k, v)) = line.split_once('=') {
                        s.disk.insert(k.to_string(), v.to_string());
                    }
                }
                "[disktrace]" => match crate::simulator::Request::parse(line) {
                    Ok(request) => s.requests.push(request),
                    Err(_) => s.invalid_disk_rows += 1,
                },

                "[stat]" if line.starts_with("cpu ") => {
                    let values: Result<Vec<u64>, _> = line
                        .split_ascii_whitespace()
                        .skip(1)
                        .map(str::parse)
                        .collect();
                    let values = values.map_err(|_| "invalid cpu")?;
                    if values.len() < 4 {
                        return Err("short cpu");
                    }
                    busy = Some(values[0] + values[1] + values[2]);
                }
                _ => {}
            }
        }
    }
    Ok(result)
}

/// Window uses actual complete sample boundaries, never interpolation.
pub fn report(
    samples: &[Sample],
    start_us: u64,
    end_us: u64,
    hz: u64,
) -> Result<String, &'static str> {
    if hz == 0 {
        return Err("hz must be positive");
    }
    let selected: Vec<_> = samples
        .iter()
        .filter(|s| s.time_us >= start_us && s.time_us <= end_us)
        .collect();
    if selected.len() < 2 {
        return Err("need two complete samples");
    }
    let first = selected[0];
    let last = selected[selected.len() - 1];
    let dt = last
        .time_us
        .checked_sub(first.time_us)
        .filter(|d| *d > 0)
        .ok_or("nonpositive window")?;
    let secs = dt as f64 / 1e6;
    let mut out = format!(
        "counted window t_us={}..{} ({secs:.3} s), {} complete samples; CPU clock assumption hz={hz}\n",
        first.time_us,
        last.time_us,
        selected.len()
    );
    let invalid: u64 = selected.iter().map(|s| s.invalid_disk_rows).sum();
    let _ = writeln!(
        out,
        "counted discarded malformed auxiliary disk rows={invalid}; energy/CPU fields remain strict"
    );
    let delta = |key: &str| last.value(key)?.checked_sub(first.value(key)?);
    // Do not score charging, invalid gauges or counter resets as a saving.
    if selected.iter().any(|s| {
        s.value("ac") != Some(0)
            || s.value("valid") != Some(1)
            || s.value("online_cpus") != first.value("online_cpus")
    }) {
        return Err("AC, invalid gauge, or core count changed");
    }
    for pair in selected.windows(2) {
        if pair[1].time_us <= pair[0].time_us {
            return Err("counter reset");
        }
        for key in [
            "pkg_energy_uj",
            "cpu_irqs",
            "halted_ms",
            "all_idle_ms",
            "all_idle_spells",
        ] {
            if let (Some(a), Some(b)) = (pair[0].value(key), pair[1].value(key))
                && b < a
            {
                return Err("counter reset");
            }
        }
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
    ] {
        let initial = first.power.get(key);
        let changed = selected.iter().any(|s| s.power.get(key) != initial);
        let _ = writeln!(
            out,
            "counted configuration {key}={initial:?}; changed={changed}"
        );
    }
    let battery = first
        .value("energy_now_mwh")
        .and_then(|a| a.checked_sub(last.value("energy_now_mwh")?))
        .map(|e| e as f64 * 3.6 / secs);
    let pkg = delta("pkg_energy_uj").map(|e| e as f64 / dt as f64);
    let _ = writeln!(
        out,
        "measured battery gauge W: {battery:?}; measured package RAPL W: {pkg:?}"
    );
    let _ = writeln!(
        out,
        "derived rest of platform W: {:?}",
        battery.zip(pkg).map(|(b, p)| b - p)
    );
    let _ = writeln!(
        out,
        "counted interrupts/s: {:?} (wakeups unavailable; interrupts are a proxy)",
        delta("cpu_irqs").map(|n| n as f64 / secs)
    );
    if let Some(ms) = delta("all_idle_ms") {
        let _ = writeln!(
            out,
            "counted all-core idle fraction={:.6}; spells/s={:?}",
            ms as f64 / (secs * 1000.0),
            delta("all_idle_spells").map(|n| n as f64 / secs)
        );
    }
    let mut switches = BTreeMap::new();
    for pair in selected.windows(2) {
        for (id, n) in &pair[1].switches {
            if let Some(d) = pair[0].switches.get(id).and_then(|old| n.checked_sub(*old)) {
                *switches.entry(id.clone()).or_insert(0u64) += d;
            }
        }
    }
    for ((pid, name), n) in switches {
        let _ = writeln!(
            out,
            "counted pid={pid} {name} switch-ins/s={:.3} (includes preemption; not sleep wakes)",
            n as f64 / secs
        );
    }
    out.push_str(&crate::simulator::disk_report(
        samples,
        first.time_us,
        last.time_us,
    )?);
    let mut totals = BTreeMap::new();
    let cores = first.value("online_cpus").ok_or("missing online_cpus")?;
    let halted = delta("halted_ms").ok_or("missing halted_ms")?;
    let busy_ticks = ((secs * cores as f64 - halted as f64 / 1000.0).max(0.0) * hz as f64) as u64;
    for pair in selected.windows(2) {
        for (id, ticks) in &pair[1].processes {
            if let Some(old) = pair[0].processes.get(id)
                && let Some(d) = ticks.checked_sub(*old)
            {
                *totals.entry(id.clone()).or_insert(0u64) += d;
            }
        }
    }
    let mut totals: Vec<_> = totals.into_iter().collect();
    totals.sort_by_key(|a| core::cmp::Reverse(a.1));
    let attributed: u64 = totals.iter().map(|(_, t)| *t).sum();
    for ((pid, name), ticks) in totals {
        let _ = writeln!(
            out,
            "counted pid={pid} {name} ticks={ticks}; attributed one-core CPU={:.3}% busy-share={:.3}%",
            ticks as f64 * 100.0 / (hz as f64 * secs),
            ticks as f64 * 100.0 / busy_ticks.max(1) as f64
        );
    }
    let _ = writeln!(
        out,
        "derived total busy ticks from counted halted time={busy_ticks}; derived unattributed busy ticks={} (signed: sampling skew may be negative)",
        i128::from(busy_ticks) - i128::from(attributed)
    );
    out.push_str("attributed process power: unavailable; unattributed battery power: 100%; unattributed wakeups: 100%\nPID reuse with unchanged name is undetectable; newborn/exited processes without paired counters remain unattributed.\n");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(t: u64, energy: u64, pkg: u64, ticks: u64) -> Sample {
        let mut power = BTreeMap::new();
        for (k, v) in [
            ("ac", 0),
            ("valid", 1),
            ("online_cpus", 2),
            ("energy_now_mwh", energy),
            ("pkg_energy_uj", pkg),
            ("halted_ms", t / 1000),
            ("cpu_irqs", t / 1000),
        ] {
            power.insert(k.to_string(), v.to_string());
        }
        Sample {
            time_us: t,
            power,
            processes: [((1, "herd".to_string()), ticks)].into(),
            busy_ticks: 0,
            switches: BTreeMap::new(),
            disk: BTreeMap::new(),
            requests: Vec::new(),
            invalid_disk_rows: 0,
        }
    }
    #[test]
    fn units_and_resets() {
        let trace = [
            sample(0, 1000, 0, 0),
            sample(10_000_000, 990, 20_000_000, 100),
        ];
        let out = report(&trace, 0, u64::MAX, 100).unwrap();
        assert!(out.contains("Some(3.6)"));
        assert!(out.contains("Some(2.0)"));
        assert!(out.contains("one-core CPU=10.000%"));
        assert!(out.contains("unattributed busy ticks=900"));
        let reset = [sample(0, 1000, 100, 0), sample(10_000_000, 990, 0, 100)];
        assert_eq!(report(&reset, 0, u64::MAX, 100), Err("counter reset"));
        assert!(report(&trace, 0, 1, 100).is_err());
    }
    #[test]
    fn torn_and_missing() {
        assert!(parse("sample 0 t_us=1\n[power]\n").unwrap().is_empty());
        assert!(parse("sample 0 t_us=1\nend\n").is_err());
        assert!(report(&[], 0, u64::MAX, 100).is_err());
    }
    #[test]
    fn malformed_auxiliary_rows_do_not_destroy_energy_samples() {
        let data = "sample 0 t_us=1\n[stat]\ncpu 0 0 0 1\n[disktrace]\n8740096 65536\n1 1 6 W invalid 4096\n2 2 6 W 123 4096\nend\n";
        let samples = parse(data).unwrap();
        assert_eq!(samples[0].invalid_disk_rows, 2);
        assert_eq!(samples[0].requests.len(), 1);
    }
    #[test]
    fn torn_invalid_fields_are_not_validated_until_complete() {
        assert!(
            parse("sample 0 t_us=bad\n[procs]\ngarbage\n")
                .unwrap()
                .is_empty()
        );
        assert!(parse("sample 0 t_us=bad\nend\n").is_err());
        let samples =
            parse("sample 0 t_us=bad\n[procs]\ngarbage\nsample 1 t_us=2\n[stat]\ncpu 0 0 0 1\nend")
                .unwrap();
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].time_us, 2);
    }
    #[test]
    fn old_and_new_process_rows_with_spaces() {
        let data = "sample 0 t_us=1\n[stat]\ncpu 0 0 0 1\n[procs]\n1 herd 10 30\n2 worker loop 20\n3 cargo 4 -\nend\n";
        let samples = parse(data).unwrap();
        let s = &samples[0];
        assert_eq!(s.switches.get(&(1, "herd".to_string())), Some(&30));
        assert_eq!(s.processes.get(&(2, "worker loop".to_string())), Some(&20));
        assert!(!s.switches.contains_key(&(3, "cargo".to_string())));
    }
}
