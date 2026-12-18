//! Append a power sample every `period_ms` (default 5000) to
//! `/var/log/powerlog/run-N.log`; see the crate docs for the format.
#![cfg_attr(not(test), no_std)]
#![cfg_attr(not(test), no_main)]
#![cfg_attr(test, allow(dead_code))]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use libakuma::{close, open, open_flags, print, read_dir, read_fd, sleep_ms, write_fd};
use powerlog::{keep_stat_line, parse_period, parse_stat, split_diskstat, status_switch_ins};

const DIR: &str = "/var/log/powerlog";

/// The whole of a small file, or `None`.
fn slurp(path: &str, cap: usize) -> Option<String> {
    let fd = open(path, open_flags::O_RDONLY);
    if fd < 0 {
        return None;
    }
    let mut buf = Vec::with_capacity(cap);
    buf.resize(cap, 0u8);
    let mut len = 0;
    while len < buf.len() {
        let n = read_fd(fd, &mut buf[len..]);
        if n <= 0 {
            break;
        }
        len += n as usize;
    }
    close(fd);
    buf.truncate(len);
    String::from_utf8(buf).ok()
}

fn write_all(path: &str, flags: u32, data: &[u8]) -> bool {
    let fd = open(path, flags);
    if fd < 0 {
        return false;
    }
    let n = write_fd(fd, data);
    close(fd);
    n == data.len() as isize
}

/// The next run number, kept in `DIR/count` like klogd's boot counter.
fn next_run() -> u64 {
    let n = slurp(&format!("{DIR}/count"), 32)
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0)
        + 1;
    let _ = write_all(
        &format!("{DIR}/count"),
        open_flags::O_WRONLY | open_flags::O_CREAT | open_flags::O_TRUNC,
        format!("{n}\n").as_bytes(),
    );
    n
}

/// Append one sample to `out`. `trace_seq` is the last disk-trace sequence
/// number already logged; updated.
fn sample(seq: u64, out: &mut String, trace_seq: &mut u64) {
    let _ = writeln!(out, "sample {seq} t_us={} unix={}", libakuma::uptime(), libakuma::time() / 1_000_000);
    out.push_str("[power]\n");
    if let Some(p) = slurp("/proc/power", 4096) {
        out.push_str(&p);
    }
    out.push_str("[stat]\n");
    if let Some(s) = slurp("/proc/stat", 4096) {
        for l in s.lines().filter(|l| keep_stat_line(l)) {
            out.push_str(l);
            out.push('\n');
        }
    }
    if let Some(d) = slurp("/proc/diskstat", 40 * 1024) {
        let (counters, fresh, max) = split_diskstat(&d, *trace_seq);
        out.push_str("[disk]\n");
        out.push_str(counters);
        out.push_str("[disktrace]\n");
        for l in fresh {
            out.push_str(l);
            out.push('\n');
        }
        *trace_seq = max;
    }
    out.push_str("[procs]\n");
    if let Some(dir) = read_dir("/proc") {
        for e in dir {
            if !e.is_dir || !e.name.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Some(line) = slurp(&format!("/proc/{}/stat", e.name), 512) else { continue };
            if let Some((pid, comm, utime)) = parse_stat(line.trim_end()) {
                let _ = write!(out, "{pid} {} {utime} ", comm.replace(' ', "_"));
                match slurp(&format!("/proc/{}/status", e.name), 1024).as_deref().and_then(status_switch_ins) {
                    Some(n) => {
                        let _ = writeln!(out, "{n}");
                    }
                    None => out.push_str("-\n"),
                }
            }
        }
    }
    out.push_str("end\n");
}

#[unsafe(no_mangle)]
pub extern "C" fn main() {
    let mut period_ms = 5000;
    let mut flush_ms = 0;
    for a in (1..libakuma::argc()).filter_map(libakuma::arg) {
        if let Some(ms) = a.strip_prefix("period_ms=").and_then(parse_period) {
            period_ms = ms;
            continue;
        }
        match a.strip_prefix("flush_ms=").and_then(parse_period) {
            Some(ms) => flush_ms = ms,
            None => {
                print(&format!("[powerlog] unknown or bad argument: {a}\n"));
                libakuma::exit(2);
            }
        }
    }
    if !libakuma::mkdir_p(DIR) {
        print(&format!("[powerlog] cannot create {DIR}\n"));
        libakuma::exit(1);
    }
    let run = next_run();
    let path = format!("{DIR}/run-{run}.log");
    // At least one sample per flush: `flush_ms` below the period is the period.
    let flush_ms = flush_ms.max(period_ms);
    print(&format!(
        "[powerlog] rev {} -> {path} every {period_ms} ms, written every {flush_ms} ms\n",
        libakuma::GIT_REV
    ));
    let mut buf = String::with_capacity(16 * 1024);
    let mut seq = 0u64;
    let mut trace_seq = 0u64;
    let mut since_flush = 0u64;
    loop {
        sample(seq, &mut buf, &mut trace_seq);
        seq += 1;
        since_flush += period_ms;
        if since_flush >= flush_ms {
            if !write_all(&path, open_flags::O_WRONLY | open_flags::O_CREAT | open_flags::O_APPEND, buf.as_bytes()) {
                print(&format!("[powerlog] write {path} failed\n"));
            }
            buf.clear();
            since_flush = 0;
        }
        sleep_ms(period_ms);
    }
}
