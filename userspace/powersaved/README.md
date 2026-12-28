# powersaved experiment tools

Build natively from `userspace`:

```
cargo build -p powersaved --release --target x86_64-unknown-none
cargo test -p powersaved --lib --no-default-features --target x86_64-unknown-linux-musl
```

Read a complete recorded window (microseconds since boot):

```
target/x86_64-unknown-none/release/powerstat /var/log/powerlog/run-3.log start_us=1672179635 end_us=2277741773
```

Fit a single-knob A/B and validate a disjoint window from the same file:

```
powerstat RUN model A_START A_END B_START B_END HELD_START HELD_END
```

Only complete samples are used. Energy is not assigned to processes from CPU
shares. Switch-ins include preemption; interrupts and drive wake opportunities
are proxies, not measured sleep wakes or hardware SSD state transitions.

The simulator fits nonnegative package floor, busy core time and not-all-core-idle
residency terms on intervals within the training windows. It models platform rest
and interrupts separately. Counterfactuals transfer the empirical simultaneous
idle/busy differences between exactly two calibrated settings; unseen settings
are refused. Held-out overlap and busy core time are inputs; held-out energy and
interrupt counts are comparison values, never prediction inputs. Generalization
to other workloads or boots is unvalidated. See EXPERIMENT_LOG.md for actual errors.

`KnobSetting` arrays in diagnostic output are ordered: deadline_bsp, idlesleep,
netpark_ms, pumppark_ms, idleio, idlemwait, dim, backlight, online_cpus, nvme_apst_ms.

## How the policy works

One lap per period (100 ms with `policy=trial`, 1 s otherwise): read `/proc/power`, decide, and write
to `/dev/power` only the settings that changed.

```
  /proc/power
     |  idle_ms  halted_ms  online_cpus  percent  dim  fclk_max  smu_metrics (dram_mbs, gfx_mw)
     v
  busy = 1 - (halted time since last lap) / (elapsed x online CPUs)
     |
     +--> policy::choose(idle_ms, percent, busy) -----------> deadline_bsp= idlesleep=
     |       input in the last 10 s (2 s at <= 20 % battery)      netpark_ms= pumppark_ms=
     |       or busy > 50 %          -> deadline_bsp=0
     |       otherwise (waiting)     -> deadline_bsp=1
     |
     +--> policy::Fabric::step(fclk_max, busy, dram_mbs, gfx_mw) --> fclk_max=
     |       the fabric clock ladder, below
     |
     +--> step(idle_ms, stages) ----------------------------> dim=
             the idle dim staircase (policy=trial holds 100 unless stage= is given)
```

The fabric clock ladder (`policy::Fabric`), where the kernel has a GPU power driver (`fclk_max=` in
`/proc/power`). Left alone, the firmware runs the fabric at its top level for any load; on the yoga7
the 1000 MHz level runs 4-core work as fast at a third of the socket power.

```
                 busy >= 8 % for 3 laps (300 ms), or >= 50 % in one lap
      +-----------+ ------------------------------------------> +-----------+
      |  400 MHz  |                                              | 1000 MHz  |
      |   idle    | <------------------------------------------ |   load    |
      +-----------+          busy < 5 % for 20 laps (2 s)        +-----------+
            ^                                                      |       ^
            |                          DRAM >= 14 GB/s for 3 laps  |       | DRAM < 8 GB/s
            |                                                      v       | for 20 laps
            |          busy < 5 % for 20 laps (2 s)              +-----------+
            +----------------------------------------------------- | 1200 MHz  |
                                                                   |  memory   |
                                                                   +-----------+
```

GPU work (`gfx_mw` >= 2 W, until it is under 1 W) puts the ceiling at 1200 in one lap from any state and holds it
there, whatever the CPUs do: a decode is memory-bound, and its CPU side is one waiting thread. The GPU's own clock
is left to the firmware, which ramps it within ~3 s of load; do not set a floor (`smu=p:1c:<MHz>`). At 2400 MHz it
costs 8.6 W at idle, and at 2900 it takes memory clock from a sustained decode
(`docs/archive/LFM3_GPU_DECODE_840M.md`).

