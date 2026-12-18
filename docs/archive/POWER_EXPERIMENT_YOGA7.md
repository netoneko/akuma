# Power experiment on yoga7: hours of agent-assisted development per charge (2026-12-18)

Status: **running.** Kernel instrumentation and controls landed; the first measured runs are below
as they come in. This page is the experiment's record: question, method, what the kernel provides,
what was found, and the numbers.

## The question

How many hours can one coding agent (codex, model Sol) work on one task in a café, on Akuma running
natively on the Lenovo Yoga Slim 7 (Ryzen AI 7 445, Zen 5, 12 threads, 70 Wh pack), before the
battery is empty? **And how high can that number be pushed** without hurting responsiveness or
compile times much?

The workload is the agent's own: a single codex session improving `userspace/powersaved`,
with compile bursts (`cargo build` on the box) between long waits for remote inference. The agent
is also the experimenter: it reads its own measurements and changes the power policy, under the
rules in § Guardrails.

## Where it started

Measured on battery, 2026-12-18, kernel `4bb0f6a5`, all 12 threads, Bluetooth on, herdr with four idle
panes, no agent running:

| what | value | label |
|---|---|---|
| `power_mw` (EC gauge) | 10 672 – 11 034 mW | measured |
| panel | backlight 60 % × dim 10 % (powersaved's idle staircase) ≈ 6 % | measured |
| pack | `energy_full_mwh=70000`, 75 % at the time | measured |
| runtime at that draw | 70 Wh / 10.7 W ≈ **6.5 h** from full | estimate |

The panel was nearly dark, so the ~10.7 W is platform and CPU, not the screen.

## What was found before any change

1. **Every idle core wakes at the machine-wide earliest deadline.** `lapic::arm_deadline` and
   `arm_idle_shot` both use `akuma_threading::earliest_wake_time()`, which scans every parked thread. The
   console pump and netpoll each park for one 10 ms tick, so **all idle cores woke every 10 ms**
   (~100 wakes/s each, ~1 200/s across 12 threads), and `idlesleep`'s long shot could never be longer
   than that deadline either. Only one core needs to wake to ready a sleeper.
2. **The kernel's own loops wake on a timer whether or not there is work**: the console pump (one tick,
   which also polls the touchpad and the EC) and netpoll (one tick) park 10 ms; the touchpad polls every
   16 ms idle, the MT7925 station loop every 2 ms active / 50 ms idle. Keyboard and touchpad have no IRQ
   on this machine; received frames already ring netpoll's doorbell and socket calls already poll the
   stack inline, so netpoll's tick only serves smoltcp's own timers.
3. **`/proc/stat`'s per-core numbers moved backwards** (cpu4 busy fell between two samples): each
   thread's whole CPU time was billed to the core it last ran on, so a migrating thread moved its history
   between cores. Meanwhile the kernel already timed every halt per core (`sched::HALT_TSC`).
4. **herd (PID 1) polls with a 10 ms `nanosleep`** — ~100 syscalls/s on an idle box (`[PSTATS]`), a
   deadline every 10 ms that keeps core 0 waking even with every kernel knob on.
5. **`/dev/power` hung a batched write**: busybox `printf 'a\nb\n' > /dev/power` sends its trailing
   newline as a write of its own; `dev_write` answered a whitespace-only write with 0 and the writer
   retried forever. Fixed with the knobs (every byte is consumed).
6. In a live sample each of herdr's four pane shells and pty threads took ~0.6 % CPU steadily while idle,
   and `bt auto` about the same — both worth attributing.

## What the kernel provides now

All runtime, all off/unchanged by default, so a fresh boot behaves as before until something writes
`/dev/power`. Parsing is `akuma_power::ctl` (host-tested); each knob is echoed in `/proc/power` so a log
records which configuration every sample was taken under.

| `/dev/power` line | range | effect |
|---|---|---|
| `idlesleep=<ticks>` | 0–100 | idle wake budget ceiling (0 = off); was boot-only (`idlesleep=`) |
| `idlemwait=0\|1` | | `mwait` instead of `hlt` in the idle bracket (refused without MONITOR) |
| `deadline_bsp=0\|1` | | 1: only the boot core times parked deadlines; it readies the sleepers and kicks a halted core when it readied more than one (finding 1) |
| `netpark_ms=<ms>` | 10–1000 | longest idle netpoll park, never past smoltcp's next timer (`smoltcp_net::poll_delay_us`) |
| `pumppark_ms=<ms>` | 10–1000 | longest idle console-pump park once input has been quiet 2 s; any key or touch returns it to one tick; the pump registers as the console channel's reader first, so program output wakes it |

Counters, cumulative since boot:

| where | line | source |
|---|---|---|
| `/proc/power` | `pkg_energy_uj=` | CPU package energy, AMD RAPL (`PKG_ENERGY_STAT`, `akuma_power::rapl`); bare-metal AMD family ≥ 17h only |
| `/proc/power` | `halted_ms=`, `cpu_irqs=`, `online_cpus=` | summed halt time, timer ticks + wake IPIs, cores |
| `/proc/stat` | `cpuN` idle/busy, `intr` | per-core halted time and interrupts (a `CoreCounters` hook amd64 registers; finding 3) |

