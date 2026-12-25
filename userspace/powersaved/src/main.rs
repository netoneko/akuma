//! Apply the configured idle dim staircase using /dev/power snapshots.
#![cfg_attr(not(test), no_std)]
#![cfg_attr(not(test), no_main)]
#![cfg_attr(test, allow(dead_code))]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use powersaved::{DEFAULT_STAGES, RESTORE_PCT, Stage, fact, parse_ms, parse_pct, parse_stages, step};

use libakuma::{close, open, open_flags, print, read_fd, sleep_ms, write_fd};

const DEV_POWER: &str = "/dev/power";

/// The daemon's configuration, from argv over the shipped defaults.
struct Config {
    stages: Vec<Stage>,
    trial: bool,
    /// `policy=max`: every knob at its fastest, held (`policy::max_writes`).
    max: bool,
    /// `policy=auto`: `max` on the charger, `trial` on battery (`policy::auto_mode`).
    auto: bool,
    period_ms: u64,
    /// Brightness while nobody is idle: what a keystroke restores to.
    base_pct: u8,
}

/// `key=value` argv, akuma command-line style (`ecram=0x…`, `idlesleep=<n>`).
fn apply_arg(cfg: &mut Config, a: &str) -> Result<(), String> {
    if a == "policy=trial" { cfg.trial = true; return Ok(()); }
    if a == "policy=max" { cfg.max = true; return Ok(()); }
    if a == "policy=auto" { cfg.auto = true; return Ok(()); }
    if let Some(v) = a.strip_prefix("after_ms=") {
        let ms = parse_ms(v).filter(|ms| *ms < DEFAULT_STAGES[1].after_ms)
            .ok_or_else(|| format!("bad after_ms: {a}"))?;
        cfg.stages[0].after_ms = ms;
        return Ok(());
    }
    if let Some(v) = a.strip_prefix("base_pct=") {
        cfg.base_pct = parse_pct(v).ok_or_else(|| format!("bad base_pct (1..=100): {a}"))?;
        return Ok(());
    }
    if let Some(v) = a.strip_prefix("period_ms=") {
        cfg.period_ms = parse_ms(v).ok_or_else(|| format!("bad period_ms: {a}"))?;
        return Ok(());
    }
    Err(format!("unknown argument: {a}"))
}

fn snapshot() -> Result<String, String> {
    let fd = open("/proc/power", open_flags::O_RDONLY);
    if fd < 0 {
        return Err(format!("open {DEV_POWER}: {fd}"));
    }
    let mut buf = [0; 2048];
    let n = read_fd(fd, &mut buf);
    close(fd);
    if n <= 0 {
        return Err(format!("read {DEV_POWER}: {n}"));
    }
    let text = core::str::from_utf8(&buf[..n as usize]).map_err(|_| String::from("invalid power snapshot"))?;
    Ok(String::from(text))
}

fn set_dim(target: u8) -> Result<(), String> {
    write_control(&format!("dim={target}\n"))
}

fn write_control(line: &str) -> Result<(), String> {
    let fd = open(DEV_POWER, open_flags::O_WRONLY);
    if fd < 0 {
        return Err(format!("open {DEV_POWER}: {fd}"));
    }
    let n = write_fd(fd, line.as_bytes());
    close(fd);
    if n != line.len().cast_signed() {
        return Err(format!("write {DEV_POWER}: {n} (expected {})", line.len()));
    }
    Ok(())
}

fn config() -> Result<Config, String> {
    let args: Vec<&str> = (1..libakuma::argc()).filter_map(libakuma::arg).collect();
    let stages: Vec<&str> = args.iter().filter_map(|a| a.strip_prefix("stage=")).collect();
    let mut cfg = Config { stages: DEFAULT_STAGES.to_vec(), period_ms: 1000, base_pct: RESTORE_PCT, trial: false, max: false, auto: false };
    if !stages.is_empty() {
        if args.iter().any(|a| a.starts_with("after_ms=")) {
            return Err(String::from("after_ms cannot be combined with custom stages"));
        }
        let mut buf = [Stage { after_ms: 0, pct: 0 }; 8];
        let n = parse_stages(&stages, &mut buf)
            .ok_or_else(|| format!("invalid stage list: {stages:?} (up to eight descending levels at distinct times)"))?;
        cfg.stages = buf[..n].to_vec();
    }
    for a in args.into_iter().filter(|a| !a.starts_with("stage=")) {
        apply_arg(&mut cfg, a)?;
    }
    // `policy=trial` holds the panel at 100 % of the user's level unless `stage=` asks for a
    // staircase: the power experiment measured at one luminance, everyday use dims.
    if u8::from(cfg.trial) + u8::from(cfg.max) + u8::from(cfg.auto) > 1 {
        return Err(String::from("policy=trial, policy=max and policy=auto are exclusive"));
    }
    if cfg.trial || cfg.max || cfg.auto {
        if stages.is_empty() { cfg.stages.clear(); }
        cfg.base_pct = 100;
        cfg.period_ms = cfg.period_ms.min(100);
    }
    Ok(cfg)
}

