# CPPC requests were built from the wrong core's capabilities, and the BSP never applied one

## Symptom

On the yoga7 (Ryzen AI 7 445: 2 full Zen 5 cores with CPPC HighestPerf 196,
4 compact Zen 5c cores with 144), powersaved's `epp=0` did not boost the full
cores to their highest performance. `/proc/power` showed `cppc_req max:144` on
a core whose `cppc_caps` start with 196, and `cppc_cores=11` of 12.
Single-thread clock runs varied between 3.4 and 4.5 GHz.

## Causes

1. **One request for every core.** `set_epp` built a single `CPPC_TARGET`
   request from the capabilities of the core that served the `/dev/power`
   write. Each core then wrote that same request. A write served on a compact
   core capped both full cores at 144.
2. **The BSP never applied it.** Each core applies the request from its idle
   loop (`power::cppc_apply_local`), after `set_epp` kicks it. The BSP's boot
   task parks in `sched::allow_tick`'s halt rather than in `idle_loop`, so that
   call was never reached there. The BSP kept the firmware's request (it read
   `min:0 max:0`), so `cppc_cores` stopped at 11.

## Fix

- `crates/akuma-kernel-amd64/src/power.rs`: `CPPC_TARGET` is gone. `set_epp`
  stores only the EPP and bumps a generation. Each core builds
  `Request::autonomous` from its own `CppcCaps1`.
- `crates/akuma-kernel-amd64/src/sched.rs`: `allow_tick`'s halt calls
  `cppc_apply_local` too, before it halts.

## Verified

- After the first fix, on the yoga: the full cores request `max:196`, and
  single-thread clock is 4.48 / 4.49 / 4.47 GHz.
- The second fix builds (`no-tests,yoga7`). Not yet booted on the yoga: the
  next deploy should show `cppc_cores=12`.

## Open

- Under load at 12 threads, the yoga still clocks a third below Linux
  (2.08 against 3.28 GHz). See gym `docs/akuma-max-results.md`.
