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

## Still open

- **Why Linux draws less.** Candidates: the platform profile / Lenovo WMI power tables lowering
  the STAPM/PPT limits, and ACPI thermal zones (active-cooling trip points that tell the OS to raise
  the fan, `acpi_fan` on Pop) that Akuma does not implement. Read Pop's
  `/sys/class/thermal/thermal_zone*/trip_point_*` and the STAPM value under Linux next.
- A `powersaved` thermal policy: lower the sustained power limit through the SMU above a core
  threshold (80 °C, back below 70 °C), and later fan control.
- herdr's top bar: show `core_max_c` (and `skin_c` where the firmware reports it).

## Background

- `docs/archive/POWER_EXPERIMENT_YOGA7.md`: the power experiment and the SMU message path.
- `docs/reference/subsystems/power.md`: `/proc/power` and `smu_metrics=1`.
