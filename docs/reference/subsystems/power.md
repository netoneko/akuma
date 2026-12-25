# Power (amd64): `/proc/power`, the energy ledger, and the idle wake budget

Stability grade: **A-** — the battery decode is metal-verified against Linux
field-for-field (2026-10-15: `percent` 98 = 98, `voltage_mv` 12876 = 12876000,
`energy_now_mwh` 52480 = 52480000, `power_mw` 0 = 0, on AC); the ledger and
the idle knobs are QEMU-verified (2026-10-15). The metal A/B that decides the
`idlesleep` default has not run yet, and the budget does not yet reach
`allow_tick` — see the caveat at the end.

## `/proc/power`

`key=value` lines, units in the key, shaped like Linux's `power_supply`
uevent. Three sources, selected at boot:

| `source=` | selected by | what |
|---|---|---|
| `none` | default | no EC window found — a desktop or a VM. `ac=unknown`, `battery=0` |
| `ec` | the DSDT's `ERAM` region, or `ecram=0x<pa>` | the laptop's embedded controller, mapped uncached, read byte-wide |
| `ec` | failing that, an `EMMT` `SystemMemory` region | the EC's 4 KiB mirror page, read through its header's section offsets (`akuma_power::ecmm`; Yoga Slim 7) |
| `sim` | `powersim` | `akuma_power::sim`: a 120 s discharge/charge cycle in real EC bytes, for machines with no battery |

Decode, render and integration live in `akuma-power`
(`#![forbid(unsafe_code)]`, no allocation, host-tested against bytes measured
on the real machine); `crates/akuma-kernel-amd64/src/power.rs` is only the physmap scan, the
device mapping and the volatile reads. The field map and its Linux ground
truth: [`archive/AKUMA_ACPI_POWER.md`](../../archive/AKUMA_ACPI_POWER.md).

