//! Where a futex wake's time goes: TSC stamps at each hop of one wake, summed per hop.
//!
//! A waiter that returns from `FUTEX_WAIT` closes one sample:
//!
//! | hop | from | to |
//! |---|---|---|
//! | `wake_in` | the waker's `futex` entry | the waiter readied (`smp::wake_ready`) |
//! | `ipi` | readied | the target core leaves its halt (`note_halted`), when it was halted |
//! | `pick` | readied, or the halt exit | the switch into the waiter (`switch_entry`) |
//! | `out` | the switch in | the waiter's `futex` returns to `dispatch` |
//!
//! plus the waker's own `FUTEX_WAKE`, entry to return. Stamps are per slot and per core, relaxed atomics, single
//! writer each; a sample whose stamps are out of order (a wake that was not this wait's) is
//! dropped. Read with `/proc/power`'s `wakepath=` and `wakeidle=` lines (the idle loop's steps
//! between the halt exit and the switch in); all times in ns. `power-stats` builds only.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::sched::MAX_TASKS;
use crate::smp::MAX_CPUS;

/// Stamps are taken only in a `power-stats` build; elsewhere every hook is an empty function.
pub const ON: bool = cfg!(feature = "power-stats");

/// Per core: TSC at the running thread's `futex` entry (0 outside one).
static FUTEX_ENTER: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
/// Per core: TSC at its last halt exit.
static HALT_EXIT: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
/// Per slot: TSC when it was readied, and the waker's `futex` entry then (0 if the waker was not
/// in `futex`).
static READY: [AtomicU64; MAX_TASKS] = [const { AtomicU64::new(0) }; MAX_TASKS];
static WAKER_ENTER: [AtomicU64; MAX_TASKS] = [const { AtomicU64::new(0) }; MAX_TASKS];
/// Per slot: TSC at its switch in, and the halt exit of that core if it came after `READY`.
static SWITCH_IN: [AtomicU64; MAX_TASKS] = [const { AtomicU64::new(0) }; MAX_TASKS];
static SWITCH_HALT_EXIT: [AtomicU64; MAX_TASKS] = [const { AtomicU64::new(0) }; MAX_TASKS];
/// Per slot: TSC at its `FUTEX_WAIT` entry.
static WAIT_ENTER: [AtomicU64; MAX_TASKS] = [const { AtomicU64::new(0) }; MAX_TASKS];

/// Sums in TSC ticks: samples, wake_in, ipi (and how many samples had a halt), pick, out, and the
/// waker's `FUTEX_WAKE` calls and their total.
static N: AtomicU64 = AtomicU64::new(0);
static S_WAKE_IN: AtomicU64 = AtomicU64::new(0);
static S_IPI: AtomicU64 = AtomicU64::new(0);
static N_HALTED: AtomicU64 = AtomicU64::new(0);
static S_PICK: AtomicU64 = AtomicU64::new(0);
static S_OUT: AtomicU64 = AtomicU64::new(0);
static N_WAKE: AtomicU64 = AtomicU64::new(0);
static S_WAKE: AtomicU64 = AtomicU64::new(0);

fn now() -> u64 {
    akuma_cpu::tsc::rdtsc()
}

const FUTEX_WAIT: u64 = 0;
const FUTEX_WAKE: u64 = 1;
const FUTEX_WAIT_BITSET: u64 = 9;
const FUTEX_WAKE_BITSET: u64 = 10;

fn cmd(op: u64) -> u64 {
    op & 0x7f
}

/// `futex` entry on this core by slot `slot`.
pub fn enter(slot: usize, op: u64) {
    if !ON {
        return;
    }
    let t = now();
    FUTEX_ENTER[crate::smp::cpu_index()].store(t, Ordering::Relaxed);
    if matches!(cmd(op), FUTEX_WAIT | FUTEX_WAIT_BITSET) && slot < MAX_TASKS {
        WAIT_ENTER[slot].store(t, Ordering::Relaxed);
        READY[slot].store(0, Ordering::Relaxed);
    }
}

