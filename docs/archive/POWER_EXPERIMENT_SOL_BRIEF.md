# Brief: the power-policy agent (Sol) for the yoga7 power experiment

Handed to the codex session (model gpt-6.1-sol) running **on Akuma on the yoga7** itself, in
`/src/github.com/netoneko/akuma`. The experiment it is part of: `docs/archive/POWER_EXPERIMENT_YOGA7.md`
(read it first).

## Goal

Make this laptop last as many hours as possible on one charge while one coding agent — you — works
on one task. Your task *is* the experiment: improve `userspace/powersaved` so it finds and applies the
lowest-power configuration that keeps the machine responsive, and prove each gain with measurements.

## Scope

- **You may change**: `userspace/powersaved/` (its `powersaved` binary, a new `powerstat` binary in
  the same package, and its library). Build natively: `cd userspace && cargo build -p powersaved
  --release --target x86_64-unknown-none` (and host tests with
  `cargo test -p powersaved --lib --no-default-features`).
- **You may not change**: the kernel, `userspace/powerlog`, `/var/log/powerlog/*`, the GRUB entry or
  the herd service files. If the kernel needs to change, write down what and why; a human does it.
- **A missing counter is not a stop.** Log the request under "Instrumentation needed" in
  `EXPERIMENT_LOG.md`, then carry on with every task that does not need it, stating what the gap costs
  the result. The first session stopped after one checkpoint and asked for two counters; they now exist
  (below), and the next blocker gets the same treatment: write it down, work around it, keep going.
  Stop only when every task in the list is done or each remaining one is blocked, and say which.
- **Never read GPL or LGPL source** — no Linux kernel (`drivers/cpufreq`, `drivers/idle`,
  `arch/x86/kernel/acpi/cstate.c`, `drivers/powercap/intel_rapl*`, `amd-pstate`, ...), no `powertop`,
  `turbostat`, `cpupower` or `tlp` sources, no glibc. Specs (AMD PPR, ACPI), datasheets, manual pages and
  BSD/MIT/Apache sources are fine; credit a fact taken from a BSD source in `THIRD_PARTY_NOTICES.md`.
  Running Linux tools on Pop!_OS and observing their output is fine.

## What you can read and turn

`/proc/power` (cumulative since boot; take differences): `power_mw`, `energy_now_mwh`,
`energy_full_mwh` (the battery gauge — **measured**), `pkg_energy_uj` (CPU package, RAPL — **measured**),
`halted_ms`, `cpu_irqs`, `online_cpus` (**counted**), and the current knobs. `/proc/stat`: per-core
busy/idle (idle is measured halt time) and `intr`. `/proc/<pid>/stat` field 14: per-process CPU time.

New since the first session (kernel after `16000b76`):

- `/proc/power`: `all_idle_ms=`/`all_idle_spells=`, the time every online core was halted at once and
  how many such spells (**counted**), the overlap the package model needs. `/proc/stat` per-core and
  total idle now include the halt in progress and never move backwards.
