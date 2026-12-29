//! The `/proc/<pid>` virtual-file byte formats `ps` and `top` parse, and the
//! **shape** of the `/proc` tree ([`tree`]).
//!
//! The formats are the wire layer: every renderer takes a [`ProcStat`] — five
//! scalars and a string — and writes bytes into a caller's buffer. [`tree`]
//! decides which names exist and what a path resolves to, over a small
//! [`tree::ProcModel`] trait the kernel implements. Neither half has a process
//! table, a lock or a filesystem, and the crate deliberately has no dependency
//! that could name a `Process`.
//!
//! # Why this is a crate
//!
//! It was extracted (2026-09-06) when two kernels served `/proc` and could not
//! share code: amd64 answered a handful of `/proc` paths out of
//! `fd::sys_openat` and could not compile `akuma-vfs-glue`. Both reasons have
//! since lapsed — amd64 mounts the shared `ProcFilesystem` (5b slice 3) — and
//! the crate stayed because it is the part of `/proc` that can be host-tested:
//! a field offset `ps` counts to, and (since 2026-10-16) a tree whose every
//! listed name must resolve, which a simulation walks end to end
//! (docs/archive/AKUMA_PROC_TREE_UNIFICATION.md).
//!
//! # The 44-field line is the whole point
//!
//! `/proc/<pid>/stat` is a single space-separated line and `ps` finds `utime`
//! by counting to field 14. A field added, dropped or misordered does not
//! produce an error anywhere — it produces a `ps` that prints a plausible wrong
//! number, or an empty process list. The AArch64 side already paid for that
//! once: `status` and `cmdline` were both correct and complete, `ps` showed
//! nothing at all, and the reason was that `stat` — the file `ps` actually
//! parses — did not exist. That is a pure-function bug, and
//! [`render_pid_stat`]'s tests cost a millisecond.
//!
//! # What callers still own
//!
//! Whose processes are visible, what a pid means, where `comm` comes from, and
//! every lock taken to read them. A caller maps its own process type onto
//! [`ProcStat`] and passes it in.

#![no_std]
#![forbid(unsafe_code)]

use akuma_primitives::console::FmtBuf;
use core::fmt::Write as _;

/// USER_HZ: the jiffy rate every `/proc` CPU-time field is expressed in.
///
/// 100 Hz on every architecture that matters here, **regardless of the kernel's
/// actual timer tick**. It is an ABI constant — what `sysconf(_SC_CLK_TCK)`
/// reports — not a reflection of how often the kernel actually interrupts, so
/// deriving it from a timer-interval config would be wrong in a way that only
/// shows up as `ps` reporting impossible CPU times.
pub const JIFFY_US: u64 = 10_000;

/// The capability mask a full-root process reports: every capability Linux
/// defines up to `CAP_LAST_CAP`.
///
/// Neither kernel has a capability model — everything runs as root — but the
/// `Cap*` lines still have to be present, because that is where **libcap-ng**
/// reads a process's capabilities from: `capng_get_caps_process` parses
/// `/proc/self/status`, it does not call `capget`. With the lines absent it
/// fails, and `capng_apply` then returns -1 *without setting errno* — which is
/// exactly the `setpriv: activate capabilities: No error information` that
/// killed `redis:alpine`'s entrypoint. Stubbing `capset(2)` did not help,
/// because `capset` was never the call that failed.
pub const CAP_FULL_MASK: &str = "000001ffffffffff";
/// No capabilities — every set of a process that is not uid 0.
pub const CAP_EMPTY_MASK: &str = "0000000000000000";

/// Linux truncates `comm` to 15 bytes plus a NUL (`TASK_COMM_LEN - 1`).
pub const COMM_LEN: usize = 15;

/// A process's run state, as `/proc` spells it.
///
/// Three states rather than Linux's full set because that is what both kernels
/// actually distinguish. A kernel that grows a real stopped/traced state adds
/// an arm here and both `/proc` implementations report it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProcState {
    /// Runnable or on a CPU. `R`.
    Running,
    /// Blocked in an interruptible wait. `S`.
    Sleeping,
    /// Exited, not yet reaped, carrying its exit code. `Z`.
    Zombie(i32),
}

impl ProcState {
    /// The single character `/proc/<pid>/stat` field 3 uses.
    #[must_use]
    pub const fn stat_char(self) -> char {
        match self {
            Self::Running => 'R',
            Self::Sleeping => 'S',
            Self::Zombie(_) => 'Z',
        }
    }

