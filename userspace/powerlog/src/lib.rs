//! `powerlog`'s pure half: the record format and the `/proc/<pid>/stat` decode.
//!
//! A run file is a sequence of samples. Each sample starts with a header line
//! and ends with an `end` line, so a reader can drop a sample torn by a crash
//! or a reboot:
//!
//! ```text
//! sample 12 t_us=60012345 unix=1766012345
//! [power]
//! <the whole of /proc/power>
//! [stat]
//! <the cpu/cpuN/intr lines of /proc/stat>
//! [procs]
//! <pid> <comm> <utime_jiffies>
//! end
//! ```
//!
//! Every number is cumulative since boot (energy, halted time, interrupts, CPU
//! time), so an analysis takes differences between samples and a lost sample
//! costs resolution, never a total.
#![cfg_attr(not(test), no_std)]

/// `pid`, `comm` and `utime` (field 14, jiffies) from one `/proc/<pid>/stat`
/// line. `comm` is everything between the first `(` and the **last** `)`: a
/// program may put spaces and parentheses in its name.
#[must_use]
pub fn parse_stat(line: &str) -> Option<(u32, &str, u64)> {
    let open = line.find('(')?;
    let close = line.rfind(')')?;
    if close < open {
        return None;
    }
    let pid = line[..open].trim().parse().ok()?;
    let comm = &line[open + 1..close];
    // After `) `: field 3 (state) is the first; utime is field 14, i.e. index 11.
    let utime = line[close + 1..].split_ascii_whitespace().nth(11)?.parse().ok()?;
    Some((pid, comm, utime))
}

/// The `/proc/stat` lines a sample keeps: the per-CPU lines and `intr`.
#[must_use]
pub fn keep_stat_line(line: &str) -> bool {
    line.starts_with("cpu") || line.starts_with("intr ") || line.starts_with("ctxt ")
}

/// `period_ms=<n>`, `100..=3_600_000`; anything else is a refusal.
#[must_use]
pub fn parse_period(v: &str) -> Option<u64> {
    v.parse::<u64>().ok().filter(|ms| (100..=3_600_000).contains(ms))
}

#[cfg(test)]
mod tests {
    use super::{keep_stat_line, parse_period, parse_stat};

    #[test]
    fn stat_line() {
        let l = "1203 (herdr server) S 1 1203 1203 0 -1 0 0 0 0 0 417 0 0 0 20 0 1 0 0 0 0";
        assert_eq!(parse_stat(l), Some((1203, "herdr server", 417)));
        let l = "7 (a) b) R 1 7 7 0 -1 0 0 0 0 0 9 0 0 0 20 0 1 0 0 0 0";
        assert_eq!(parse_stat(l), Some((7, "a) b", 9)));
        assert_eq!(parse_stat("garbage"), None);
        assert_eq!(parse_stat("5 (x) S 1"), None);
    }

    #[test]
    fn stat_filter_and_period() {
        assert!(keep_stat_line("cpu  1 0 0 2 0 0 0 0 0 0"));
        assert!(keep_stat_line("cpu3 1 0 0 2 0 0 0 0 0 0"));
        assert!(keep_stat_line("intr 12345"));
        assert!(!keep_stat_line("processes 99"));
        assert_eq!(parse_period("5000"), Some(5000));
        assert_eq!(parse_period("99"), None);
        assert_eq!(parse_period("x"), None);
    }
}