`powerlog` (`userspace/powerlog`, herd service `available/powerlog.conf`) appends one sample of all of
that plus every process's `utime` every 5 s to `/var/log/powerlog/run-N.log`. It is a separate package
on purpose: `powersaved` is the code under experiment, and the ground truth must not move when it does.

## Method

**Boot**: GRUB entry 14, `smp=8` (the first 8 logical CPUs in MADT order), no Bluetooth (`bt` dropped
from the kernel line and `bt auto` from the service list), herdr, wifi, sshd, powersaved held flat
(`stage=1:100`, never dims), backlight 30 % at boot, `powerlog`. Battery only.

**Labels** — every number in a result is one of:

- **measured**: the battery gauge (`energy_now_mwh` differences, `power_mw`), RAPL package energy,
  wall-clock compile time;
- **counted**: halts, interrupts, per-core halted time, per-process CPU time;
- **derived**: arithmetic on measured values, e.g. *rest of platform* = battery − CPU package;
- **estimated / attributed**: anything from a model — per-process or per-component shares, projected
  runtime. Shown beside an *unattributed* remainder; never summed to the battery as if measured.

**Runs**: idle windows of 20 min (first 5 min after boot or a change discarded); repeatable compiles
(`powersaved` clean and incremental, fixed tree, warm cache, ≥ 5 runs each); natural sessions (the
agent at work), tagged by phase (waiting on inference / running a tool / compiling / human idle).
Energy is compared over **fixed windows**, `E = E_compile + P_idle · (T_window − T_compile)`, so a
faster compile that leaves the machine idling is scored fairly; the race-vs-throttle question is run
before and after the idle fixes, because the answer depends on what idle costs.

**The answer**: `hours = energy_full × usable fraction / P_avg`, with `P_avg = Σ share_phase ·
P_phase` from natural sessions; at least one full discharge to check it.

## The agent's part (Sol)

Allowed to change `userspace/powersaved/` only (both its binaries and its library); not the kernel,
not `powerlog`. Tasks:

1. **Attribution** (`powerstat`, a second binary in the same package): per-process shares from
   `powerlog` data, labelled as above.
2. **A policy simulator** in `powersaved`'s library: replay recorded runs, predict watts and wakeups
   for a candidate setting of the knobs, fitted on real A/B pairs and judged by its error on runs it was
   not fitted to. It ranks candidates so real runs go to the best two or three; it is trusted only while
   its held-out error stays within a few percent. Package power is not additive — the deepest package
   state needs every core idle at once — so the model has to learn that, not assume it.
3. **The policy**: `powersaved` drives the knobs from idle time, battery state and load.

## Guardrails

- The panel stays out of the score: brightness fixed, `dim=` off during runs.
- Controlled runs are scheduled the same way every time, not by the agent; its own session is the
  natural-session sample and is labelled so.
- A claimed saving cites run ids and a before/after from `powerlog`; we review it before the next round.
- Responsiveness is a hard requirement measured beside the watts (first-key latency after a quiet spell
  is bounded by `pumppark_ms`; compile time within ~10 % of unrestricted).
- No GPL/LGPL source is read for any of it (CLAUDE.md); AMD's PPR, the ACPI spec and observing Linux on
  the same machine are fine.

## Next levers (not built yet)

- Core parking: a core leaves the scheduler's eligible set (no new work placed on it) and sleeps
  without a tick; a fast in-kernel unpark when runnable threads exceed active cores. Pinning processes to
  cores to make shrinking back easier is a later refinement.
- Per-thread wake counts in `/proc/<pid>/status` (attribution of wakeups, not just CPU time).
- CPPC (EPP, min/max performance) and deeper C-states (`CstBaseAddr` I/O C2/CC6), MT7925 802.11
  power save, keyboard/touchpad interrupts instead of polling.

## Results

**KVM smoke (not the laptop)**, 4 vCPUs idle, `cpu_irqs` over 10 s, 2026-12-18:

| knobs | interrupts/s |
|---|---|
| all off (today's behaviour) | 1 602 |
| `deadline_bsp=1` | 892 |
| + `idlesleep=100` | 632 |
| + `netpark_ms=500 pumppark_ms=200` | 621 |

Counted, not measured power: it shows the deadline herd is real (−44 % from one knob) and that the parks
alone do little while herd's 10 ms poll still sets a deadline every tick. Laptop runs follow.

## Background

- `docs/reference/subsystems/power.md` — `/proc/power`, the ledger, `idlesleep`.
- `docs/archive/AKUMA_ACPI_POWER.md`, `docs/archive/AKUMA_YOGA7_MORE_IMPROVEMENTS.md` — the battery decode.
- `overlays/yoga7/README.md` — boot entries and `cycle.py`.