    /// The `State:` line `/proc/<pid>/status` uses — the character *and* the
    /// parenthesised word, which is the form libraries grep for.
    #[must_use]
    pub const fn status_text(self) -> &'static str {
        match self {
            Self::Running => "R (running)",
            Self::Sleeping => "S (sleeping)",
            Self::Zombie(_) => "Z (zombie)",
        }
    }

    /// The exit code, for a zombie.
    #[must_use]
    pub const fn exit_code(self) -> Option<i32> {
        match self {
            Self::Zombie(code) => Some(code),
            _ => None,
        }
    }
}

/// Everything the `/proc` renderers need about one process.
///
/// Five scalars and a borrowed name. A caller builds one from whatever its own
/// process table holds; this crate never sees the table.
#[derive(Clone, Copy, Debug)]
pub struct ProcStat<'a> {
    pub pid: u32,
    pub ppid: u32,
    pub state: ProcState,
    /// The program's name or path. [`comm`] takes the basename and truncates;
    /// callers pass whatever they have and do not pre-trim.
    pub name: &'a str,
    /// Total CPU time in microseconds. Rendered as jiffies in `utime`; this
    /// kernel does not split user from system time, so `stime` reads 0.
    /// For a thread-group leader the caller passes **the whole group's** time,
    /// as Linux's `/proc/<tgid>/stat` does: `top` and `ps` read only the
    /// leader, so a leader's own slot alone hides every busy worker thread.
    pub cpu_time_us: u64,
    /// The thread group's live thread count (`stat` field 20, `status`'s
    /// `Threads:`); at least 1.
    pub num_threads: u32,
    /// The process's credentials (real = effective = saved = fs here), for
    /// `status`'s `Uid:`/`Gid:`/`Groups:` lines and its capability sets: uid 0
    /// holds every capability, any other uid none — what Linux leaves after a
    /// drop from root, and what `capget` answers.
    pub uid: u32,
    pub gid: u32,
    pub groups: &'a [u32],
    /// The core the thread last ran on (`stat` field 39, `processor`); 0 when it never ran.
    pub processor: u32,
    /// Times the scheduler switched this thread in, where the kernel counts
    /// them: each wake from a sleep is one, as is each resume after a
    /// preemption. `status` prints it as `switch_ins:` — not Linux's
    /// `voluntary_ctxt_switches`, which counts only the first kind.
    pub switch_ins: Option<u64>,
    /// Mapped address space and physical pages held, in 4 KiB pages: `statm`'s first two numbers. 0 for a zombie, or
    /// where the kernel cannot say.
    pub size_pages: u64,
    pub resident_pages: u64,
}

impl ProcStat<'_> {
    /// Linux's `comm`: the basename of [`Self::name`], truncated to
    /// [`COMM_LEN`] bytes.
    ///
    /// Truncation is by **bytes on a char boundary**, not by chars: `comm` is a
    /// fixed-width field in the kernel Linux copies this from, and slicing a
    /// `&str` mid-UTF-8 would panic. A name whose 15-byte cut lands inside a
    /// multi-byte character is trimmed to the boundary below it.
    #[must_use]
    pub fn comm(&self) -> &str {
        let base = self.name.rsplit('/').next().unwrap_or(self.name);
        if base.len() <= COMM_LEN {
            return base;
        }
        let mut end = COMM_LEN;
        while end > 0 && !base.is_char_boundary(end) {
            end -= 1;
        }
        &base[..end]
    }

    /// [`Self::cpu_time_us`] in `USER_HZ` jiffies, as `/proc` reports time.
    #[must_use]
    pub const fn utime_jiffies(&self) -> u64 {
        self.cpu_time_us / JIFFY_US
    }
}

