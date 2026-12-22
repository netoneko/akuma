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

## Timeline of the optimizations

Idle at the herdr console, backlight 30 %, entry 14 (8 threads), unless noted. Battery from the EC
(`power_mw`), package from RAPL; hours are 70 Wh divided by the battery figure. Each row is the change
on top of the rows above it that were kept. Details in the sections below.

| When | Change | Kernel | Battery | Package | Verdict |
|---|---|---|---|---|---|
| 12-18 | first reading, every knob off | `ad2f5c19` | 10.4 W (6.7 h) | 6.0 W | ~14 700 interrupts/s |
| 12-18 | `deadline_bsp=1`: only the boot CPU keeps the timer deadline | `fe384f0e` | 9.92 W | 5.72 W | **kept**: interrupts -82 % |
| 12-18 | `idlesleep`, `netpark_ms`, `pumppark_ms` | `fe384f0e` | 9.89 W | 5.71 W | no measurable gain |
| 12-18 | `idlemwait=1` | `fe384f0e` | 40 W | 30 W | broken: MWAIT returns at once |
| 12-18 | `idleio=1..3`, the C-state entry ports | `d498d42f` | 9.93 W | 5.70 W | no change |
| 12-18 | `aspm=l1` on the internal PCIe links | `a0aab9c6` | +0.22-0.44 W | -0.15 W | worse: keep the firmware's |
| 12-19 | NVMe APST at 100 ms, on at boot | `b7ecff6a` | -0.25-0.44 W | 5.76 W | **kept** (near the noise) |
| 12-19 | GFXOFF through the SMU | `c5b8778a` | 9.9-10.0 W | 5.73 W | no effect: no engine to gate |
| 12-19 | CPPC, EPP 255 / 128 / 0 | `95978e75` | 10.6 / 11.0 / 15.1 W | 5.7 / 6.4 / 9.4 W | legacy P-states are better |
| 12-19 | display stutter, boot watermarks | `6e55a016` | 9.32 W | 5.7 W | -0.6 W, but underflow |
| 12-19 | stutter on amdgpu's watermarks (`dcn_wm=linux`) | `49f406b5` | 9.23 W (7.6 h) | 5.75 W | panel went dark: not default |
| 12-19 | spare display pipes gated, raw SMU messages | `9d33b449` | -- | 5.7 W | no gain |
| 12-19 | **the SMU metrics table**: FCLK/MEMCLK pinned at 2000/1000 MHz at idle (Linux: 400/400) | `c4ea2ac9` | -- | -- | the cause found |
| 12-19 | fabric ceiling 400 MHz at idle (`fclk_max=`), with stutter and the display clock floor | `80442844` | ~5.4 W | 2.99 W | **kept**, socket 5.7 -> 2.7 W |
| 12-20 | ceiling opens only on sustained load (300 ms) | `d189c6fd` | (on AC) | 3.16 -> 2.70 W | **kept**: bursts held it open |
| 12-20 | three-step ladder, 400 / 1000 / 1200 MHz | `cc191586` | (on AC) | 2.70 W idle | **kept**: 4-core load 6.3 W socket vs 18.8 W |
| 12-20 | pipe 0 urgency (`TTU_DISABLE` cleared): stutter without a dark panel | `c71afcbc` | **5.0-5.1 W (13.9 h)** | 2.72 W | **kept**, the panel lit |

Pop!_OS on the same machine idles at 3.85-5.5 W at the battery with a 0.9 W package.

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

**Laptop, first reading** (kernel `ad2f5c19`, entry 14: 8 threads, no Bluetooth, backlight 30 %, all
knobs off, idle, 60 s, 47 % battery):

| | value | label |
|---|---|---|
| CPU package (RAPL) | **6.0 W** (359 J / 60 s) | measured |
| battery | 10.4 W (`power_mw`), ~9.6 W from `energy_now_mwh` (10 mWh steps) | measured |
| rest of platform | ~4.4 W | derived (battery − package) |
| interrupts | ~14 700 /s across 8 cores | counted |