/// `futex` return to `dispatch` on this core by slot `slot` (which may be a different core from
/// its entry: a waiter moves).
pub fn exit(slot: usize, op: u64) {
    if !ON {
        return;
    }
    let t = now();
    let cpu = crate::smp::cpu_index();
    let entered = FUTEX_ENTER[cpu].swap(0, Ordering::Relaxed);
    match cmd(op) {
        FUTEX_WAKE | FUTEX_WAKE_BITSET => {
            if entered != 0 && t > entered {
                N_WAKE.fetch_add(1, Ordering::Relaxed);
                S_WAKE.fetch_add(t - entered, Ordering::Relaxed);
            }
        }
        FUTEX_WAIT | FUTEX_WAIT_BITSET if slot < MAX_TASKS => {
            let wait = WAIT_ENTER[slot].load(Ordering::Relaxed);
            let ready = READY[slot].swap(0, Ordering::Relaxed);
            let waker = WAKER_ENTER[slot].load(Ordering::Relaxed);
            let sw = SWITCH_IN[slot].load(Ordering::Relaxed);
            let halt = SWITCH_HALT_EXIT[slot].load(Ordering::Relaxed);
            // In order: waiter entered, waker entered, readied, switched in, returned.
            if wait == 0 || waker == 0 || !(wait <= ready && waker <= ready && ready <= sw && sw <= t) {
                return;
            }
            N.fetch_add(1, Ordering::Relaxed);
            S_WAKE_IN.fetch_add(ready - waker, Ordering::Relaxed);
            let pick_from = if halt >= ready && halt <= sw {
                N_HALTED.fetch_add(1, Ordering::Relaxed);
                S_IPI.fetch_add(halt - ready, Ordering::Relaxed);
                halt
            } else {
                ready
            };
            S_PICK.fetch_add(sw - pick_from, Ordering::Relaxed);
            S_OUT.fetch_add(t - sw, Ordering::Relaxed);
        }
        _ => {}
    }
}

/// Slot `slot` was readied by the running thread on this core.
pub fn readied(slot: usize) {
    if !ON {
        return;
    }
    if slot >= MAX_TASKS {
        return;
    }
    READY[slot].store(now(), Ordering::Relaxed);
    WAKER_ENTER[slot].store(FUTEX_ENTER[crate::smp::cpu_index()].load(Ordering::Relaxed), Ordering::Relaxed);
}

/// This core left a halt.
pub fn halt_exit() {
    if !ON {
        return;
    }
    let t = now();
    HALT_EXIT[crate::smp::cpu_index()].store(t, Ordering::Relaxed);
    AWAKE_FROM[crate::smp::cpu_index()].store(t, Ordering::Relaxed);
}

/// Per core: the idle loop's checkpoints after a halt exit (1 loop top, 2 before `bkl_enter`,
/// 3 after it, 4 before `try_yield`).
static MARK: [[AtomicU64; 5]; MAX_CPUS] = [const { [const { AtomicU64::new(0) }; 5] }; MAX_CPUS];
/// Sums of halt exit -> 1 -> 2 -> 3 -> 4 -> switch in, over the switches whose marks are in order.
static S_SEG: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
static N_SEG: AtomicU64 = AtomicU64::new(0);

/// Per core: the idle loop's locked lap (count, TSC waiting for the BKL, TSC holding it when the lap
/// ends without a switch), and its awake spells (halt exit to the next halt with no thread run between).
static LAP_N: AtomicU64 = AtomicU64::new(0);
static LAP_WAIT: AtomicU64 = AtomicU64::new(0);
static LAP_HOLD_N: AtomicU64 = AtomicU64::new(0);
static LAP_HOLD: AtomicU64 = AtomicU64::new(0);
static AWAKE_N: AtomicU64 = AtomicU64::new(0);
static AWAKE: AtomicU64 = AtomicU64::new(0);
/// Per core: the halt exit an awake spell started at, 0 once a thread was switched in.
static AWAKE_FROM: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// The idle loop's locked lap ends on this core without a switch (just before its `bkl_leave`).
pub fn lap_end() {
    if !ON {
        return;
    }
    let m = &MARK[crate::smp::cpu_index()];
    let (a, b) = (m[2].load(Ordering::Relaxed), m[3].load(Ordering::Relaxed));
    let t = now();
    if a != 0 && a <= b && b <= t {
        LAP_HOLD_N.fetch_add(1, Ordering::Relaxed);
        LAP_HOLD.fetch_add(t - b, Ordering::Relaxed);
    }
}

/// This core's idle thread is about to halt.
pub fn halt_begin() {
    if !ON {
        return;
    }
    let from = AWAKE_FROM[crate::smp::cpu_index()].swap(0, Ordering::Relaxed);
    let t = now();
    if from != 0 && from <= t {
        AWAKE_N.fetch_add(1, Ordering::Relaxed);
        AWAKE.fetch_add(t - from, Ordering::Relaxed);
    }
}

/// Idle-loop checkpoint `k` (1..=4) on this core.
pub fn mark(k: usize) {
    if !ON {
        return;
    }
    let cpu = crate::smp::cpu_index();
    let t = now();
    if let Some(m) = MARK[cpu].get(k) {
        m.store(t, Ordering::Relaxed);
    }
    if k == 3 {
        let a = MARK[cpu][2].load(Ordering::Relaxed);
        if a != 0 && a <= t {
            LAP_N.fetch_add(1, Ordering::Relaxed);
            LAP_WAIT.fetch_add(t - a, Ordering::Relaxed);
        }
    }
}

