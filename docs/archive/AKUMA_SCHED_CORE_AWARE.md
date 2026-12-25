# Idle CPU selection on heterogeneous amd64 machines

On the Yoga Slim 7, single-thread llama.cpp prefill varied from roughly 98–120
to 150 tokens/s. The two full Zen 5 cores and four compact Zen 5c cores differ
in peak frequency by about 1.36×. The old scheduler let whichever eligible
CPU reached the slot first run it. The hypothesis is that CPU choice explains
much of this spread. The change below still needs a benchmark on the Yoga.

## Hardware observations

Each CPU samples itself once during SMP bring-up. The BSP records its own
observation and joins the APs' observations after they report online. The
array index is Akuma's CPU number, with the BSP first and APs in MADT order.
The AMD Processor Programming Reference (PPR) register names below identify
the hardware fields used by `smp::observe_cpu` and `akuma_sched_amd64::placement`.

* The existing power probe requires bare AMD hardware, family 17h or newer.
  Each CPU also checks CPUID Fn8000_0008 EBX[27] through
  `akuma_cpu::msr::cppc_supported` before reading MSRC001_02B0
  (CPPC_CAPABILITY_1). `akuma_cppc_amd64::Caps` decodes HighestPerf in
  bits 31–24. Higher is better. The units are relative. This read does
  not enable CPPC, change EPP or reuse the package-wide request.
* Fn8000_0001 ECX[22] advertises topology extensions. Fn8000_001E
  EBX[15:8] must report one thread **in addition to** the first. For SMT2
  the low bit of EAX's extended APIC ID identifies the thread. IDs differing
  by exactly that bit form a pair. Check each ID against the kernel's LAPIC
  destination. An offline sibling consumes no capacity.
* Use HighestPerf when every CPU has a usable value (above LowestPerf),
  siblings agree and the ranks differ across cores. A register can still
  be at reset under firmware power control. The alternate source is
  Fn8000_0026 subleaf 0, when present with EAX[30] Heterogeneous set.
  Map EBX[31:28] CoreType 0 (Zen) to rank 2 and 1 (compact) to rank 1.
  Require a complete, consistent, nonuniform set on this scale too. Never
  compare a CPPC value with a core type.

## Dispatch

`akuma-threading` keeps the round-robin slot scan and the atomic `ON_CPU`
claim. The main amd64 kernel registers two optional callbacks. Both use
`akuma_sched_amd64::can_run_on` for the existing idle-thread, pin, affinity
and reserved-core checks. Rank allowed idle CPUs by whether the sibling
is idle, then by performance. An empty compact core beats sharing a full
core. Include even disallowed siblings when determining occupancy.

1. On spawn publication, explicit wake or deadline expiry, kick the best
   halted peer. Ties follow the existing CPU scan order. Claim its halt flag
   before sending the IPI. Concurrent wakers retry the remaining candidates
   on a lost CAS. A claimed CPU counts as occupied for subsequent kicks.
2. Before claiming a READY slot, consider peers still running their idle
   task, including one whose IPI is in flight. A busy CPU can keep its
   runnable task if a peer can take the new work. An idle or blocking
   picker competes too and wins equal ranks. If a peer wins, nudge it if
   halted and continue the scan. Without an eligible idle peer the ordinary
   local claim proceeds.
3. The last check before halt considers all locally eligible work. A peer
   might pick a different slot. Retry after releasing the kernel lock if
   work remains. The BSP's boot driver doubles as its idle task, so its
   parked `allow_tick` path also announces the halt and rechecks for work.
4. **Upgrade on yield** (added 2026-12-25). Rules 1 to 3 place a thread only
   when it becomes READY, so a thread that never blocks kept the core it was
   forked on. gym's 1-thread benchmark computes on its main thread and ran on
   a compact core for its whole life: 118 against llama-bench's 151 tokens/s.
   When a yield (every tick) finds nothing else to run, `Placement::migrate`
   asks `preferred_peer` with this core counted free. If a strictly better
   peer is idle, the peer is nudged, and this core switches to its idle task
   so the peer claims the slot. A tie keeps the thread where it is, so it
   cannot bounce back. `threading::placement_migrations` counts these.

   On the yoga7 (policy=max), with gym speed and llama-bench zen4:

   | Cell | Before | After |
   |---|---:|---:|
   | gym prefill, 1 thread | 118 | 153 |
   | gym prefill, 2 threads | 223 | 277 |
   | gym prefill, 6 threads | 436 | 546 |
   | pp512, 2 threads | 222 | 280 |
   | pp512, 6 threads | 500 | 576 |
   | tg128, 2 threads | 45.8 | 51.9 |

   Pop!_OS Balanced, same machine: 162, 286, 519, and 516 at pp512 with
   6 threads.

The table holds a rank and sibling index per CPU. The hot path uses masks,
atomic reads and the existing IPI mechanism. No allocation, hardware
discovery, new lock, run queue or periodic pass occurs there.

## Fallback and limits

Missing CPPC support, missing SMT2 information, duplicate IDs, incomplete
observations, a single CPU or no usable rank contrast leave the hooks unset.
A late VM CPU start that changes the online count disables the preference.
Firecracker and QEMU TCG use the original paths, including the first-halted
and last-core kicks. AArch64 and the other kernels using the shared scheduler
register no preference and retain their own wake behavior.

Occupancy is a snapshot. A running worker stays put until it leaves the CPU
through ordinary scheduling. A busy fast core becoming free does not by
itself move anyone. Reconsider migration only after measuring persistent
misplacement. Rebuilding the snapshot for late APs and addressing barrier
stalls under oversubscription are separate follow-ups.

## Verify on the Yoga

Boot the `no-tests,yoga7` release image with all CPUs online. Save the
`[sched] cpu=… apic=… rank=… sibling=…` lines from the boot log. Check for
six reciprocal pairs and identify the two highest-performing physical
cores from these rows. If there are no rows, check the boot log capture
and discovery gates before attributing any result to placement.

Use the same model, binary, fabric ceiling, power settings and background
load across both kernels. Run several independent foreground invocations
per thread count, keeping the individual pp512 results.

```sh
for n in 1 2 4
do
    llama-bench -m "$MODEL" -p 512 -n 0 -t "$n" -r 5
done
```

In a second shell set `pid` to the current benchmark PID. Sample repeatedly
during prefill. The columns below are path, CPU time and last CPU. Removing
the PID and parenthesized name makes original fields 14 and 39 fields 12
and 37 even for names with spaces.

```sh
awk '{sub(/^.*[)] /, ""); print FILENAME, $12, $37}' /proc/"$pid"/stat
awk '{sub(/^.*[)] /, ""); print FILENAME, $12, $37}' /proc/"$pid"/task/*/stat
```

Count workers accumulating CPU time and avoid double-counting the leader.
Field 39 records the last dispatch and can also read zero before the first.
On an otherwise quiet machine expect one full core at `-t 1`, both full
cores at `-t 2`, and four distinct physical cores including both full cores
at `-t 4`. Compare the spread as well as the median. Repeat with affinity
restricted to a compact core or an SMT pair to check that explicit masks win.

## Background

* [llama.cpp slowdown theories, sections 2 and 3](LLAMA_SLOWDOWN_THEORIES.md)
* [Wake targeting for pinned sleepers](SCHED_WAKE_TARGETING.md)
* [Yoga power experiments](POWER_EXPERIMENT_YOGA7.md)
