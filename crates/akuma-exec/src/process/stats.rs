use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use core::fmt::Write;

use crate::runtime::runtime;
use crate::process::types::Pid;
use crate::process::table;
use crate::process::children::lookup_process_shared;

static PROCESS_SYSCALL_STATS_ENABLED: AtomicBool = AtomicBool::new(false);

pub fn enable_process_syscall_stats(enabled: bool) {
    PROCESS_SYSCALL_STATS_ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn process_syscall_stats_enabled() -> bool {
    PROCESS_SYSCALL_STATS_ENABLED.load(Ordering::Relaxed)
}

/// Per-process syscall counters.
///
/// The two 512-entry tables live on the **heap**, not inline. Inline they made
/// `Process` 8 KiB heavier than everything else in it put together, and
/// `Process` is built *by value* — `from_image` returns it, `spawn` holds it,
/// `Box::try_new` takes it — so one `spawn_ext` held three or four copies at once.
/// AArch64's kernel stacks are 128 KiB and more; amd64's are 32 KiB, and a plain
/// `box open` of a 13 KB binary ran off the bottom of one (`[STACK CANARY]
/// slot=5 … w0=<a return address in akuma_elf>`), then corrupted the heap below
/// it: a `talc` free fault in whichever thread next drained a dead address space.
///
/// One allocation of `2 * MAX_NR` words, `counts` then `times_us`. If it cannot
/// be had the slice is empty and the counters silently count nothing — a
/// diagnostics table must never be the reason a process fails to start.
pub struct ProcessSyscallStats {
    table: alloc::boxed::Box<[AtomicU64]>,
    pub pagefaults: AtomicU64,
    pub pagefault_pages: AtomicU64,
}

impl ProcessSyscallStats {
    const MAX_NR: usize = 512;

    pub fn new() -> Self {
        let mut v: Vec<AtomicU64> = Vec::new();
        let table = if v.try_reserve_exact(2 * Self::MAX_NR).is_ok() {
            v.resize_with(2 * Self::MAX_NR, || AtomicU64::new(0));
            v.into_boxed_slice()
        } else {
            alloc::boxed::Box::default()
        };
        Self {
            table,
            pagefaults: AtomicU64::new(0),
            pagefault_pages: AtomicU64::new(0),
        }
    }

    fn count_at(&self, idx: usize) -> Option<&AtomicU64> {
        if idx < Self::MAX_NR { self.table.get(idx) } else { None }
    }

    fn time_at(&self, idx: usize) -> Option<&AtomicU64> {
        if idx < Self::MAX_NR { self.table.get(Self::MAX_NR + idx) } else { None }
    }

    pub fn inc(&self, nr: u64) {
        if let Some(c) = self.count_at(nr as usize) {
            c.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn add_time_us(&self, nr: u64, us: u64) {
        if let Some(t) = self.time_at(nr as usize) {
            t.fetch_add(us, Ordering::Relaxed);
        }
    }

    pub fn inc_pagefault(&self, pages: u64) {
        self.pagefaults.fetch_add(1, Ordering::Relaxed);
        self.pagefault_pages.fetch_add(pages, Ordering::Relaxed);
    }

    pub fn dump(&self, pid: Pid, name: &str, elapsed_us: u64) {
        let mut total: u64 = 0;
        let mut total_time_us: u64 = 0;
        let mut entries: Vec<(usize, u64, u64)> = Vec::new();
        for i in 0..Self::MAX_NR {
            let c = self.count_at(i).map_or(0, |c| c.load(Ordering::Relaxed));
            if c > 0 {
                let t = self.time_at(i).map_or(0, |t| t.load(Ordering::Relaxed));
                total += c;
                total_time_us += t;
                entries.push((i, c, t));
            }
        }
        if total == 0 { return; }

        // Sort by time spent (descending) — shows the slowest syscalls first
        entries.sort_by_key(|a| core::cmp::Reverse(a.2));

        let secs = elapsed_us / 1_000_000;
        let frac = (elapsed_us % 1_000_000) / 10_000;
        let rate = (total * 1_000_000).checked_div(elapsed_us).unwrap_or(0);
        let (pmm_total, _pmm_alloc, pmm_free) = akuma_pmm::stats();
        let pf = self.pagefaults.load(Ordering::Relaxed);
        let pf_pg = self.pagefault_pages.load(Ordering::Relaxed);

        // `top` is genuinely variable-cardinality (0-10 syscalls, runtime-sorted),
        // so it's built into a fixed stack buffer via `FmtBuf` instead of a heap
        // `String` — this sweep runs under `PROCESS_SYSCALL_STATS_ENABLED`, a
        // diagnostics feature meant to stay safe under the memory pressure a
        // heap-free console path exists for (ALLOC_PRINT_AUDIT.md §3.9).
        let mut top_buf = [0u8; 224];
        let mut top_pos = 0usize;
        {
            let mut top = super::FmtBuf { buf: &mut top_buf, pos: &mut top_pos };
            for (i, (nr, count, time)) in entries.iter().enumerate() {
                if i > 0 { let _ = top.write_str(" "); }
                let sname = syscall_name(*nr);
                let time_ms = *time / 1000;
                if sname.is_empty() {
                    let _ = write!(top, "nr{}={}({}ms)", nr, count, time_ms);
                } else {
                    let _ = write!(top, "{}={}({}ms)", sname, count, time_ms);
                }
                if i >= 9 { break; }
            }
        }
        let top = core::str::from_utf8(&top_buf[..top_pos]).unwrap_or("");

        let total_time_ms = total_time_us / 1000;
        // `retired=` is the live form of the gap doc's detection signature: PMM free
        // pinned at the reserve while reclaimable memory sits parked means the
        // collectors are starved, not that memory is gone
        // (docs/archive/OOM_KILL_DEFERRED_RECLAIM_GAP.md §6).
        crate::safe_print!(384,
            "[PSTATS] PID {} ({}) {}.{:02}s: {} syscalls ({}/s) in_kernel={}ms pmm={}free/{}tot retired={}/{}p pgfault={}({}pg) | {}\n",
            pid, name, secs, frac, total, rate, total_time_ms,
            pmm_free, pmm_total,
            table::retired_process_count(), crate::process::reclaim::retired_pages_pending(),
            pf, pf_pg, top,
        );
    }
}

pub fn dump_running_process_stats() {
    if !process_syscall_stats_enabled() { return; }
    let mut pids: Vec<(Pid, String, u64)> = Vec::new();
    table::for_each_process(|p| {
        if !p.exited.load(core::sync::atomic::Ordering::Relaxed) && p.start_time_us > 0 {
            pids.push((p.pid, p.image.lock().name.clone(), p.start_time_us));
        }
    });
    let now = (runtime().uptime_us)();
    for (pid, name, start_us) in pids {
        let elapsed = now.saturating_sub(start_us);
        if elapsed < 10_000_000 { continue; } // skip processes running < 10s
        if let Some(proc) = lookup_process_shared(pid) {
            proc.syscall_stats.dump(pid, &name, elapsed);
        }
    }
}

pub fn syscall_name(nr: usize) -> &'static str {
    match nr {
        0 => "io_setup", 29 => "ioctl", 46 => "ftruncate",
        48 => "faccessat", 56 => "openat", 57 => "close",
        59 => "pipe2", 61 => "getdents64", 62 => "lseek",
        63 => "read", 64 => "write", 65 => "readv",
        66 => "writev", 67 => "pread64", 68 => "pwrite64",
        72 => "pselect6", 73 => "ppoll",
        78 => "readlinkat", 79 => "fstatat", 80 => "fstat",
        93 => "exit", 94 => "exit_group",
        96 => "set_tid_address", 98 => "futex",
        99 => "set_robust_list",
        101 => "nanosleep",
        113 => "clock_gettime", 115 => "clock_nanosleep",
        124 => "sched_yield",
        130 => "tkill", 131 => "tgkill",
        134 => "rt_sigaction", 135 => "rt_sigprocmask",
        160 => "uname", 167 => "prctl",
        172 => "getpid", 174 => "getuid", 175 => "geteuid",
        176 => "getgid", 177 => "getegid", 178 => "gettid",
        198 => "socket", 200 => "bind", 201 => "listen",
        202 => "accept", 203 => "connect",
        204 => "getsockname", 205 => "getpeername",
        206 => "sendto", 207 => "recvfrom",
        208 => "setsockopt", 209 => "getsockopt",
        210 => "shutdown",
        214 => "brk",
        215 => "munmap", 216 => "mremap", 222 => "mmap",
        226 => "mprotect", 233 => "madvise",
        220 => "clone", 221 => "execve",
        260 => "wait4",
        261 => "prlimit64",
        278 => "getrandom",
        279 => "memfd_create",
        282 => "membarrier",
        20 => "epoll_create1", 21 => "epoll_ctl", 22 => "epoll_pwait",
        25 => "fcntl",
        26 => "inotify_init1", 27 => "inotify_add_watch",
        35 => "unlinkat",
        85 => "timerfd_create", 86 => "timerfd_settime",
        19 => "eventfd2",
        34 => "mkdirat", 45 => "truncate",
        291 => "statx",
        // Akuma-specific (src/syscall/mod.rs `SPAWN`): the fork+exec fast path busybox
        // takes. Named here because it shows up as a real BKL holder under the SMP=4
        // regimen and read as a bare `nr301` before (BKL_VFS_CARVE_OUT.md §18).
        301 => "spawn",
        435 => "clone3", 439 => "faccessat2",
        // The amd64 kernel's bucket for x86_64-only calls (`arch_prctl`, ...).
        510 => "amd64_only",
        _ => "",
    }
}