Two layouts, one `Reading`. `ec` is a fixed block at `ERAM + 0x80` (the IdeaPad).
`ecmm` is a page whose header (`ENVS` at +0x10, `ETBY` at +0x12) locates the battery block
(`ETBY + 0x40`) and the AC bit (`ENVS + 0xA3` bit 7); the header is reread on every sample and
not followed when it points outside the page. **Only a `SystemMemory` region is a window**:
an `ERAM` in EmbeddedControl space (the yoga7's) is the EC's port-0x62/0x66 address space and
is never mapped. Field map and Linux ground truth for the second layout:
[`archive/AKUMA_YOGA7_MORE_IMPROVEMENTS.md`](../../archive/AKUMA_YOGA7_MORE_IMPROVEMENTS.md) §1.

`energy_mwh=` is the running total the **ledger** integrates
(`crates/akuma-power/src/ledger.rs`). It accumulates between reads — the
renderer is the sampler, so an unread file costs and integrates nothing, and a
reader wanting resolution reads more often (the rio panel's once a second is
plenty). Only valid samples integrate; an EC glitch pauses the total instead
of inventing energy. On AC at BTST 0 the pack's own power is near zero and the
number honestly says so — it answers "how much came out of the pack", which is
what a before/after power comparison reads.

With an amdgpu power driver, `echo smu_metrics=1 > /dev/power` copies the power firmware's
metrics table (`akuma_amdgpu::metrics`, `SmuMetrics_t`) and `/proc/power` gains `smu_metrics=`
(clocks, package power, DRAM traffic), `smu_core_c0=` and `smu_thermal=`:

```
smu_thermal=soc_c:45.62 gfx_c:45.50 skin_c:0.00 core_max_c:50.88 stapm:51 throttle:prochot:0,spl:0,fppt:0,sppt:0,thm_core:0,thm_gfx:0,thm_soc:0
```

Temperatures are degrees C as the firmware measures them (`core_max_c`: the hottest of eight
cores). `skin_c` is 0 on the yoga7, whose firmware reports no skin sensor. `stapm` is the
sustained power limit in force, in watts (the header's "mW" does not match the value). The
throttle counters only grow; a sample's throttling is its difference from the previous one.
The copy is as fresh as the last `smu_metrics=1` (`powersaved` sends one a second while busy).
The file renders into a static 2 KiB buffer (`akuma-vfs-glue` `POWER_BUF`); a render past it is
cut short, so keep new lines compact. Behaviour under sustained full load:
[`archive/YOGA7_THERMAL_RUN.md`](../../archive/YOGA7_THERMAL_RUN.md).

### Thermal levers: the CPPC cap and the fans

- **`cppc_max=<0..=255>`** caps every core's CPPC request at that performance level, in the same
  units as `cppc_caps=` (`akuma_cppc_amd64::Request::capped`; `0` removes the cap). It is applied
  with `epp=`'s preference, each core from its own idle loop, and `/proc/power` reports it as
  `cppc_max=`. **`epp=` does not lower power under full load** (there is no idle to trade); the cap
  does. powersaved's `policy=max` (on the charger) writes `cppc_max=160`: on the yoga7, 12-thread
  prefill then draws ~37 W instead of 42 W, for 5 % of its throughput.
- **Fans**, where the EC has the `ecmm` layout: `fans=1` asks the EC for both speeds and
  `/proc/power` gains `fans_rpm=<fan1>/<fan2>`; `fan_rpm=<n>` holds both fans at `n` rpm and
  `fan_rpm=0` hands them back to the EC's own curve. Both go through the EC's command mailbox at
  `base + EMCD` (`akuma_power::ecmm::mailbox`, the DSDT's `ERCD`), command `0x46` as the firmware's
  own WMI code sends it. **The EC's curve tops out near 4300 rpm under any load**; full speed is
  reached only by a target. The firmware reports 5700 / 5400 rpm as the fans' maximums (Lenovo
  publishes no figure); the EC accepts more, and nothing should send it.
- **powersaved's fan rule**, on every policy: full speed (5700) once the hottest core reaches
  87 °C; back to the EC's curve under 75 °C, and not before 20 s have passed since the last hot
  lap. The hottest core swings 10-15 °C within seconds under load, so a temperature gap alone
  flaps the fans. powersaved also refreshes `smu_thermal=` and `fans_rpm=` every lap, which is
  what `/bin/powerbar` (herdr's bar line) reads.

## The idle wake budget (`idlesleep`)

An idle amd64 core wakes every periodic tick (10 ms) and, finding nothing,
halts again. `idlesleep` lets `sched::idle_loop` replace a run of ticks with
one one-shot of up to **100 ticks (1 s)** — the budget ramping with
consecutive quiet laps (`akuma-kacho::WakeBudget`), floored again by the first
wake that finds work. `idlesleep=<ticks>` caps the ceiling lower.

Three invariants, each stated where it is enforced (`crates/akuma-kernel-amd64/src/lapic.rs`, `akuma-lapic-amd64`):

1. **Deadline precision is not traded away.** A sub-tick futex deadline arms
   an exact one-shot (`arm_deadline`) and the long shot refuses to cover it;
   inside the budget the shot arms at the deadline's exact LAPIC counts, not
   rounded ticks.
2. **The clock never loses a tick.** `TICKS` *is* `uptime_us` and every
   smoltcp timeout rides on it. A long shot's skipped ticks are credited back
   — on the fire (`credit_shot_fired`) or on an early IRQ wake
   (`settle_idle_shot`, which also pets the watchdog). `[IDLESTAT]
   halts= shots= shot_ticks_credited=` in the 30 s dump is the A/B evidence.
3. **Never enter periodic mode with a one-shot count loaded.** `start_timer`
   zeroes the initial count before writing the periodic LVT: a leftover count
   of 1 (`arm_deadline`'s floor) makes a 32 ns periodic timer that QEMU's main
   loop cannot catch up with while holding the BQL, and the guest's next MMIO
   store waits on it forever (`archive/AMD64_LAPIC_PERIODIC_SWITCH_QEMU_LIVELOCK.md`).

**Off by default.** `idlemwait` swaps the idle bracket's wait instruction for
`mwait` (CPUID-gated, hint 0) as a third A/B arm. The decision procedure,
phases and the QEMU smoke evidence were in `proposals/RYZEN_POWERSAVE_DEMON.md`, removed in
`7416fa60` (`git show 7416fa60^:proposals/RYZEN_POWERSAVE_DEMON.md`).

## PCIe link power (`aspm=`)

The kernel does not manage PCIe ASPM on its own: each link keeps the Link Control the firmware
left, which the boot `pci:` listing prints per function as `aspm <supported> on <enabled>`
(plus `clkpm on|off` where the device can gate its reference clock). `/dev/power`'s
`aspm=` changes it at runtime, on every link between a root or switch port and the function
below it:

| value | effect |
|---|---|
| `boot` | each Link Control back as the firmware left it |
| `off` | ASPM off on both ends; clock power management untouched |
| `l1` | L1 on both ends where both support it, clock PM on the function below where it can; L0s off |

Enabling writes the port above first and disabling the function below first, because the
function below is what requests L1 (`akuma_pci::aspm::order`). The decisions are host-tested in
`akuma_pci::aspm`; `crates/akuma-kernel-amd64/src/pci.rs` only reads and writes config space.
`/proc/power` prints the last value as `aspm=`. Only the standard registers: L1 PM Substates sit
in extended config space, which the 0xCF8 mechanism cannot reach. A boot self-test applies `l1`
and `boot` and checks both (`pci: aspm=...`).

## Watchdog feeding

With `idlesleep` the BSP's tick count is credited in jumps (`lapic::credit_shot_fired`,
`settle_idle_shot`), so the watchdog must not be fed on an exact tick multiple.
`watchdog::pet` reloads the FCH watchdog when the count enters a new one-second *bucket*
(`watchdog::pet_due`); a gate such as `tick % 100 == 0` can be stepped over by any steady wake
pattern, and 60 s later (`wdt` default) the chipset resets a healthy idle machine. Anything that
counts as user activity must call `input::note_input` (the keyboard and the touchpad do), and
`powersaved` re-syncs its cached brightness from the `dim=` in the `/proc/power` it reads each
lap. The incident that set these rules:
[`archive/WATCHDOG_FEED_BUCKET.md`](../../archive/WATCHDOG_FEED_BUCKET.md).

## The power-saving daemon (`powersaved`)

A dedicated userspace binary (`userspace/powersaved/`, herd-supervised — the
"binaries, not scripts" rule of
[`../../userspace-layout.md`](../userspace-layout.md)) that closes the loop
between the meter and a lever:

- **Input**: `/proc/power` once a second — its `idle_ms=` fact (console-input
  inactivity; `crates/akuma-kernel-amd64/src/input.rs` records the last keystroke across the
  i8042, USB HID and serial) and, on a metered machine, `power_mw=`. The
  daemon's 1 Hz read is also what keeps the energy ledger integrating.
- **Policy**: a staircase of idle thresholds and brightness steps, pure code
  in the `--lib` half, host-tested (`cargo test -p powersaved --lib
  --no-default-features`). Defaults: 60 s → 60 %, 180 s → 30 %, 600 s → 10 %;
  anything below the first step is 100 %. argv tunes it (`stage=ms:pct`,
  repeatable; `after_ms=` moves the first step); a malformed argv exits
  rather than silently dimming on defaults.
- **Effect**: only on a *change*, one `dim=<pct>` line to `/dev/power` — the
  kernel's control device (`crates/akuma-kernel-amd64/src/power.rs`'s `dev_read`/`dev_write`,
  misc 10:243, the `wifi0` shape). The kernel clamps, applies the factor to
  the framebuffer console (`multiboot2::fb_set_dim` → `akuma-fbcon`'s global
  dim + `repaint()`), and reports it back as `dim=` in both files.
- **Restore**: a keystroke resets `idle_ms` in the kernel; the next
  observation asks for 100 % and one write puts the light back. The daemon
  re-reads `/dev/power`'s `dim=` at start, so a restart mid-dim continues the
  staircase instead of double-stepping.

Without a backlight driver the dim is the console's colour scaling: it lowers what the
pixels emit but does not touch the panel's backlight. With one (below) the same factor
scales the panel's luminance and the console's colours stay whole. `dim=0` is refused
(`EINVAL`) either way: neither lever truly blanks a panel.

## The backlight (`backlight` + `ec` drivers)

Stability grade: **C** — written from a measurement of Linux on yoga7 (2026-11-29), not yet
run on the metal.

Two inputs, one lever (`akuma_power::backlight`):

- the **user level**, `1..=100` %: the brightness keys (one rung of `LADDER` each) and
  `backlight=<pct>` written to `/dev/power`; at boot it is whatever the panel was showing
  (`pct_of` the luminance the firmware left), so a kernel that probes the panel writes nothing;
- the **dim factor**, `dim=<pct>` from `powersaved`.

The panel shows `effective(user, dim)` = their product, mapped to luminance on a square law
(`millinits`, `Range::YOGA7` = 2–400 nits). So an idle dim never loses the user's level, and a
key press counts as input (`input::note_input`) — the daemon lifts the dim on its next lap.
`/proc/power` and `/dev/power` gain a `backlight=<user pct>` line when a backlight driver is up;
`backlight=` on a machine without one is `EINVAL`.

- **`backlight`** (`crates/akuma-drivers-amd64/src/backlight.rs` over `akuma-dcn-aux`): the
  Radeon 840M (`1002:1902`, DCN 3.6) only. BAR5 mapped; AUX engine 0 must already be enabled by
  the firmware and the panel must say eDP ≥ 1.5 with AUX brightness (`dpcd::Caps`), else it
  logs why and stays off. The level is one native AUX write of six bytes at DPCD `0x320`
  (millinits, 24-bit LE, then `00 32 00`); `0x734` reads back what the panel shows. The
  register map is measured, not specified: `akuma-dcn-aux`'s tests replay the capture write for
  write. `backlight=off` on the command line disables it.
- **`ec`** (`src/ec.rs`, `akuma_power::ecq`): the query numbers come from the DSDT/SSDTs —
  the `_Qxx` whose body is `Notify(<…LCD…>, 0x86/0x87)` (up/down) or `Notify(<…LID…>, 0x80)` —
  and the EC must be `PNP0C09` at `0x62`/`0x66`. The console pump reads the status port each
  pass; on `SCI_EVT` it issues `QR_EC` and maps the byte. An unmapped query is logged once.
  `ec=off` disables it; `ec=acpi` asks the firmware for ACPI mode (FADT `SMI_CMD` ←
  `ACPI_ENABLE`) if it is in legacy mode and keys never arrive.

Incident and measurement: [`archive/AKUMA_YOGA7_BACKLIGHT.md`](../../archive/AKUMA_YOGA7_BACKLIGHT.md).

### The decision map

```
                POWER-SAVING DECISIONS (amd64, the ryzen laptop)

  boot cmdline                          idle core, every lap
  ------------                          --------------------
  idlesleep[=N]  idlemwait              try_yield() found work? --yes--> run it
      |  (off by default)               |no; quiet laps++
      v                                 v
  idle policy on:                  budget = WakeBudget(quiet laps) <= 100 ticks
  one long shot may replace             |     (no budget unless idlesleep)
  a run of 10 ms ticks                  v
                                  arm_deadline (exact, always)
                                  + arm_idle_shot(budget)
                                        v
                                  sti; hlt|mwait; cli
                                        |
                     +------------------+------------------+
                     | timer fires                      | device IRQ first
                     v                                  v
               on_tick: credit armed-1          settle_idle_shot:
               (the clock never                 credit min(elapsed, armed-1),
                loses a tick)                   pet the watchdog
                     |                                  |
                     +------------------+------------------+
                                        v
             [IDLESTAT] halts= shots= shot_ticks_credited=     (every 30 s)

             known gap (P1): an allow_tick halt arms no budget yet --
             on a nosmp boot the BSP lives there, so the budget never
             engages; arm it from allow_tick (P1, first item)

  keystroke (i8042 / USB HID / serial)
        |  input::getb / has_byte
        v
  LAST_INPUT_US = now  ----->  /proc/power  idle_ms=<ms>
                                     (plus source/ac/battery/percent/
                                      power_mw=/energy_mwh=/dim=)
                                     | read at 1 Hz by powersaved
                                     | (this read integrates the ledger)
                                     v
                          powersaved::step  (pure, host-tested)
                            idle <   60 s -> 100   (restore: one write)
                            idle >=  60 s -> 60
                            idle >= 180 s -> 30
                            idle >= 600 s -> 10
                                     | write only on change
                                     v
                          /dev/power   dim=<pct>
                            (parse all lines, then apply; dim=0 is EINVAL
                             -- software dim cannot truly blank, P3 lever)
                                     v
                          multiboot2::fb_set_dim
                                     v
                          fbcon: dim_pct + repaint() -> the glass
```


**Known gap (measured on metal, 2026-10-15):** on a `nosmp` boot the idle
loop's 30 s block never runs in 11 minutes of a real workload (herd + sshd +
wifi, `[IDLESTAT]` absent from the whole `boot-118` dmesg) — every parker
takes the `allow_tick` halt, not the idle loop, so the budget never engages.
The fix is to arm the same budget from `allow_tick` (with `set_halted` around
its halt so peer wakes kick the core), and it is the first item of P1.

## Background

- [`archive/AKUMA_ACPI_POWER.md`](../../archive/AKUMA_ACPI_POWER.md) — the
  battery decode, the no-AML-interpreter decision, the field map.
- [`archive/AKUMA_AMD64_ON_RYZEN_LAPTOP.md`](../../archive/AKUMA_AMD64_ON_RYZEN_LAPTOP.md)
  §5.8 — the EC window at `0xFEEC2300`, verified to the milliwatt against
  Linux's `BAT0`.
- [`runbooks/amd64-bare-metal-loop.md`](../../runbooks/amd64-bare-metal-loop.md)
  — the command-line token table (`powersim`, `ecram=`, `idlesleep`,
  `idlemwait`).
