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
    period_ms: u64,
    /// Brightness while nobody is idle: what a keystroke restores to.
    base_pct: u8,
}

/// `key=value` argv, akuma command-line style (`ecram=0x…`, `idlesleep=<n>`).
fn apply_arg(cfg: &mut Config, a: &str) -> Result<(), String> {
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

fn snapshot() -> Result<(u64, u8), String> {
    let fd = open(DEV_POWER, open_flags::O_RDONLY);
    if fd < 0 {
        return Err(format!("open {DEV_POWER}: {fd}"));
    }
    let mut buf = [0; 80];
    let n = read_fd(fd, &mut buf);
    close(fd);
    if n <= 0 {
        return Err(format!("read {DEV_POWER}: {n}"));
    }
    let text = core::str::from_utf8(&buf[..n as usize]).map_err(|_| String::from("invalid power snapshot"))?;
    let idle = fact(text, "idle_ms").and_then(|v| v.parse().ok())
        .ok_or_else(|| String::from("missing or invalid idle_ms"))?;
    let dim = fact(text, "dim").and_then(parse_pct)
        .ok_or_else(|| String::from("missing or invalid dim"))?;
    Ok((idle, dim))
}

fn set_dim(target: u8) -> Result<(), String> {
    let line = format!("dim={target}\n");
    let fd = open(DEV_POWER, open_flags::O_WRONLY);
    if fd < 0 {
        return Err(format!("open {DEV_POWER}: {fd}"));
    }
    let n = write_fd(fd, line.as_bytes());
    close(fd);
    if n != line.len() as isize {
        return Err(format!("write {DEV_POWER}: {n} (expected {})", line.len()));
    }
    Ok(())
}

fn config() -> Result<Config, String> {
    let args: Vec<&str> = (1..libakuma::argc()).filter_map(libakuma::arg).collect();
    let stages: Vec<&str> = args.iter().filter_map(|a| a.strip_prefix("stage=")).collect();
    let mut cfg = Config { stages: DEFAULT_STAGES.to_vec(), period_ms: 1000, base_pct: RESTORE_PCT };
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
    Ok(cfg)
}

#[unsafe(no_mangle)]
pub extern "C" fn main() {
    let cfg = config().unwrap_or_else(|e| {
        print(&format!("[powersaved] {e}\n"));
        libakuma::exit(2);
    });
    print(&format!("[powersaved] rev {} watching idle\n", libakuma::GIT_REV));
    let mut last_error = None;
    loop {
        let result = snapshot().and_then(|(idle_ms, current)| {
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