- `/proc/<pid>/status`: `switch_ins:`, how many times the scheduler switched that thread in. Each pid
  in `/proc` is one thread, so a thread sleeping in a 10 ms loop shows ~100/s. It counts resumes after
  preemption too (it is not Linux's `voluntary_ctxt_switches`).
- `/proc/diskstat`: root-filesystem requests to the NVMe drive: `reads`/`writes`/`flushes`, KiB,
  `gaps=` (a histogram of the time between consecutive requests, edges in `gap_edges_ms=`),
  `idle_ms=` since the last one, block-cache `cache_hits`/`cache_misses`/`cache_slots`, the drive's
  power-state table (`psN=`), `apst_supported`/`apst_ms`, then `trace` and the last 256 requests as
  `seq t_us pid op offset_kib bytes` (pid is the thread group; 0 is the kernel).
- `/dev/power`: `nvme_apst_ms=<0..60000>`: the drive drops to its deepest non-operational state
  after that many ms with no request (NVMe APST); 0 = off (the boot state).
- `powerlog` adds `[disk]`, `[disktrace]` (each trace line once) and `switch_ins` per pid, and writes
  its file once a minute (`flush_ms=60000`) so the recorder itself wakes the disk once a minute.
- `/dev/power` is a snapshot device: every read returns a fresh snapshot and never EOF, so do not `cat`
  it; read `/proc/power` instead.

`/var/log/powerlog/run-N.log`: one sample of all of the above plus every process's CPU time every 5 s
(format in `userspace/powerlog/src/lib.rs`). This is the ground truth; read it, never write it.

`/dev/power` knobs (one `key=value` per line):

| knob | range | what it does |
|---|---|---|
| `idlesleep=` | 0–100 ticks | idle cores may sleep up to N × 10 ms in one shot (0 = off) |
| `idlemwait=` | 0/1 | `mwait` instead of `hlt` when idle — **never set it: it spins the idle loop at 30 W on this CPU** |
| `idleio=` | 0–3 | read AMD C-state entry port n−1 before `hlt` (`cstate_io_base=`/`cstate_config=` in `/proc/power`) |
| `deadline_bsp=` | 0/1 | only core 0 wakes for sleeping threads' deadlines (the others stop waking every 10 ms) |
| `netpark_ms=` | 10–1000 | netpoll's idle park, never past the TCP stack's next timer |
| `pumppark_ms=` | 10–1000 | console pump's idle park after 2 s without input — **also the latency of the first key after a quiet spell** |
| `dim=` | 1–100 | panel dim factor — **leave at 100 during runs**; the panel is out of the score |

Known wakeup sources you should be able to find in the data: herd (PID 1) polls with a 10 ms
`nanosleep`; herdr's pane shells and pty threads each take ~0.6 % CPU while idle; the MT7925 wifi
station loop polls every 50 ms idle. If your attribution does not find these, it is wrong.

## What is already measured (2026-12-18, idle, herdr on, 8 threads, backlight 30 %)

| configuration | battery W | package W |
|---|---|---|
| all knobs off | 10.36 | 5.95 |
| `deadline_bsp=1` | 9.92 | 5.72 |
| + `idlesleep=100`, `netpark_ms=500`, `pumppark_ms=200` | 9.89 | 5.71 |
| + `idleio=1`, `2` or `3` | ~9.93 | 5.70 |

Interrupts fell from 11 800/s to 1 500/s with almost no change in package power: at idle the package
draws ~5.7 W **whatever the cores do**, and ~4.2 W goes elsewhere (panel, wifi, NVMe, memory). The
interesting question for your policy is therefore the *working* phase (a `cargo build`): how many cores,
how long, and what the idle floor costs while the agent waits on the model. Start from the
`deadline_bsp=1 idlesleep=100 netpark_ms=500 pumppark_ms=200` set, not from all-off.

## Tasks, in order

0. **The disk.** Every ext2 write goes to the drive inside the call (no write-back delay), so each
   log append is a wake. Measure before proposing a cure: from `[disktrace]`, which pids write, how
   often, and the distribution of gaps; then the battery cost of `nvme_apst_ms` on vs off (an A/B, 10+
   minutes a side). Then, in the simulator, replay the recorded trace against two hypothetical
   changes a human would implement — a write-back delay of N seconds (writes batched, reads unchanged)
   and klog/powerlog flushing every M seconds — and report how many drive wakes each leaves. The
   answer decides whether a "park the SSD, work from cache" mode is worth building; give the numbers,
   not a recommendation without them.

1. **`powerstat`** — attribution from `powerlog` runs (or live): per-process CPU share, the
   machine's average power, package vs *rest of platform* (battery − package), wakeups/s. Every number
   labelled **measured / counted / derived / attributed**, with an *unattributed* remainder.
2. **A simulator** in the library: given a recorded trace and a knob setting, predict average power and
   wakeups/s. Fit it on real A/B pairs (flip one knob, record 10+ minutes each side, after 2 minutes
   settling), and report its error on runs it was not fitted to. Package power is not additive: the
   deepest package state needs every core idle at once, so model that rather than assume a cost per
   wakeup. Host tests for the pure parts.
3. **The policy** in `powersaved`: choose the knobs from idle time, battery state and load (e.g. long
   parks and `idlesleep` while waiting on inference, back to responsive when a key arrives or a compile
   starts). Rank candidates in the simulator first; spend real runs only on the best two or three.

## Rules for claims

- A saving is a before/after on `powerlog` data, citing run ids and windows, with the energy over a
  **fixed window** (`E = E_busy + P_idle × (T_window − T_busy)`) so a faster compile is scored fairly.
- Responsiveness is measured beside the watts: first-key latency after a quiet spell, and compile
  time (`cargo build -p powersaved --release` clean and incremental) within ~10 % of the unrestricted
  setting. A policy that misses either fails, whatever it saves.
- Your own session is the "natural workload" sample: say so when you use it.
- Commit on a local branch `power-sol` in `/src/github.com/netoneko/akuma` (small commits, a message that
  says what was measured); do not push, rebase or amend. Keep a running log of results in
  `userspace/powersaved/EXPERIMENT_LOG.md`: run id, knobs, window, measured W, what you concluded.

## Done means

`powerstat` reports a labelled breakdown of a real run; the simulator's held-out error is stated;
`powersaved` applies a policy that beats the all-defaults baseline on the battery gauge over a fixed
window, with responsiveness inside the limits; and the log answers: at this policy, how many hours
does a 70 Wh charge last with one agent working?