An idle Zen 5 package should be well under 1 W; 6 W of package power at idle is where the battery goes.

**Laptop A/B, knobs added one at a time** (idle, herdr on the console, 60 s settle + 360 s window each,
2026-12-18, battery 44 % → 33 %):

| window | battery W | package W (RAPL) | interrupts/s | halted |
|---|---|---|---|---|
| A all off | 10.36 | 5.95 | 11 812 | 93.9 % |
| B + `deadline_bsp=1` | 9.92 | 5.72 | 2 132 | 97.6 % |
| C + `idlesleep=100` | 9.91 | 5.72 | 1 448 | 97.7 % |
| D + `netpark_ms=500 pumppark_ms=200` | 9.89 | 5.71 | 1 512 | 98.6 % |
| E + `idlemwait=1` | **40.04** | **29.97** | 1 959 | 14.9 % |

- `deadline_bsp` is worth ~0.45 W at the battery (−4 %) and removes 82 % of interrupts. The rest of
  the interrupt cut buys nothing measurable.
- **The package sits at 5.7 W with cores ~98 % halted.** Wakeups are not where the package power goes:
  `hlt` on this machine reaches a shallow state only. The next lever is the C-state the core enters,
  not how often it leaves it.
- **`idlemwait=1` is broken on this machine**: MWAIT returns at once, the idle loop spins (halted
  14.9 %) and the package draws 30 W. Turned off after the window; power back to ~11 W within a minute.
  Do not use it until the MWAIT path is understood (`MONITOR` address, the hint value, or
  `MWAITX`/firmware C-state setup).

**`idleio` (kernel `d498d42f`)**: the CPU reports `cstate_io_base=0x413`,
`cstate_config=0x4f82c58102a08912`. 30 s windows on top of the B–D set, battery 26 %:

| `idleio` | package mW | battery mW |
|---|---|---|
| 1 | 5 700 | 9 977 |
| 2 | 5 709 | 9 946 |
| 3 | 5 707 | 9 928 |
| 0 | 5 704 | 9 928 |

No action moves the package. Either `hlt` already reaches the state the firmware set up (CC6 is a
core state; the package floor is the SoC — display engine scanning the GOP framebuffer out of DRAM,
data fabric, memory PHY — which no core idle instruction touches), or the port read returns without
entering anything. A per-read TSC count would tell which; not done yet. The 5.7 W floor is not a
scheduler problem.

### Setup notes from the first boot

- herdr on the console: the console service is `/bin/sh` sourcing `/etc/console.rc`; a guarded block
  there `exec`s `/bin/herdr` when `/etc/console.herdr` exists (an exported marker stops herdr's panes,
  which source the same file, from nesting). `console.rc.bak-power` is the original.
- Running `herd` with no arguments starts a **second supervisor** (no argument means `daemon`); killed by
  SIGPIPE, it left a duplicate `klogd`, `powersaved` and `backlight-cap` behind. Killed, they stay as
  zombies with parent 0: nothing reaps an orphan on amd64. Harmless here; a kernel gap worth fixing.


### The block cache and Codex (2026-12-18 evening)

Sol's disk captures showed the ext2 block cache full and 84-88 % hits during its run, with
6,000-12,000 SSD reads per 2 minutes. The cache was 256 MB: amd64 caps it at a quarter of the
kernel heap, which is a fixed 1 GiB on the yoga. Two files the workload keeps loading do not fit:
`/usr/local/bin/codex` is 314 MB, and every `rustc` maps `libLLVM` (191 MB) plus
`librustc_driver` (72 MB). Akuma's `execve` reads a binary whole through the cache, and Codex
starts helpers from its own binary all session long.