DRAM traffic and GPU power are the firmware's own counters (`smu_metrics=1`), refreshed every lap. The ceiling only takes effect
with display stutter on and the display clock floor sent, which herd's `display-power` oneshot does
at boot on the yoga7 (`dcn_wm=linux` with pipe 0 urgency, `stutter=1`, `dcfclk_min=960`); the
numbers are in `docs/archive/POWER_EXPERIMENT_YOGA7.md` § The fabric ladder.

Each time pipe 0's sticky underflow flag (`dcn_underflow=`) rises, powersaved logs it once with the
clocks it rose under (`[powersaved] display underflow: stutter=… fclk_max=… dcfclk_min=…`), so a
display that blinks under stutter shows in the log (`docs/archive/YOGA7_STUTTER_DCFCLK_FLICKER.md`).

`powersaved policy=trial` enables the experimental policy. Both states keep pump=10,
netpark=10, idlesleep=0 and dim=100 (with `stage=ms:pct` arguments, policy=trial dims on
that staircase instead; the yoga7's service passes the default one). Recent input or aggregate CPU busy above 50% uses
unrestricted deadline_bsp=0; waiting uses deadline_bsp=1. Waiting begins after 10 s of
input inactivity, or 2 s at battery<=20%. Sampling is capped at 100 ms. Other modes
retain the original dim staircase. No service files are installed or changed.
The physical first-key check remains blocked; the current derived bound is 20 ms.

`powersaved policy=max` is the benchmark profile: every lap it holds deadline_bsp=0, idlesleep=0,
pump=10, netpark=10, the fabric ceiling at the firmware's top level (`fclk_max=2000`, where the
GPU power driver is up) and CPPC at `epp=0` (where CPPC is), whatever the load or input
(`policy::max_writes`). It trades idle power for results that do not depend on the governor: the
llama.cpp decode rate on the yoga7 moves 1.45x between `fclk_max=1200` and 2000. Exclusive with
`policy=trial` and `policy=auto`; dims like them. To switch the yoga7, set `args = policy=max ...` in
`/etc/herd/enabled/powersave.conf` and restart the service.

`powersaved policy=auto` (the yoga7's service) follows the charger: `policy=max` while
`/proc/power` says `ac=1`, `policy=trial` otherwise, including when the source is unknown
(`policy::auto_mode`). Each switch is logged once (`[powersaved] ac=1: policy max`). CPPC cannot be
handed back to the firmware once `max` has turned it on, so after a charger session battery holds
`epp=191` (Linux's `balance_power`); a boot on battery writes no `epp=` and keeps the firmware's
P-state, which is what the trial policy was calibrated in.

`results/yoga7-2026-12-18-sol-run.tar.gz` holds the 2026-12-18 yoga7 run's
`results/` directory (experiment harnesses, read-only summaries, powerlog windows,
compile times; `tar xzf` it in `results/` to get the paths the log cites). The four
20 ms disk-trace captures (`disk-*-supplement.log`, 2.8 MB) are not in git; they stay
on the yoga7 under `/src/github.com/netoneko/akuma/userspace/powersaved/results/`.
Supplemental captures use powerlog framing but are not the powerlog daemon's
authoritative record. Their gaps/loss are reported.
Never write `/var/log/powerlog` or read `/dev/power` to EOF; read `/proc/power`.

The selected measurement governor is a manually started instance; its PID is in
`results/policy-v2-pid`. Stop it before manual knob trials. Existing herd services
are unchanged. Final results and remaining measurement gaps are in
`EXPERIMENT_LOG.md` and `results/FINAL_RESULT.json`. The v2 battery window was
invalidated by AC charging; its RAPL/IRQ comparison is reported separately. The
70 Wh projection in the log belongs to the earlier valid battery-only v1 window.