#[unsafe(no_mangle)]
pub extern "C" fn main() {
    let cfg = config().unwrap_or_else(|e| {
        print(&format!("[powersaved] {e}\n"));
        libakuma::exit(2);
    });
    print(&format!("[powersaved] rev {} watching idle{}\n", libakuma::GIT_REV, if cfg.max { " (policy=max)" } else if cfg.auto { " (policy=auto)" } else { "" }));
    let mut last_error = None;
    let mut previous = None;
    let mut fabric = powersaved::policy::Fabric::default();
    let mut fans = powersaved::policy::FanGuard::default();
    // Pipe 0's sticky underflow flag (`dcn_underflow=`), last lap: logged once when it rises,
    // with the clocks it rose under, so a display that blinks under stutter shows in the log.
    let mut underflow = false;
    // `policy=auto`'s mode last lap, to log each switch once.
    let mut last_mode = None;
    loop {
        let result = snapshot().and_then(|text| {
            let value = |key| fact(&text,key).and_then(|v| v.parse::<u64>().ok());
            let idle_ms = value("idle_ms").ok_or_else(|| String::from("missing idle_ms"))?;
            let current = value("dim").ok_or_else(|| String::from("missing dim"))? as u8;
            let uf = fact(&text,"dcn_underflow")==Some("1");
            if uf && !underflow {
                let f = |key| fact(&text,key).unwrap_or("-");
                print(&format!("[powersaved] display underflow: stutter={} fclk_max={} dcfclk_min={}\n",
                    f("stutter"),f("fclk_max"),f("dcfclk_min")));
            }
            underflow = uf;
            use powersaved::policy::Mode;
            let mode = if cfg.auto {
                Some(powersaved::policy::auto_mode(&text))
            } else if cfg.max {
                Some(Mode::Max)
            } else if cfg.trial {
                Some(Mode::Trial)
            } else {
                None
            };
            if cfg.auto && mode != last_mode {
                print(&format!("[powersaved] ac={}: policy {}\n", fact(&text, "ac").unwrap_or("?"),
                    if mode == Some(Mode::Max) { "max" } else { "trial" }));
                last_mode = mode;
            }
            if cfg.auto && mode == Some(Mode::Trial) && fact(&text, "cppc").is_some()
                && let Some(epp) = powersaved::policy::battery_epp(&text) {
                write_control(&format!("epp={epp}\n"))?;
            }
            if mode == Some(Mode::Max) {
                let mut failed = Ok(());
                powersaved::policy::max_writes(&text, |key, target| {
                    if failed.is_ok() { failed = write_control(&format!("{key}={target}\n")); }
                });
                failed?;
            }
            if mode == Some(Mode::Trial) {
                let now = libakuma::uptime();
                let halted = value("halted_ms").ok_or_else(|| String::from("missing halted_ms"))?;
                let cores = value("online_cpus").filter(|n| *n>0).ok_or_else(|| String::from("missing online_cpus"))?;
                let busy = previous.and_then(|(t,h)| now.checked_sub(t).filter(|dt| *dt>0).zip(halted.checked_sub(h)))
                    .map_or(1.0, |(dt,dh)| (1.0-dh as f64*1000.0/(dt as f64*cores as f64)).clamp(0.0,1.0));
                previous = Some((now,halted));
                let knobs = powersaved::policy::choose(idle_ms,value("percent").unwrap_or(100),busy);
                for (key,target) in [("deadline_bsp",knobs.deadline_bsp),("idlesleep",knobs.idlesleep),("netpark_ms",knobs.netpark_ms),("pumppark_ms",knobs.pumppark_ms)] {
                    if value(key)!=Some(target) { write_control(&format!("{key}={target}\n"))?; }
                }
                // The fabric clock ceiling, where the kernel has a GPU power driver (`fclk_max=`
                // present: a number, or `boot` before the first write, which counts as open).
                if let Some(cur) = fact(&text,"fclk_max") {
                    let cur = cur.parse::<u64>().ok();
                    let dram = fact(&text,"smu_metrics").and_then(powersaved::policy::dram_mbs);
                    let target = fabric.step(cur,busy,dram);
                    if cur!=Some(target) { write_control(&format!("fclk_max={target}\n"))?; }
                    // Sample DRAM traffic for the next lap while the ceiling is open (one SMU
                    // message; the copy lands in /proc/power's `smu_metrics=`).
                    if target > powersaved::policy::FCLK_IDLE { write_control("smu_metrics=1\n")?; }
                }
            }
            // Fans: full from 87 C until under 75 C and 20 s past the last hot lap, on every policy. The reading is last lap's
            // (`smu_metrics=1` refreshes `smu_thermal=`); only where the EC can set the fans
            // (`fans_rpm=` shows once a `fans=1` has answered) and the GPU power driver is up.
            if fact(&text, "fclk_max").is_some() {
                if fact(&text, "fans_rpm").is_some()
                    && let Some(rpm) = fans.step(libakuma::uptime() / 1000, fact(&text, "smu_thermal").and_then(powersaved::policy::core_max_c)) {
                    write_control(&format!("fan_rpm={rpm}\n"))?;
                    print(&format!("[powersaved] core {}: fan_rpm={rpm}\n", fact(&text, "smu_thermal").and_then(powersaved::policy::core_max_c).unwrap_or(0.0)));
                }
                // Both refresh /proc/power for the next lap; a kernel without the fan mailbox
                // refuses `fans=1`, which is not an error here.
                write_control("smu_metrics=1\n")?;
                let _ = write_control("fans=1\n");
            }
            if let Some(target) = step(current, idle_ms, &cfg.stages, cfg.base_pct) {
                set_dim(target)?;
                print(&format!("[powersaved] idle_ms={idle_ms} dim {current} -> {target}\n"));
            }
            Ok(())
        });
        match result {
            Ok(()) => {
                if last_error.take().is_some() {
                    print("[powersaved] power control recovered\n");
                }
            }
            Err(error) => {
                if last_error.as_ref() != Some(&error) {
                    print(&format!("[powersaved] {error}\n"));
                    last_error = Some(error);
                }
            }
        }
        sleep_ms(cfg.period_ms);
    }
}