`/root/cache-exp.sh` on the yoga: four clean rebuilds of six crates' host tests (`cargo test
--no-run`, about 16 s each), then twice `codex --version` followed by a rebuild. Per step,
SSD reads / cache misses:

| Step | 256 MB (default) | 1 GiB (`fscache_mb=1024`) |
|---|---|---|
| Clean build, warm | 0-6 / 0-14 | 0-2 / 0-8 |
| `codex --version`, second launch | 5,092 / 77,125 | **0 / 0** |
| Rebuild after a Codex launch | 2,122 / 10,878 | **0 / 0** |
| Cache in use at the end | 256 MB, full | 703 MB of 1,024 |

The builds fit either way; each Codex launch at 256 MB re-read ~300 MB from the SSD and pushed
the build's files out. With `fscache_mb=1024` (heap 1,792 MiB: the 768 MiB the rest of the kernel
gets by default, plus the cache) both stay. Entry 14 now boots with `fscache_mb=1024`. What a
cache that holds the workload does to the SSD's idle time and to the battery is the next
measurement.

## APST with a quiet drive (2026-12-18, evening)

Repeated after `klogd` stopped writing every 2 s (`4ea51eeb`, `flush_ms=60000`): idle box, herdr on the
console, backlight 30 %, smp=8, the 1 GiB cache, on battery. A/B/A/B, 165 s each after a 15 s settle,
run on the yoga so no ssh traffic fell inside a phase; battery power from `energy_now_mwh` (1 mWh
resolution, ~0.2 % of a phase), package from `pkg_energy_uj`.

| `nvme_apst_ms` | battery | package | disk writes |
|---|---|---|---|
| 0 | 10,472 mW | 5,798 mW | 141 |
| 100 | 10,036 mW | 5,773 mW | 118 |
| 0 | 10,255 mW | 5,765 mW | 118 |
| 100 | 10,254 mW | 5,778 mW | 118 |

Mean off 10,364 mW, mean on 10,145 mW: -219 mW, but two phases of the same setting differ by up to
217 mW and the last pair is equal, so APST's effect is inside the noise. That fits the drive's own
table: its operational states idle at 150 mW and PS4 at 5 mW, so the most APST can save is ~0.15 W.
The package stayed at 5.8 W throughout: the drive is not where the idle watts are.

The model (`powerstat RUN model`, `userspace/powersaved`, on `/var/log/powerlog/run-10.log` copied
read-only from p5) fitted two ways, 15 s settle skipped:

| fit (A vs B) | held out | APST on vs off | held-out error |
|---|---|---|---|
| off 685.7–830.7 s vs on 845.8–1010.8 s | off 1025.9–1190.9 s | 9.98 vs 10.40 W (-0.42 W) | -0.05 W (0.5 %) |
| off 1025.9–1190.9 s vs on 1206.0–1371.0 s | on 845.8–1010.8 s | 10.21 vs 10.45 W (-0.25 W) | +0.23 W (2.3 %) |

The first window as recorded was refused as mixed: `powersaved policy=trial` set `deadline_bsp=0`
from 660 to 680 s, when the ssh session that ran the A/B started. Both fits put the saving in the
package-excluded "rest" (package 5.77 vs 5.78 W). 0.25-0.42 W is more than the drive's own table
allows (~0.15 W), so either "rest" drifts over 12 minutes on a discharging pack or the drive's
non-operational state lets more than the drive sleep. PCIe ASPM (`aspm=`, `a0aab9c6`) is the
candidate for the second, so the next run measures `aspm` and APST together, longer.

## PCIe ASPM (2026-12-18, night, kernel `a0aab9c6`)

The boot listing (`aspm <supported> on <enabled>`) shows the firmware already has L1 on both ends of
the NVMe link (00:02.1 -> bf:00.0) and the MT7925 link (00:02.3 -> c0:00.0). Off: the internal links
under 00:08.1/.2/.3 (GPU c1:00.0 and its audio/PSP/xHCI/ACP functions, c2:00.x, the xHCI and USB4
controllers c3:00.x), all of which support L0s+L1. No function offers clock power management.
`aspm=l1` therefore changes only the internal links. Idle, battery 61 %, 165 s phases after a 15 s
settle, run on the yoga:

| setting | battery | package |
|---|---|---|
| `aspm=boot` | 10,254 mW | 5,941 mW |
| `aspm=l1` | 10,690 mW | 5,896 mW |
| `aspm=boot` | 10,255 mW | 5,909 mW |
| `aspm=l1` | 10,472 mW | 5,751 mW |
| `aspm=boot`, `nvme_apst_ms=100` | 9,818 mW | 5,762 mW |
| `aspm=l1`, `nvme_apst_ms=100` | 10,254 mW | 5,747 mW |

Every `l1` phase is above the `boot` phase beside it (+0.22 to +0.44 W at the battery) while the
package falls a little (up to -0.15 W): L1 on the internal links costs power outside the package.
A plausible cause, not verified: with no GPU driver the display engine scans the GOP framebuffer out
continuously, so the GPU link cycles in and out of L1. **Keep `aspm=boot`.** APST with the firmware
ASPM read 9.82 W against 10.25 W in both earlier `boot` phases (-0.44 W), within the model's
0.25-0.42 W from run 10; one phase, but the third reading in the same direction.

**APST on at boot (2026-12-19).** Herd's oneshot `nvme-apst` (`overlays/yoga7/rootfs/etc/herd/enabled/`,
script `/etc/yoga7/nvme-apst.sh`) writes `nvme_apst_ms=` from `/etc/yoga7/nvme_apst_ms` (100); entry 14
names it explicitly, the everyday entries get it from `enabled/`. The kernel's boot state stays off.

## Pop on the same machine (2026-12-19)

Linux 7.2 (Pop, COSMIC) on battery, screen on, panel **brighter** than Akuma's 30 % (amdgpu 140000/400000),
the user working in a terminal: `power_now` averaged **5.5 W** over 20 s, and powertop read **3.85 W**
with ~1,700 wakeups/s and 13 % CPU. Akuma idles at ~9.8-10.3 W with far fewer wakeups, so the
~4.5-6 W gap is device and display power management, not CPU activity. What Linux has that Akuma lacks:

| Function | Linux | Akuma |
|---|---|---|
| eDP panel | amdgpu, PSR active (`psr_state` 6): the panel refreshes itself, the display engine stops fetching | GOP framebuffer scanned out continuously |
| xHCI c1:00.4 (camera only) | runtime-suspended, D3cold | firmware state |
| xHCI c3:00.3, c3:00.4 (Type-C ports, nothing plugged) | D3cold | firmware state |
| xHCI c3:00.0 (Bluetooth `0489:e111`) | D0 | D0 when `bt` |
| USB4 c3:00.5/.6 | D0 (thunderbolt driver, routers active) | no driver |
| HDMI audio c1:00.1 | D3cold | firmware state |
| NPU c2:00.1 | D3hot | firmware state |
| Root port 00:01.2 (USB4 PCIe tunnel, `HotPlug+`) | D3cold | firmware state |

Bus map: usb1 = c1:00.4 (Integrated Camera `30c9:011c`), usb2/3 = c3:00.0, usb4/5 = c3:00.3,
usb6/7 = c3:00.4. 00:01.1/.2 are not empty slots but the USB4 controllers' PCIe tunnel ports
(bus ranges 01-5f, 60-be). The `amd_pmc` SMU idle mask read `0xffce9add`; its `smu_fw_info` active-time
counters are per s0i3 entry, so they say nothing about screen-on idle. Linux kept USB4 in D0, so USB4
is not needed for Linux's figure. Keyboard and touchpad are not on USB (i8042 and I²C-HID).

Package (RAPL `package-0`: the whole processor die - cores, GPU, display engine, memory controller,
fabric) on Pop: **0.9 W** at rest against Akuma's 5.7 W, so ~4.8 W of the ~6.6 W gap is inside the
die. Pop uses `amd-pstate-epp` (`balance_performance`, idle cores at 619 MHz) and spends most idle time
in ACPI C3 (I/O port 0x415, CC6). 15 s A/B windows, each reverted, with the user at the laptop (noisy):

| Pop window | package mW | battery mW |
|---|---|---|
| base | 2 662 / 1 344 / 1 380 / 1 194 | 3 572 / 4 501 / 4 420 / 3 491 |
| C2/C3 disabled (C1 only, like Akuma's `hlt`) | 3 016 | 5 116 |
| EPP `performance` | 1 802 | 4 295 |
| `disallow_edp_enter_psr` (PSR off) | 818 | 3 734 |

Even C1-only Linux stays near 3 W, well under Akuma's 5.7 W, so the idle instruction is not the whole
story. The PSR window is inside the noise; repeat it with nobody touching the machine. Next suspects
for the die: the GPU's graphics engine left ungated without a driver (only the driver asks the SMU
for GFXOFF), core clocks and voltage with no CPPC request, and the C-state the cores actually reach.

## GFXOFF, CPPC and display stutter (2026-12-19, entry 15 jobs)

Unattended runs on entry 15 (`overlays/yoga7/jobs/`), nobody at the laptop, backlight 30 %, 150 s
windows after a 120 s settle and 20 s after each change. Package from RAPL energy, battery from the EC.

**GFXOFF** (`gfxoff=`, SMU message through `akuma-amdgpu`, kernel `c5b8778a`): accepted by the
firmware, no effect. Two rounds each way, 5.73-5.76 W package and 9.9-10.0 W battery either side. With
no graphics driver the graphics engine is presumably never brought up, so there is nothing to gate.

**CPPC** (`epp=`, same run): the firmware's legacy P-states are already as frugal as CPPC's most
efficient preference.

| Window | package | battery |
|---|---|---|
| CPPC off (legacy P-states) | 5.72-5.76 W | 9.9-10.0 W |
| EPP 255 | 5.69-5.71 W | 10.56 W |
| EPP 128 | 6.38-6.41 W | 10.95-11.2 W |
| EPP 0 | 9.44 W | 15.1 W |

CPPC stays off by default.

**The display engine (DCN 3.6).** `akuma_amdgpu::dcn36::SURVEY` is read at boot under Akuma and by
`overlays/yoga7/dcn-survey.py` under Pop. Same OTG timing (2079x1235 total, 1920x1200). The differences:

| Register | Pop (amdgpu) | Akuma (boot firmware) |
|---|---|---|
| `DCHUBBUB_ARB_DRAM_STATE_CNTL` | `0x20001000` | `0x20001002`: self-refresh forced off |
| `DOMAIN1-3,16_PG_STATUS` | `0x80000000` (gated) | `0x10000000`: spare pipes powered |
| `ARB_SAT_LEVEL` | `0x5a0` | `0xffffffff` |
| SR enter / exit watermark (set A) | `0x388` / `0x358` | `0x19b` / `0x153` |
| `HUBP0_DCHUBP_CNTL` | `0x000e0400` | `0x000f1002` (`TTU_DISABLE`) |
| `DMCUB_CNTL` | `0x000900c6` | `0x001900c6` (`PWAIT_MODE_STATUS`) |

**Stutter** (`stutter=`, kernel `6e55a016`, boot watermarks): -0.6 W at the battery in all three
rounds (9.32-9.36 W on, 9.91-9.94 W off) while the package moved ~50 mW, so the saving is the DRAM.
Pipe 0's sticky underflow flag set.

**Stutter on amdgpu's watermarks** (`dcn_wm=linux`, kernel `49f406b5`; underflow cleared at each change):

| Window | stutter | package | battery | underflow |
|---|---|---|---|---|
| boot watermarks | off | 5.72 W | 9.94 W | 0 |
| amdgpu watermarks | off | 5.75 W | 9.92 W | 0 |
| amdgpu watermarks (x2) | on | 5.75 W | **9.23-9.25 W** | 0 |
| amdgpu watermarks (x2) | off | 5.72-5.75 W | 9.90 W | 0 |

**9.23 W was the lowest battery reading at this point** (~7.6 h from 70 Wh; see § The fabric clock for 5.4 W). It is not the default:
the user saw the screen dark during the final stutter-on window (around 15:29 UTC) with the backlight
reported on and no underflow. (Resolved 2026-12-20: pipe 0 had no urgency, `YOGA7_STUTTER_BLACKOUT.md`.)

The package floor is still 5.7 W under every setting tried; Pop's is 0.9 W. Open leads inside the die:
the spare display pipes left powered, and the display idle states (IPS/Z-states) that DMCUB firmware
drives under Linux.

## The fabric clock (2026-12-19, evening; kernel `80442844`)

**The package gap is the fabric and memory clocks, not the CPU or the display engine.** The power
firmware's own metrics table (`smu_metrics=1`: `SmuMetrics_t`, copied into a VRAM page, see
`akuma_amdgpu::metrics`) at idle under Akuma: socket 5.72 W, all cores **0.12 W**, FCLK **2000** and
MEMCLK **1000 MHz** (their top levels), SOCCLK 600, DRAM reads 563 MB/s (the display scanning out).
amdgpu's `pp_dpm_*` under Pop at idle: FCLK **400**, MEMCLK **400**, SOCCLK 600, with the same SMC
feature mask (`0x0677f1f2ebfbf7fd`).

Without a graphics driver the firmware runs FCLK at its top level whenever it is allowed to; under
load it does scale (1714-1873 MHz under `dd`). What brings it down, found by bisecting raw messages
(`smu=p|d:<msg>:<arg>`):

1. Display stutter on (`dcn_wm=linux`, `stutter=1`). **Correction 2026-12-22:** not needed. With stutter off,
   steps 2-3 alone reach FCLK/MEMCLK 400/400 (socket 2.73 W); `YOGA7_STUTTER_DCFCLK_FLICKER.md`.
2. A display-clock floor message: display mailbox `SetHardMinDcfclkByFreq` (`dcfclk_min=200`). On a
   fresh boot the firmware clamps it to 960 MHz and nothing moves, but without it step 3 is
   accepted and ignored.
3. A fabric ceiling: PPSMC `SetSoftMaxFclkByFreq` (`fclk_max=`).

Socket power at idle by ceiling (stutter on, floor sent):

| `fclk_max` | FCLK / MEMCLK | socket |
|---|---|---|
| 400 | 400 / 400 | **2.70 W** |
| 1000 | 1000 / 800 | 3.88 W |
| 1200 | 1195 / 995 | 4.64 W |
| 1400 | 1394 / 998 | 4.78 W |
| 1600 | 1595 / 999 | 4.91 W |
| none (2000) | 1994 / 1000 | 5.65 W |

Tried and without effect on FCLK: PPSMC FCLK/SOCCLK hard and soft minimums, the C-state entry ports
(`idleio=1..3`), a one-set watermark-ranges table upload (`dcn_wm_ranges=1`), power-gating the three
spare display pipes (`dcn_pipes=gate`; they reach amdgpu's gated state, the package does not move).

**Now the default on entry 14:** `display-power` sets steps 1-2 at boot, and `powersaved`
(`policy=trial`) sets the ceiling per 100 ms lap from the busy fraction: open (2000) at >= 8 %
aggregate busy, about two-thirds of one core of eight; closed (400) after 2 s below 5 % (idle
measures 2.6 %). Measured: idle 120 s, package 2.99 W (RAPL), **battery 5.39 W** (from ~9.9 W at the
start of the day), no underflow; under `dd` the ceiling opens within a lap and closes 3 s after.
The screen stayed normal with the floor and stutter on (user, 2026-12-19). Not yet measured:
interactive performance with the ceiling closing between bursts, and a long unattended A/B.

**Deployed fresh, 2026-12-20 (kernel `a9699788`, entry 14, untouched after boot, on AC).** The
ceiling engages by itself; the floor reads back as 960 MHz (the firmware's clamp) and still
suffices. First 10-minute idle: package 3.16 W, FCLK averaging 1015 MHz although the ceiling read
closed in 18 of 20 samples. At 2 s grain the cause showed: a periodic burst pushed one 100 ms lap
over 8 % about every 10 s, which opened the ceiling, and the 2 s close dwell plus the firmware's
ramp-down held the fabric high for ~4 s each time. `powersaved` `d189c6fd` opens it only after 3
consecutive busy laps (300 ms) or at once at >= 50 %. Second 10-minute idle: **package 2.70 W
(RAPL), socket 2.70 W, FCLK 400 in 20 of 20 samples**, no underflow; under 4x `dd` the ceiling is
open within 1 s (FCLK 1752 MHz at 3 s) and closed again 4 s after.

### The fabric ladder (2026-12-20)

Why the open ceiling cost so much under load: left alone, the firmware jumps to its top fabric
levels (1300-1800 MHz) for any load, and that buys nothing below memory saturation. A fixed `dd`
workload at each ceiling, `powersaved` stopped (4M blocks stay in cache, 64M blocks stream DRAM):

| ceiling -> FCLK / MEMCLK | cpu x1 | cpu x4 | mem x1 | mem x4 | socket, cpu x4 |
|---|---|---|---|---|---|
| 2000 -> 1300-1800 / ~950 | 2.49 s | 6.23 s | 2.67 s | 5.39 s | 18.8 W |
| 1600 -> 1340-1600 / ~990 | 2.20 s | 6.34 s | 2.53 s | 5.47 s | 19.6 W |
| 1200 -> 1200 / 1000 | 2.10 s | 6.42 s | 2.62 s | 5.60 s | 20.7 W |
| 800 or 600 -> 1000 / 800 | 2.87 s | 6.07-6.70 s | 2.72-3.09 s | 5.88 s | 10.8-11.6 W |
| 400 -> 400 / 400 | 2.21 s | 10.33 s | 5.34 s | 10.27 s | 17.1 W |

The firmware's levels: 400, 1000 (anything from 600 to 1000 asked), 1200, ..., 2000. At 1000 MHz
4-core work is as fast at ~8 W less; 1200 matches no ceiling within 4 % everywhere; 400 nearly
doubles multi-core and memory times. DRAM traffic at 1000 MHz: 9 GB/s for 4-core compute, 17-20
GB/s memory-bound.

**`powersaved` now runs a ladder** (`policy::Fabric`): 400 idle; 1000 on sustained CPU load (3
laps >= 8 % or one >= 50 %); 1200 when DRAM traffic (the firmware's counter, sampled with
`smu_metrics=1` only while open) stays >= 14 GB/s for 3 laps, back to 1000 below 8 GB/s for 2 s;
closed after 2 s quiet. Under it: cpu x1 2.02 s, cpu x4 7.10 s at **6.3 W** socket (vs 6.23 s at
18.8 W uncapped), mem x1 3.42 s (it did not widen inside a 3 s job), mem x4 5.60 s at 1200;
closed again 6 s after. Short jobs pay the 300 ms opening dwell.

**The dark panel with stutter on is fixed** (`YOGA7_STUTTER_BLACKOUT.md`): pipe 0 ran without urgency
(`TTU_DISABLE`), so with self-refresh allowed its scanout froze. With the fix, unplugged at idle the
battery read **5.0-5.1 W** (package 2.72 W, FCLK/MEMCLK 400/400, backlight 30 %, the panel lit).

An unexplained reset (2026-12-20 14:11): during the first run of this sweep (ascending from 400,
4 x cpu at the 400 cap, an `smu_metrics=1` mid-run), the machine reset to Pop; reset reason
`0x00200800` (bit 21 new; Akuma's own reboots are `0x00080800`, the 0xCF9 write; no watchdog,
sync-flood or thermal bit), no panic in the last flushed log. The full sweep, 400 included, then
ran clean. Not reproduced.

Leads from Sol's research brief (OpenBSD amdgpu, FreeBSD amdsmu; no GPL read) are in the session
scratch report: the display mailbox's message set (`dcn35_smu.c`), `AllowZstatesEntry` masks, and
that full display IPS needs DMCUB firmware.

## Background

- `docs/reference/subsystems/power.md` — `/proc/power`, the ledger, `idlesleep`.
- `docs/archive/AKUMA_ACPI_POWER.md`, `docs/archive/AKUMA_YOGA7_MORE_IMPROVEMENTS.md` — the battery decode.
- `overlays/yoga7/README.md` — boot entries and `cycle.py`.
