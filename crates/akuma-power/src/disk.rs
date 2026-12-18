//! Disk activity, as the power experiment needs it: how often the SSD is
//! asked to do anything, and how long it is left alone between requests.
//!
//! An SSD saves power only in the gaps: its autonomous idle states (NVMe APST)
//! are entered after the controller has been idle for some milliseconds, and
//! every request wakes it. So the measure here is not throughput but the
//! **gap** before each request, in a histogram whose bucket edges bracket the
//! idle timeouts worth trying, plus a ring of the last requests with the
//! process that issued them, for a simulator to replay.
//!
//! Counted at the kernel's block-device boundary (one entry per request the
//! filesystem makes), not per NVMe command: a request split into several
//! commands is one wake.

use core::fmt::Write;
use core::sync::atomic::{AtomicU64, Ordering};

/// What a request asked the device to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Op {
    Read = 0,
    Write = 1,
    Flush = 2,
}

impl Op {
    const fn letter(self) -> char {
        match self {
            Self::Read => 'R',
            Self::Write => 'W',
            Self::Flush => 'F',
        }
    }
}

/// Upper edges (exclusive) of the gap buckets, milliseconds; one more bucket
/// holds everything at or past the last edge.
pub const GAP_EDGES_MS: [u64; 6] = [10, 100, 1_000, 5_000, 30_000, 120_000];
/// Number of gap buckets.
pub const GAP_BUCKETS: usize = GAP_EDGES_MS.len() + 1;

/// The bucket a gap of `gap_us` falls in.
#[must_use]
pub fn gap_bucket(gap_us: u64) -> usize {
    let ms = gap_us / 1000;
    GAP_EDGES_MS.iter().position(|&e| ms < e).unwrap_or(GAP_EDGES_MS.len())
}

/// Cumulative counters, updated lock-free from any core.
pub struct Stats {
    ops: [AtomicU64; 3],
    bytes: [AtomicU64; 2],
    gaps: [AtomicU64; GAP_BUCKETS],
    /// Microseconds of uptime at the last request; `u64::MAX` = none yet.
    last_us: AtomicU64,
}

/// A copy of [`Stats`] for rendering.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Snapshot {
    pub reads: u64,
    pub writes: u64,
    pub flushes: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub gaps: [u64; GAP_BUCKETS],
    /// Microseconds since the last request at the time of the snapshot.
    pub idle_us: Option<u64>,
}

impl Default for Stats {
    fn default() -> Self {
        Self::new()
    }
}

impl Stats {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            ops: [const { AtomicU64::new(0) }; 3],
            bytes: [const { AtomicU64::new(0) }; 2],
            gaps: [const { AtomicU64::new(0) }; GAP_BUCKETS],
            last_us: AtomicU64::new(u64::MAX),
        }
    }

    /// Count one request of `bytes` at `now_us`, and the gap since the one before.
    /// Returns that gap (`None` for the first request).
    pub fn note(&self, op: Op, bytes: u64, now_us: u64) -> Option<u64> {
        self.ops[op as usize].fetch_add(1, Ordering::Relaxed);
        if let Op::Read | Op::Write = op {
            self.bytes[op as usize].fetch_add(bytes, Ordering::Relaxed);
        }
        let last = self.last_us.swap(now_us, Ordering::Relaxed);
        if last == u64::MAX {
            return None;
        }
        let gap = now_us.saturating_sub(last);
        self.gaps[gap_bucket(gap)].fetch_add(1, Ordering::Relaxed);
        Some(gap)
    }

    #[must_use]
    pub fn snapshot(&self, now_us: u64) -> Snapshot {
        let last = self.last_us.load(Ordering::Relaxed);
        let mut gaps = [0u64; GAP_BUCKETS];
        for (g, a) in gaps.iter_mut().zip(&self.gaps) {
            *g = a.load(Ordering::Relaxed);
        }
        Snapshot {
            reads: self.ops[0].load(Ordering::Relaxed),
            writes: self.ops[1].load(Ordering::Relaxed),
            flushes: self.ops[2].load(Ordering::Relaxed),
            read_bytes: self.bytes[0].load(Ordering::Relaxed),
            write_bytes: self.bytes[1].load(Ordering::Relaxed),
            gaps,
            idle_us: (last != u64::MAX).then(|| now_us.saturating_sub(last)),
        }
    }
}

/// One traced request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Monotonic sequence number, from 1; a reader that sees a jump lost entries.
    pub seq: u64,
    pub t_us: u64,
    pub pid: u32,
    pub op: Op,
    /// Byte offset into the device window, in KiB.
    pub offset_kib: u64,
    pub bytes: u32,
}

/// Entries the ring keeps.
pub const TRACE_LEN: usize = 256;

/// The last [`TRACE_LEN`] requests. Not synchronised: the kernel holds it in a lock.
pub struct Trace {
    entries: [Option<Entry>; TRACE_LEN],
    next_seq: u64,
}

impl Default for Trace {
    fn default() -> Self {
        Self::new()
    }
}