/// `/proc/<pid>/stat` — one space-separated line, newline-terminated.
///
/// Returns the bytes written, which is 0 if `buf` was too small to hold any of
/// it and a short count if it filled up mid-line ([`FmtBuf`] truncates rather
/// than failing). Callers wanting the whole line unconditionally should pass at
/// least [`STAT_LINE_MAX`].
///
/// **This is the file `ps` and `top` parse** — not `status`. The fields, in
/// order, are Linux's: `pid comm state ppid pgrp session tty_nr tpgid flags
/// minflt cminflt majflt cmajflt utime stime cutime cstime priority nice
/// num_threads itrealvalue starttime vsize rss rsslim startcode endcode
/// startstack kstkesp kstkeip signal blocked sigignore sigcatch wchan nswap
/// cnswap exit_signal processor rt_priority policy delayacct_blkio_ticks
/// guest_time cguest_time`.
///
/// `vsize` is in bytes and `rss` in pages, as on Linux. Everything neither
/// kernel tracks per-process — scheduling, fault counts, segment addresses —
/// reads as 0 or a neutral placeholder: an honest answer, not a fabricated one.
///
/// `pgrp` and `session` report the pid itself: neither kernel has process
/// groups, so every process is its own leader, which is the same answer their
/// `getpgrp`/`getsid` syscalls give.
pub fn render_pid_stat(p: &ProcStat, buf: &mut [u8]) -> usize {
    let (pid, ppid) = (p.pid, p.ppid);
    let comm = p.comm();
    let state = p.state.stat_char();
    let utime = p.utime_jiffies();
    let processor = p.processor;
    let threads = p.num_threads.max(1);
    let (vsize, rss) = (p.size_pages.saturating_mul(4096), p.resident_pages);
    let mut pos = 0usize;
    let mut w = FmtBuf { buf, pos: &mut pos };
    let _ = writeln!(
        w,
        "{pid} ({comm}) {state} {ppid} {pid} {pid} 0 -1 0 0 0 0 0 {utime} 0 0 0 20 0 {threads} 0 0 {vsize} {rss} 0 0 0 0 0 0 0 0 0 0 0 0 0 0 {processor} 0 0 0 0 0"
    );
    pos
}

/// A buffer size [`render_pid_stat`] can never overflow.
///
/// The fixed text is under 100 bytes; the variable parts are seven `u32`/`u64`
/// decimals and a [`COMM_LEN`]-byte `comm`.
pub const STAT_LINE_MAX: usize = 256;

/// `/proc/<pid>/status` — the human-readable form.
///
/// Returns bytes written. `Uid`/`Gid` repeat one id four times because real,
/// effective, saved and filesystem ids are one value in this kernel. `VmPeak`
/// repeats `VmSize`: no peak is kept.
///
/// One format string for every state. The four arms this replaced on the
/// AArch64 side were identical apart from the state word and the zombie's
/// trailing `ExitCode`, which meant adding a field meant remembering to add it
/// four times.
pub fn render_status(p: &ProcStat, buf: &mut [u8]) -> usize {
    let name = p.comm();
    let state = p.state.status_text();
    let (pid, ppid, uid, gid) = (p.pid, p.ppid, p.uid, p.gid);
    let held = if uid == 0 { CAP_FULL_MASK } else { CAP_EMPTY_MASK };
    let threads = p.num_threads.max(1);
    let mut pos = 0usize;
    let mut w = FmtBuf { buf, pos: &mut pos };
    let _ = write!(
        w,
        "Name:\t{name}\nState:\t{state}\nTgid:\t{pid}\nPid:\t{pid}\nPPid:\t{ppid}\nTracerPid:\t0\n\
         Uid:\t{uid}\t{uid}\t{uid}\t{uid}\nGid:\t{gid}\t{gid}\t{gid}\t{gid}\nFDSize:\t256\nGroups:\t"
    );
    // Linux's format: each group followed by one space, then the newline.
    for g in p.groups {
        let _ = write!(w, "{g} ");
    }
    let (size, rss) = (p.size_pages.saturating_mul(4), p.resident_pages.saturating_mul(4));
    let _ = write!(
        w,
        "\nVmPeak:\t{size} kB\nVmSize:\t{size} kB\nVmRSS:\t{rss} kB\nThreads:\t{threads}\n\
         CapInh:\t{CAP_EMPTY_MASK}\nCapPrm:\t{held}\nCapEff:\t{held}\n\
         CapBnd:\t{CAP_FULL_MASK}\nCapAmb:\t{CAP_EMPTY_MASK}\nNoNewPrivs:\t0\nSeccomp:\t0\n"
    );
    if let Some(n) = p.switch_ins {
        let _ = writeln!(w, "switch_ins:\t{n}");
    }
    if let Some(code) = p.state.exit_code() {
        let _ = writeln!(w, "ExitCode:\t{code}");
    }
    pos
}

