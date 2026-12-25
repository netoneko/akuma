# Idle cores queued on the BKL every tick (amd64, 2026-12-25)

## Symptom

On the yoga7 (12 logical CPUs, amd64, `llama-perf-sched`), a **single-threaded** gym
`speed` run (llama.cpp loading a 532 MB GGUF) spent **68.5 ms waiting for the BKL inside
page faults**, against 92.7 ms servicing them: 76 390 faults at ~0.9 us of wait each, on a
box with nothing else to do. Measured by diffing two `[FAULTSTAT]` dumps around one run.
In KVM on the workstation the same path waited 71-116 ns.

## Cause

The BKL-hold profiler's `wait_by_holder` table (on in every amd64 boot, never printed
there) was dumped per 30 s window by a temporary `[BKLHOLD]` line in the `[FAULTSTAT]`
block. Waiter spins by holder tag, yoga7:

| window | 501 `IRQ` | 502 `IDLE` | 500 `FAULT` |
|---|---:|---:|---:|
| idle box | 2.79e9 | 0.10e9 | - |
| gym speed x6 | 2.40e9 | 0.13e9 | 0.044e9 |

The box halted ~16 000 times a second (`[IDLESTAT] halts`, ~1.3 kHz per core: a 1 ms
tick plus kicks), and every wake took the BKL twice:

1. `timer_trap` → `sched::preempt_if_needed` took it for a `yield_now` whenever the
   tick landed on an idle task (holds tagged `IRQ`, the transient stamp the tick sets);
2. `idle_loop` then took it again at the top of its lap for the reclaim drain, the
   dead-slot reap, the `[PSTATS]` check, `try_yield` (a `wake_pass` and a pick, each a
   scan of 512 slots) and the runnable recheck.

With the cores' ticks aligned, each tick formed a convoy of ~two dozen short holds at
idle clocks, and a fault on the one busy core queued behind it.

## Fix

- `preempt_if_needed` returns at once for an idle task. Kernel code runs with interrupts
  masked, so a tick reaches an idle task only inside its `sti; hlt` (or the `mwait` /
  C-state forms), and `idle_loop` goes from there straight to its own `try_yield`; the
  tick-path yield was a duplicate.
- `idle_loop` has a **lockless lap**: when the core's housekeeping is not due (it runs at
  most every 10 ms per core, `IDLE_HOUSEKEEPING_PERIOD_US`, and at once when a reclaim is
  requested), it readies due sleepers (`ready_due_deadlines`, atomics only — without it
  a `nanosleep` would wait for the next housekeeping lap), publishes `set_halted(true)`,
  rechecks `runnable_exists` and halts again without the BKL. The handshake is the one
  the locked lap already used: a waker that readies a thread after seeing the flag kicks
  the core, and the kick stays pending until `sti; hlt`. The halt itself moved into
  `idle_halt`, shared by both laps.
- `run_init`'s boot task polls for init's exit every 100 ms instead of every tick
  (`INIT_EXIT_POLL_US`); only the exit report depends on it.

## Verification

- KVM, SMP=8, A/B against the same tree without the fix (`sleepprobe`):
  `usleep(100)` 190 -> 125 us, pthread create+join 160 -> 38 us, `usleep(1000/5000)`,
  futex timeouts and `sched_yield` unchanged; gym speed unchanged (KVM had no convoy).
- KVM, SMP=12: 10x (`sleepprobe`, `sigone`, gym speed at 12 threads) and 5x (gym 12 +
  `sleepprobe`), no hang or failure; six cold boots ready over ssh in 11-12 s.
- yoga7 gym speed (q.gguf, median), before (`aks3` run) -> after, Pop Balanced for scale:

  | | before | after | Pop |
  |---|---:|---:|---:|
  | prefill, 6 threads | 546 | 581 | 519 |
  | decode, 2 threads | 49 | 50.5 | 50.8 |
  | load_s, 1 thread | 0.378-0.385 | 0.372 | 0.261 |

- `[BKLHOLD]` after both changes, idle window: `IDLE` 0.27e9, the remainder tagged by
  the interrupted slot (a second temporary diagnostic stamped `300 + slot` in place of
  `IRQ`): **slot 0, the boot core's boot task**, 1.2-1.6e9.

## Still open

