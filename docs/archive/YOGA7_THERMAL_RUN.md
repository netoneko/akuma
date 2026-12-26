# yoga7: sustained full-CPU load runs at the thermal ceiling; `/proc/power` was truncated (2026-12-25)

## Symptom

An unattended agent benchmark on Akuma (llama-server, LFM3 1.7B, `--no-repack`, prefill on 12
threads) made the Yoga Slim 7 14AGP11 (Ryzen AI 7 445) too hot to touch; the user stopped it.
Nothing on Akuma read a temperature: `powersaved` only dims the backlight, and the kernel's SMU
metrics decode stopped at clocks and power.

## What was added

- `akuma_amdgpu::metrics` decodes the temperature and throttle fields of `SmuMetrics_t`
  (`smu14_driver_if_v14_0_0.h`, OpenBSD's MIT import): `CoreTemperature[16]`, `GfxTemperature`,
  `SocTemperature`, `StapmCurrentLimit`, `SkinTemp` and the seven `ThrottleResidency_*` counters,
  rendered as `/proc/power`'s `smu_thermal=` line (`docs/reference/subsystems/power.md`).
- **Bug fixed:** `/proc/power` rendered into a 1 KiB stack buffer, and on the yoga7 the battery,
  idle, CPPC and `smu_*` lines already filled it exactly (`wc -c` = 1024): the new line was cut
  mid-field and the old `smu_last=` line had been silently dropped. It now renders into a static
  2 KiB buffer (`akuma-vfs-glue` `POWER_BUF`, the `DISKSTAT_SCRATCH` pattern; static rather than a
  bigger stack frame because amd64 kernel stacks have no guard page). Verified on the yoga7: 1105
  bytes, every line whole.

## Measurements

The same load, 12-thread `pp512` with repacking off, on each OS (5 s samples):

| | Akuma (17979d0d + this change) | Linux (Pop, platform profile `balanced`) |
|---|---|---|
| package power | 42 W, flat for 2 min 15 s | 43 W at first, 35-37 W from 15 s |
| SoC temperature | 45 -> 85 °C in 60 s, 90.5 °C at 2:15, still rising ~1 °C / 10 s | 86 °C at 35 s, flat at 88-89 °C |
| fans | not observable on Akuma | 4300 -> 4700 rpm |
| clocks | | 3.7 -> 3.5 GHz |
| STAPM limit in force | 51 (W; `StapmCurrentLimit`, at boot) | |

Akuma's run was stopped by a guard (`thermal-guard.py`, gym evidence) at SoC 90.5 °C, 10 °C short of
the chip's 100 °C junction limit; the firmware had not throttled (`thm_core` etc. not yet readable
then). Under Linux the same chip and firmware trim power within 15 s and the fans run harder: the
OS side matters. Lenovo's PSREF gives only the ambient range (5-35 °C) for this model.

## The cap and the fans (2026-12-26)

The request was "set the power limit ourselves to 37 W by default". The SMU's driver mailbox has
no power-limit message, so the levers had to be the CPU's and the EC's:

| run (12-thread `pp512`, 5 s samples) | power | hottest core | fans | `pp512` | end |
|---|---|---|---|---|---|
| `epp=128` | ~42 W, `sppt` throttle counter climbing | 96.6 °C at 50 s | EC curve | | guard, 1 min |
| `cppc_max=120` | ~21 W | 64 °C | EC curve | 395 tok/s | finished |
| `cppc_max=160` | 38.5 W | 100.6 °C at 3.5 min, `thm_core` 31 041 | 4350 / 4000 | 469 tok/s | guard |
| `cppc_max=150` | ~38 W | 100.8 °C at 3.8 min, `thm_core` 57 088 | 4300 / 4000 | | guard |
| `cppc_max=160` + fans full from 87 °C | 36.7-38.5 W | 88-95 °C, flat | 5700-5850 | 471.5 tok/s | finished, 5.5 min |
| uncapped (for reference) | 42 W | | | 495 tok/s | |

- **EPP is the wrong lever under full load.** It steers how eagerly a core leaves idle; with every
  core busy there is nothing to trade, and power did not move.
- **Below 160 the cap stops mattering at this temperature.** 150 and 160 drew the same ~38 W; what
  held the chip was the firmware's own core-thermal throttle (`thm_core`) riding Tjmax. Heat per watt
  was the same as Linux's (≈1.6 °C per W over ambient): Linux stayed under 90 °C on 35-37 W.
- **The fans were the missing lever.** The EC's curve never went past ~4300 rpm on Akuma. Read and
  set through the EC's command mailbox (the DSDT's `ERCD`, found in the yoga's SSDT2 beside the
  Lenovo WMI fan methods), full speed held the cores at 88-95 °C at the same power. The first rule
  (full at 97 °C, auto under 85 °C) flapped every ~30 s: full fans pulled the hottest core from 98 to
  84 °C in one lap and it climbed straight back. Full at 87 °C with a 20 s hold fixed it.

So the default is `cppc_max=160` on the charger (5 % of prefill) plus the fan rule. The 37 W target
alone would not have been enough at the EC's fan speed. Rules: `docs/reference/subsystems/power.md`
§ Thermal levers.

![Jake Peralta, self-burn (rare)](https://media1.tenor.com/m/NcX_5PkRrhMAAAAd/self-burn-rare.gif)

*A matrix multiplication burn, or as the user put it: a multi-burn. Jake Peralta, a true inspiration.*

Also found on the way: herd run with no arguments starts a **second supervisor**, which launched
duplicate `bt`, `klogd` and the two yoga one-shots. The second herd died on `SIGPIPE`; its children
became zombies with `ppid 0` that nobody reaps, because Akuma does not reparent orphans to init.

## Still open

- ~~Orphans are not reparented to init.~~ Corrected 2026-12-26: they are (`finish_process`, both
  kernels), and herd's sweep reaps them. `userspace/probes/forktest/c_stress/orphanprobe.c` passes on
  the yoga7 for `_exit`, `SIGKILL` and `SIGPIPE`, including a child already a zombie when its parent
  died. What made the `ppid 0` zombies seen here is not known; it has not recurred.
- **Why the EC's own curve stops at ~4300 rpm.** Linux saw 4700 under the `balanced` platform
  profile; the Lenovo WMI power mode probably selects the EC's table. Not needed while powersaved
  sets the target.

- **Why Linux draws less.** Candidates: the platform profile / Lenovo WMI power tables lowering
  the STAPM/PPT limits, and ACPI thermal zones (active-cooling trip points that tell the OS to raise
  the fan, `acpi_fan` on Pop) that Akuma does not implement. Read Pop's
  `/sys/class/thermal/thermal_zone*/trip_point_*` and the STAPM value under Linux next.
- herdr's bar shows the hottest core and the fans (`/bin/powerbar`); `skin_c` is 0 on this
  firmware and left out.

## Background

- `docs/archive/POWER_EXPERIMENT_YOGA7.md`: the power experiment and the SMU message path.
- `docs/reference/subsystems/power.md`: `/proc/power` and `smu_metrics=1`.