/// A buffer size [`render_status`] can never overflow: under 500 bytes of fixed
/// text and decimals, plus at most 32 groups (`akuma_isolation::creds::NGROUPS`)
/// of up to 11 bytes each.
pub const STATUS_MAX: usize = 1024;

/// `/proc/<pid>/cmdline` — argv, each element NUL-terminated.
///
/// Returns bytes written. `args` is the argument vector; when it is empty the
/// process name is emitted as a single element instead, because a `cmdline`
/// that is genuinely empty is how Linux marks a *kernel* thread and `ps` then
/// renders the name in brackets — which is not what an ordinary process with an
/// argv the kernel simply failed to keep should look like.
///
/// Note the trailing NUL after the **last** element: Linux terminates every
/// element including the final one, and `ps` splits on NUL, so omitting it
/// merges the last argument with whatever the reader had in its buffer.
pub fn render_cmdline<'a>(
    p: &ProcStat,
    args: impl IntoIterator<Item = &'a [u8]>,
    buf: &mut [u8],
) -> usize {
    let mut pos = 0usize;
    let mut push = |bytes: &[u8], pos: &mut usize| {
        let n = bytes.len().min(buf.len().saturating_sub(*pos));
        buf[*pos..*pos + n].copy_from_slice(&bytes[..n]);
        *pos += n;
    };
    let mut any = false;
    for arg in args {
        any = true;
        push(arg, &mut pos);
        push(&[0], &mut pos);
    }
    if !any {
        push(p.name.as_bytes(), &mut pos);
        push(&[0], &mut pos);
    }
    pos
}

/// `/proc/<pid>/statm` — seven page counts on one line.
///
/// Linux's fields, in order: `size resident shared text lib data dt`. `lib` and
/// `dt` have been hardcoded to 0 in Linux itself for many years, so they are 0
/// here for the same reason rather than as a gap.
///
/// **Pages, not bytes.** Every reader divides `resident` by nothing and
/// multiplies by its own `sysconf(_SC_PAGESIZE)`, so a byte count here reads as
/// a process 4096 times too large. Named `pages` in the signature so a caller
/// cannot pass bytes without noticing.
pub fn render_statm(
    size_pages: u64,
    resident_pages: u64,
    shared_pages: u64,
    text_pages: u64,
    data_pages: u64,
    buf: &mut [u8],
) -> usize {
    let mut pos = 0usize;
    let mut w = FmtBuf { buf, pos: &mut pos };
    let _ = writeln!(w, "{size_pages} {resident_pages} {shared_pages} {text_pages} 0 {data_pages} 0");
    pos
}

/// `/proc/<pid>/syscall` — the system call a thread is inside, in `proc(5)`'s format.
///
/// The number and six arguments, then the user stack pointer and program counter, in lower-case `0x` hex; or
/// `running` when the thread is not in one.
///
/// The number is the architecture's own (`x86_64` `futex` is 202), which is what a reader matches against its own
/// `<asm/unistd.h>`. Akuma does not record the user `sp`/`pc` at entry, so both read `0x0`; the field count is kept
/// so a parser that splits on spaces finds the arguments where it expects them.
///
/// It is a snapshot for a human or a hang watchdog — a thread can leave the call between the read and the print.
pub fn render_syscall(entry: Option<(u64, [u64; 6])>, buf: &mut [u8]) -> usize {
    let mut pos = 0usize;
    let mut w = FmtBuf { buf, pos: &mut pos };
    let _ = match entry {
        None => w.write_str("running\n"),
        Some((nr, a)) => writeln!(
            w,
            "{nr} {:#x} {:#x} {:#x} {:#x} {:#x} {:#x} 0x0 0x0",
            a[0], a[1], a[2], a[3], a[4], a[5]
        ),
    };
    pos
}

/// A buffer size [`render_syscall`] can never overflow: a decimal, eight `0x`-hex words, separators and a newline.
pub const SYSCALL_MAX: usize = 20 + 8 * 19 + 9;

/// A buffer size [`render_statm`] can never overflow: seven `u64` decimals,
/// six separators and a newline.
pub const STATM_MAX: usize = 7 * 20 + 7;