- The boot core is now the top holder. Its boot task parks in `schedule_blocking` and
  waits in `sched::allow_tick`, which re-takes the BKL after every halt for the next
  `try_yield`. A lockless re-halt loop there (the same shape as `idle_loop`'s) was tried
  and showed no measurable change on the yoga7, so it was not kept; why slot 0's holds
  stay long is not known.
- `idlesleep=10` left `[IDLESTAT] shots=0` and the halt rate unchanged: the idle wake
  budget never arms a shot on this box.
- A not-present user fault takes the BKL only because servicing *can* flush (the CoW
  arm's shootdown wait assumes the sender holds it). A pure fill installs a PTE where
  none was present and needs no shootdown; letting that arm run unlocked would remove the
  fault wait outright, but `fault_in`'s region and ledger state has never been audited
  for running without the lock.
  **2026-12-25 follow-up.** The [owner-only path](../reference/subsystems/memory.md)
  now has an opt-in `anonfault=1` switch, beside an on-by-default `filebatch` (one cache lookup
  and one address-space hold per complete 16-page read-only window), a single-descent frame ledger,
  no per-leaf `invlpg` in `unmap_present` (its closing range flush covers them), a `MADV_WILLNEED`
  that skips file-only ranges, and no zero-fill of a page a full read overwrites. KVM, SMP=12,
  `gym speed q.gguf 12`, same binary: median `load_s` 0.342 s on the previous kernel (6 runs),
  0.32 s with either switch on (3 runs each of `anonfault`/`filebatch` = 01, 11, 10; 0.31-0.33),
  0.33-0.42 s with both off; prefill/decode unchanged. 191 309 faults took the unlocked path and
  174 052 pages the batch. With both switches on: `mem_suite` 15/15, `fpcpoison` 3x20 rounds,
  `fpcoherent`, `mmaplazy`, `bssfork`, `grandfork` pass, model md5 stable. **Yoga7, entry 0 (12 threads), same session, median `load_s` of 3-6 `gym speed`
  runs:** previous kernel (`f230d49d`) 0.374 s at t=1 / 0.372 s at t=12; new kernel with both switches
  off 0.361 / 0.361 (the always-on changes), `filebatch` only (the default) 0.357 / 0.348, both on
  **0.340** / 0.345, `anonfault` only 0.349 / 0.340. Prefill and decode unchanged (~158 / ~600 tok/s,
  ~42 / ~73 tok/s). Linux was 0.261 s, so 34 ms of the 111 ms gap is closed with both switches on.
  526 495 unlocked faults, 847 932 batched pages, no panic. `anonfault` stays opt-in until an SMP
  stress gate (fork/exit races, memory pressure) has run with it on.
  **filefault (2026-12-25, later).** The cached-window batch now has an unlocked twin behind
  `filefault=1` (opt-in, same gate). KVM on the workstation, SMP=8, 12 GB (the cache's base cap is
  RAM/8; at 6 GB it held 768 MB and a quarter of every walk re-read ext2), Sol's `pagewalk file
  /model.gguf plain` over the 1.1 GB LFM3 Q4_K_M, same boot, 6 runs an arm: quiet, 0.08-0.17 s
  locked against 0.13-0.18 s unlocked (the BKL is free); with two `while :; do /bin/true; done`
  loops in the kernel, **0.65-0.76 s locked against 0.13-0.24 s unlocked**. Mean BKL wait per fault
  4.4 us against 23 us service over that boot; `file_unlocked=98 303` windows; every walk's
  checksum identical.
- Load is still ~0.11 s behind Linux on the yoga7; with ~60 ms of it BKL wait in faults,
  the rest is per-page fault service (file pages ~0.6 us against Linux's 0.26).

## Stress gate and default on (2026-12-25)

Both switches passed the SMP stress gate on the leak-fixed kernel (ef68fe57; the first attempt ran the heap out
through `AMD64_EXIT_GROUP_MEMBERS_LEAK.md`, not through either switch). KVM, SMP 8, 12 GiB, `anonfault=1
filefault=1`, two fork/exec loops contending throughout:

| probe | result |
|---|---|
| `fpcpoison /model.gguf 20` × 3 (20 rounds × 4 processes vs `read()`) | ALL PASS |
| `fpcoherent`, `bssfork`, `grandfork` × 3 | PASS |
| `pagewalk correctness` × 3 (2 MiB spans across fork, mprotect, munmap, DONTNEED) | PASS |
| model md5 after the run | `dfa2e5d679b76850444951bf15403fbb`, unchanged |
| `MemFree` after each round | 10 424 172 / 10 424 888 / 10 423 080 kB |
| `[FAULTSTAT]` | `anon_unlocked=2358681 file_unlocked=3641801`, no OOM, no panic |

`anon_unlocked` stayed at 3 through the first three probes, whose anonymous faults are all on forked or
shared memory and correctly take the locked path; `hugestream` and `pagewalk anon` supplied the 2.4 M owner-only
faults. Both now default on (`akuma_bkl::policy`); `anonfault=0` / `filefault=0` in `/dev/power` turn them off.