/// Slot `to` is being switched in on this core.
pub fn switched_in(to: usize) {
    if !ON {
        return;
    }
    if to >= MAX_TASKS {
        return;
    }
    let t = now();
    let cpu = crate::smp::cpu_index();
    AWAKE_FROM[cpu].store(0, Ordering::Relaxed);
    let halt = HALT_EXIT[cpu].load(Ordering::Relaxed);
    SWITCH_IN[to].store(t, Ordering::Relaxed);
    SWITCH_HALT_EXIT[to].store(halt, Ordering::Relaxed);
    let m = &MARK[cpu];
    let p = [halt, m[1].load(Ordering::Relaxed), m[2].load(Ordering::Relaxed), m[3].load(Ordering::Relaxed), m[4].load(Ordering::Relaxed), t];
    if halt != 0 && p.windows(2).all(|w| w[0] <= w[1]) {
        N_SEG.fetch_add(1, Ordering::Relaxed);
        for (i, s) in S_SEG.iter().enumerate() {
            s.fetch_add(p[i + 1] - p[i], Ordering::Relaxed);
        }
        HALT_EXIT[cpu].store(0, Ordering::Relaxed);
    }
}

/// `/proc/power`'s `wakepath=` line: per-hop means in ns.
pub fn render(out: &mut [u8]) -> usize {
    if !ON {
        return 0;
    }
    use core::fmt::Write;
    let hz = crate::lapic::tsc_hz().max(1);
    let ns = |sum: u64, n: u64| if n == 0 { 0 } else { (u128::from(sum) * 1_000_000_000 / u128::from(hz) / u128::from(n)) as u64 };
    let n = N.load(Ordering::Relaxed);
    let nh = N_HALTED.load(Ordering::Relaxed);
    let nw = N_WAKE.load(Ordering::Relaxed);
    let mut pos = 0;
    let mut w = akuma_primitives::console::FmtBuf { buf: out, pos: &mut pos };
    // BKL waiters' spins by the holder's tag (syscall nr; 500 fault, 501 irq, 502 idle, 503-507 netpoll,
    // 511 unknown), since boot: the ten largest, picked without allocating.
    {
        let mut top = [(0u64, 0usize); 10];
        for tag in 0..512 {
            let v = akuma_bkl::sync::wait_by_holder(tag);
            if v > top[9].0 {
                let mut i = 9;
                while i > 0 && top[i - 1].0 < v {
                    top[i] = top[i - 1];
                    i -= 1;
                }
                top[i] = (v, tag);
            }
        }
        let _ = write!(w, "bklwait=");
        for (v, tag) in top.iter().filter(|t| t.0 > 0) {
            let _ = write!(w, "{tag}:{v} ");
        }
        let _ = writeln!(w);
    }
    let ns_seg = N_SEG.load(Ordering::Relaxed);
    let seg = |i: usize| ns(S_SEG[i].load(Ordering::Relaxed), ns_seg);
    let _ = writeln!(
        w,
        "wakeidle=n:{} halt>top:{} top>bkl:{} bkl_enter:{} bkl>yield:{} yield>switch:{}",
        ns_seg, seg(0), seg(1), seg(2), seg(3), seg(4)
    );
    let (ln, lhn, an) = (LAP_N.load(Ordering::Relaxed), LAP_HOLD_N.load(Ordering::Relaxed), AWAKE_N.load(Ordering::Relaxed));
    let _ = writeln!(
        w,
        "idlelap=locked:{} wait:{} hold:{}(n {}) awake:{}(n {}) tsc_s:{}",
        ln,
        ns(LAP_WAIT.load(Ordering::Relaxed), ln),
        ns(LAP_HOLD.load(Ordering::Relaxed), lhn),
        lhn,
        ns(AWAKE.load(Ordering::Relaxed), an),
        an,
        now() / hz,
    );
    let _ = writeln!(
        w,
        "wakepath=n:{} wake_in:{} ipi:{}(halted {}) pick:{} out:{} | futex_wake n:{} mean:{}",
        n,
        ns(S_WAKE_IN.load(Ordering::Relaxed), n),
        ns(S_IPI.load(Ordering::Relaxed), nh),
        nh,
        ns(S_PICK.load(Ordering::Relaxed), n),
        ns(S_OUT.load(Ordering::Relaxed), n),
        nw,
        ns(S_WAKE.load(Ordering::Relaxed), nw),
    );
    pos
}