/// One `/proc/<pid>/maps` line, newline-terminated.
///
/// `<start>-<end> <perms> <offset> <dev> <inode> <path>` — the format every
/// allocator, debugger and sanitiser parses, and the one `redis` reads through
/// its `smaps` variant. Addresses are lower-case hex with **no** `0x`, which is
/// what `sscanf("%lx-%lx", …)` expects; anything else makes a parser silently
/// read zero.
///
/// `path` is the caller's, and empty is legitimate — an anonymous mapping has no
/// name. Linux pads the pathname to column 74; nothing parses by column, so this
/// emits a single separating space instead of the padding.
///
/// # Why the permission field takes four booleans
///
/// This crate must not know what a `Prot` is — it has one dependency and no
/// concept of a page table (see its header). The caller decodes its own
/// protection vocabulary and passes the four characters' worth of truth, which
/// is also what stops an architecture's PTE bits leaking into a `/proc` format.
// Four booleans, and they are deliberately not an enum. They are the four
// *characters* of the `rwxp` field, which is a wire format rather than a
// concept — an enum here would have sixteen variants named after the strings it
// already builds. Allowed at the item so the crate keeps no crate-level allow.
#[allow(clippy::fn_params_excessive_bools)]
pub fn render_maps_line(
    start: usize,
    end: usize,
    read: bool,
    write: bool,
    exec: bool,
    private: bool,
    path: &str,
    buf: &mut [u8],
) -> usize {
    let perms = [
        if read { b'r' } else { b'-' },
        if write { b'w' } else { b'-' },
        if exec { b'x' } else { b'-' },
        if private { b'p' } else { b's' },
    ];
    // `from_utf8` on four ASCII bytes cannot fail; the fallback keeps this
    // panic-free without an `unwrap` in a kernel path.
    let perms = core::str::from_utf8(&perms).unwrap_or("----");
    let mut pos = 0usize;
    let mut w = FmtBuf { buf, pos: &mut pos };
    // `00:00 0` is the device and inode of an anonymous mapping, which is what
    // every mapping on a kernel with no file-backed `mmap` is.
    let _ = writeln!(w, "{start:08x}-{end:08x} {perms} 00000000 00:00 0 {path}");
    pos
}

/// A buffer size [`render_maps_line`] can never overflow for a path of up to
/// 128 bytes: two 16-digit addresses, the fixed text, and the path.
pub const MAPS_LINE_MAX: usize = 192;

/// `/proc/<pid>/auxv` — the auxiliary vector, raw.
///
/// Linux serves the bytes the program's own stack carries: one `(a_type,
/// a_val)` pair of native-endian `unsigned long`s per entry, **terminated by
/// an `AT_NULL` pair**. `entries` is the kernel's table *without* the
/// terminator — the shape `akuma-elf-exec`'s `build_stack` takes (it pushes
/// the terminator onto the stack itself) — and this renders the terminator,
/// so the byte stream a reader `fread`s is the vector `getauxval` walks.
/// Nothing here interprets a key:
/// the `AT_*` vocabulary lives with the loader (`akuma-ring3-amd64`,
/// `akuma-elf-exec`); this is the wire layer, like every renderer in this
/// crate.
///
/// Truncation is by **whole pairs**: a reader that sees a partial pair would
/// read one entry's value as the next entry's key, so a buffer that cannot
/// take the next 16 bytes ends the file rather than splitting an entry.
/// Returns the bytes written (0 when `buf` cannot hold even the terminator);
/// bytes. Callers wanting the whole table unconditionally should pass at
/// least [`AUXV_MAX`]. Endianness is the target's (`to_ne_bytes`): the pair
/// stream is defined against the process that reads it, which on every
/// architecture these kernels boot is little-endian.
pub fn render_auxv(entries: &[(u64, u64)], buf: &mut [u8]) -> usize {
    let mut pos = 0usize;
    for (key, val) in entries.iter().copied().chain(core::iter::once((0u64, 0u64))) {
        if buf.len().saturating_sub(pos) < 16 {
            break;
        }
        buf[pos..pos + 8].copy_from_slice(&key.to_ne_bytes());
        buf[pos + 8..pos + 16].copy_from_slice(&val.to_ne_bytes());
        pos += 16;
    }
    pos
}

/// A buffer size [`render_auxv`] can never overflow for a table of up to 16
/// pairs (the loader's 14, + `AT_SYSINFO_EHDR` under `vsyscall`, + one spare)
/// plus the `AT_NULL` terminator.
pub const AUXV_MAX: usize = 17 * 16;

pub mod tree;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tree_tests;
