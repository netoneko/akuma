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
//! [disk]
//! <the counters of /proc/diskstat, without its trace>
//! [disktrace]
//! <the trace lines of /proc/diskstat not logged by an earlier sample>
//! [procs]
//! <pid> <comm> <utime_jiffies> <switch_ins>
//! end
//! ```
//!
//! `[disk]`/`[disktrace]` appear where the kernel has `/proc/diskstat`; a trace
//! line is `seq t_us pid op offset_kib bytes`, and a jump in `seq` between
//! samples means the ring overflowed between them. `switch_ins` is `-` where
//! the kernel does not count it.
//!
//! With `flush_ms=` larger than `period_ms=`, samples are kept in memory and
//! appended to the file together, so the recorder itself wakes the disk once a
//! flush rather than once a sample; each sample still carries its own time.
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

/// Split a `/proc/diskstat` text into its counters (everything before the
/// `trace` line) and the trace lines whose sequence number is above
/// `last_seq`; returns those and the highest sequence number seen (or
/// `last_seq` when none is newer).
#[must_use]
pub fn split_diskstat(text: &str, last_seq: u64) -> (&str, impl Iterator<Item = &str>, u64) {
    let (counters, trace) = match text.find("\ntrace\n") {
        Some(i) => (&text[..=i], &text[i + "\ntrace\n".len()..]),
        None => (text, ""),
    };
    let seq_of = |l: &str| l.split(' ').next().and_then(|s| s.parse::<u64>().ok());
    let max = trace.lines().filter_map(seq_of).fold(last_seq, u64::max);
    let fresh = trace.lines().filter(move |l| seq_of(l).is_some_and(|s| s > last_seq));
    (counters, fresh, max)
}

/// `switch_ins:` from a `/proc/<pid>/status` text.
#[must_use]
pub fn status_switch_ins(text: &str) -> Option<u64> {
    text.lines().find_map(|l| l.strip_prefix("switch_ins:")).and_then(|v| v.trim().parse().ok())
}

/// `period_ms=<n>`, `100..=3_600_000`; anything else is a refusal.
#[must_use]
pub fn parse_period(v: &str) -> Option<u64> {
    v.parse::<u64>().ok().filter(|ms| (100..=3_600_000).contains(ms))
}

#[cfg(test)]
mod tests {
    use super::{keep_stat_line, parse_period, parse_stat, split_diskstat, status_switch_ins};

    #[test]
    fn diskstat_split_and_dedup() {
        let t = "reads=3\nwrites=1\ntrace\n4 100 1 R 8 4096\n5 200 42 W 16 4096\n";
        let (c, fresh, max) = split_diskstat(t, 0);
        assert_eq!(c, "reads=3\nwrites=1\n");
        assert_eq!(fresh.collect::<Vec<_>>(), ["4 100 1 R 8 4096", "5 200 42 W 16 4096"]);
        assert_eq!(max, 5);
        let (_, fresh, max) = split_diskstat(t, 4);
        assert_eq!(fresh.collect::<Vec<_>>(), ["5 200 42 W 16 4096"]);
        assert_eq!(max, 5);
        let (_, fresh, max) = split_diskstat(t, 9);
        assert_eq!(fresh.count(), 0);
        assert_eq!(max, 9);
        let (c, fresh, _) = split_diskstat("reads=0\n", 0);
        assert_eq!((c, fresh.count()), ("reads=0\n", 0));
    }

    #[test]
    fn switch_ins_from_status() {
        assert_eq!(status_switch_ins("Name:\therd\nswitch_ins:\t1234\nExitCode:\t0\n"), Some(1234));
        assert_eq!(status_switch_ins("Name:\therd\n"), None);
    }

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