impl Trace {
    #[must_use]
    pub const fn new() -> Self {
        Self { entries: [None; TRACE_LEN], next_seq: 1 }
    }

    pub fn push(&mut self, t_us: u64, pid: u32, op: Op, offset: u64, bytes: u32) {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.entries[(seq as usize) % TRACE_LEN] =
            Some(Entry { seq, t_us, pid, op, offset_kib: offset / 1024, bytes });
    }

    /// The retained entries, oldest first.
    pub fn iter(&self) -> impl Iterator<Item = &Entry> {
        let next = self.next_seq as usize;
        (0..TRACE_LEN).filter_map(move |k| self.entries[(next + k) % TRACE_LEN].as_ref())
    }
}

struct Buf<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl Write for Buf<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let n = s.len().min(self.buf.len() - self.pos);
        self.buf[self.pos..self.pos + n].copy_from_slice(&s.as_bytes()[..n]);
        self.pos += n;
        if n < s.len() { Err(core::fmt::Error) } else { Ok(()) }
    }
}

/// The block cache's own counters, where the filesystem keeps one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cache {
    pub hits: u64,
    pub misses: u64,
    pub slots_used: usize,
    pub slots_cap: usize,
}

/// The drive's power setup as the kernel last left it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Power<'a> {
    pub states: &'a [PowerState],
    pub apst_supported: bool,
    /// APST idle timeout in ms, and the state it ends in; `None` = off.
    pub apst: Option<(u32, u8)>,
}

/// One power state, in the units `/proc/diskstat` prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct PowerState {
    pub max_mw: u32,
    pub idle_mw: Option<u32>,
    pub non_operational: bool,
    pub entry_us: u32,
    pub exit_us: u32,
}

/// The longest trace line: six numbers of at most 20 digits, a letter and separators.
pub const TRACE_LINE_MAX: usize = 5 * 20 + 1 + 10 + 6;

/// Render `/proc/diskstat`.
///
/// The counters as `key=value` lines, then `trace` and one
/// line per traced request (`seq t_us pid op offset_kib bytes`). Returns the
/// bytes written; a short buffer truncates the trace, never the counters
/// (they come first).
pub fn render(out: &mut [u8], s: &Snapshot, cache: Option<Cache>, power: Option<Power<'_>>, trace: &Trace) -> usize {
    let mut w = Buf { buf: out, pos: 0 };
    let _ = writeln!(w, "reads={}", s.reads);
    let _ = writeln!(w, "writes={}", s.writes);
    let _ = writeln!(w, "flushes={}", s.flushes);
    let _ = writeln!(w, "read_kib={}", s.read_bytes / 1024);
    let _ = writeln!(w, "write_kib={}", s.write_bytes / 1024);
    let _ = write!(w, "gap_edges_ms=");
    for (i, e) in GAP_EDGES_MS.iter().enumerate() {
        let _ = write!(w, "{}{e}", if i == 0 { "" } else { "," });
    }
    let _ = write!(w, "\ngaps=");
    for (i, g) in s.gaps.iter().enumerate() {
        let _ = write!(w, "{}{g}", if i == 0 { "" } else { "," });
    }
    let _ = writeln!(w);
    if let Some(idle) = s.idle_us {
        let _ = writeln!(w, "idle_ms={}", idle / 1000);
    }
    if let Some(c) = cache {
        let _ = writeln!(w, "cache_hits={}", c.hits);
        let _ = writeln!(w, "cache_misses={}", c.misses);
        let _ = writeln!(w, "cache_slots={}/{}", c.slots_used, c.slots_cap);
    }
    if let Some(p) = power {
        let _ = writeln!(w, "apst_supported={}", u8::from(p.apst_supported));
        match p.apst {
            Some((ms, target)) => {
                let _ = writeln!(w, "apst_ms={ms}");
                let _ = writeln!(w, "apst_state={target}");
            }
            None => {
                let _ = writeln!(w, "apst_ms=0");
            }
        }
        for (i, ps) in p.states.iter().enumerate() {
            let _ = write!(w, "ps{i}=max_mw:{}", ps.max_mw);
            if let Some(idle) = ps.idle_mw {
                let _ = write!(w, ",idle_mw:{idle}");
            }
            let _ = writeln!(
                w,
                ",{},entry_us:{},exit_us:{}",
                if ps.non_operational { "nonop" } else { "op" },
                ps.entry_us,
                ps.exit_us
            );
        }
    }
    let _ = writeln!(w, "trace");
    // Newest entries win: skip the oldest ones a short buffer cannot hold
    // (a line is at most `TRACE_LINE_MAX` bytes), and never leave half a line.
    let fit = (w.buf.len() - w.pos) / TRACE_LINE_MAX;
    let skip = trace.iter().count().saturating_sub(fit);
    for e in trace.iter().skip(skip) {
        let start = w.pos;
        if writeln!(w, "{} {} {} {} {} {}", e.seq, e.t_us, e.pid, e.op.letter(), e.offset_kib, e.bytes).is_err() {
            w.pos = start;
            break;
        }
    }
    w.pos
}
