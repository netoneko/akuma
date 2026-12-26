# llama.cpp decode gap: the kernel matches Linux under KVM; the yoga7's 12-thread cliff; affinity verified (2026-12-26)

## Question

On the yoga7 (Ryzen AI 7 445: 2 Zen 5 + 4 Zen 5c cores with SMT2, 12 CPUs; layout below) LFM3 1.7B Q4_K_M
decoded at 43.6 tok/s on Akuma against 48.7 on Linux (Pop) with repack on, 40.8 vs 42.4 with
it off. Is the gap in the kernel (per-token overhead: futex, ticks, faults) or in this machine
(core placement over two core types, clocks)?

## KVM A/B on ryzen: same cores, same binary, same disk

Both guests booted on the 8845HS workstation (homogeneous Zen 4) from one `qemu-system-x86_64
-M microvm -accel kvm -cpu host -smp 8 -m 6144` command, vCPUs pinned with `taskset` to the 8
physical cores (host CPUs 0,2,..,14, one SMT sibling each), the same ext2 image read with
`snapshot=on`, the same musl `llama-bench` and its libraries copied from the yoga7, `-t 8 -p 256
-n 128 -r 5`. Linux guest: the host's own kernel (7.2.15, extracted from apt's cached package),
THP `madvise`, `AnonHugePages: 0` after the run. Akuma guest: the `headless` amd64 kernel (lfm3-yoga
branch, 4db40469), `init=/bin/busybox initargs=sh,/bench/run.sh`.

| tok/s | Akuma run 1 | Akuma run 2 | Linux run 1 | Linux run 2 |
|---|---|---|---|---|
| pp256, repack | 396.7 ± 5.9 | 387.4 ± 2.9 | 422.6 ± 2.0 | 348.0 ± 0.8 |
| tg128, repack | 39.32 ± 0.33 | 39.08 ± 0.36 | 37.99 ± 0.81 | 37.90 ± 0.31 |
| pp256, no repack | 575.8 ± 2.8 | 571.5 ± 3.9 | 607.1 ± 7.2 | 530.9 ± 3.0 |
| tg128, no repack | 39.37 ± 0.32 | 39.44 ± 0.36 | 38.75 ± 0.77 | 38.24 ± 0.05 |

Decode on Akuma is 1-4 % **faster** than Linux here; prefill varies more between Linux runs than
between kernels. Whatever per-token cost Akuma's kernel adds, it does not show at 8 threads on
equal cores. The gap is in how the yoga7's cores are used.

## The yoga7: decode against thread count

Akuma on the yoga7 (kernel `yoga-akuma-fanset`, `powersaved` running, `llama-server` idle in the
background), `llama-bench -p 0 -n 128 -r 5`:

| threads | 4 | 6 | 8 | 10 | 11 | 12 |
|---|---|---|---|---|---|---|
| tg128 tok/s | 43.09 | 44.18 | 44.86 | 45.07 | 45.01 | **25.77** |

Twelve threads on twelve CPUs halve decode; 8-11 are flat at ~45. A decode step ends in a barrier
every thread must reach, so one thread losing its CPU to anything else (powersaved's lap, herd,
the console, a tick's work) stalls all of them; with a CPU to spare the scheduler has somewhere
to put that work. `bench/serve-q.sh` already decodes on 8 threads (`-t 8 -tb 12`), so the agent
runs never paid this.

Against Linux's 48.7 the best Akuma figure (45.1 at 10 threads) leaves ~7 %, not 12 %. The Linux
number's thread count is not recorded; repeat it under Pop at 8, 10 and 12 threads before reading
more into the rest.

## CPU 0 off-limits does not help

With every thread masked off CPU 0 (`pin ffe`, below), same command:

| threads | free | CPUs 1-11 |
|---|---|---|
| 10 | 45.20 ± 0.32 | 43.80 ± 0.45 |
| 11 | 44.99 ± 0.46 | 42.92 ± 0.40 |
| 12 | 25.66 ± 0.58 | 24.37 ± 0.12 |

Keeping the boot core free costs 3-5 %: it is one of the two Zen 5 cores, and the cliff at 12
follows the thread count, not CPU 0 (12 threads on 11 CPUs fall off the same way).

## Affinity: verified

Before trusting a pinned number, a probe checked that pinning takes effect. `pinprobe` (an
OpenMP program; each thread spins 2 s, sampling `sched_getcpu()`, and reports
`sched_getaffinity()`) and `pin MASK CMD` (sets the mask with `sched_setaffinity`, then
`execvp`); sources in the gym repo, `experiments/affinity/`. Results on the yoga7:

- **Free**: masks `0xfff`, threads seen on several CPUs each (they migrate).
- **Each thread `sched_setaffinity` to CPU `me+1`**: masks `0x002`..`0x010`, every sample on the
  requested CPU (~240 000 samples each).
- **`pin ffe ./pinprobe`**: all four threads inherit `0xffe` across `exec` and `clone`, and no
  sample lands on CPU 0.
- **libgomp's own pinning does nothing**: `GOMP_CPU_AFFINITY=1-4` leaves masks at `0xfff`, and
  `OMP_PROC_BIND=true OMP_PLACES={1}:4` prints `libgomp: Affinity not supported on this
  configuration` and reports `affinity 0-11`. So the earlier `GOMP_CPU_AFFINITY=1-11` run
  (44.47 tok/s) was not pinned at all. Why libgomp refuses is open (observed behaviour only; the
  source is GPL); the same binary under Alpine Linux would say whether it is libgomp's musl build
  or something Akuma reports.

The kernel side: `sched_setaffinity`/`sched_getaffinity` (`crates/akuma-kernel-amd64/src/usermode.rs`,
decoded by `akuma-affinity`, stored and enforced by `sched::set_affinity` / `can_run`).

## Topology, and decode by placement

`/proc/cpuinfo` now carries each CPU's topology (`physical id`, `siblings`, `core id`, `cpu cores`,
`apicid`, and on a heterogeneous AMD part `core type` and `cppc highest perf`), from the observation each
CPU makes of itself at bring-up (`smp::cpu_facts`). On the yoga7:

| CPUs | core | type | CPPC highest |
|---|---|---|---|
| 0, 6 | 0 | performance (Zen 5) | 196 |
| 1, 7 | 1 | performance (Zen 5) | 196 |
| 2-5, 8-11 | 2-5 (CPU *n* and *n*+6 share one) | efficiency (Zen 5c) | 144 |

`powersaved`'s `cppc_max=160` holds the Zen 5 cores below their 196, so a spin loop measures them only
~16 % faster than the compact ones.

Decode (`tg128`, `-r 5`) under `pin MASK`, kernel with the cpuinfo change:

| threads, placement | tok/s |
|---|---|
| 2 on the Zen 5 cores (`3`) | 35.35 |
| 4 on the Zen 5 cores and their siblings (`c3`) | 39.70 |
| 4, one per compact core (`3c`) | 41.99, 41.88 |
| 4 free | 43.59 |
| 5, CPU 0 + the compact cores (`3d`) | 44.85 |
| 6, one per core (`3f`) | 45.70, 45.65 |
| 8 free / `ff` | 45.51 / 45.57 |
| 10 free / `3ff` | 45.45 / 45.23 |

From 6 threads up placement does not matter: ~45.5. `cppc_max=0` against `160` (powersaved stopped):
45.7-46.3 either way. During decode the fabric sits at `fclk:2000 memclk:1000` (memclk's top level, LPDDR5X
8000) and DRAM traffic reads ~49 GB/s, the weights times tok/s.

**The like-for-like gap.** The gym's Linux measurements (`gym docs/lfm3.md` § Placement by hand,
Performance profile) give 48.5 tok/s at `3c`, Linux's best llama.cpp configuration, against 42.0 here: 15 %
at the same placement, where the KVM A/B on Zen 4 found none. The difference is in how the compact cores run
under Akuma (effective clock, C-states of the idle cores, prefetch), not in where threads go.

## Narrowing the 15 % (2026-12-26, night)

Each step below keeps the binary, the placement (`3c`, 4 threads) and the model fixed.

| suspect | test | result |
|---|---|---|
| the build (musl, GCC 15) | Akuma's musl `llama-bench` on Linux through p5's loader, against Pop's glibc build | 49.7 vs 50.6 tok/s on Linux: not the build |
| core clocks | APERF/MPERF per core (new `/proc/power` `aperf_mperf=`) against `turbostat` | 3411 MHz (Akuma) vs 3406 (Linux), 100 % busy |
| idle-core wakes | `/proc/power` `oneshot_arms=`, `kicks=`; a build without `sound` | 19k timer one-shots/s at idle (every halted core arms for the earliest sleeper: `hda::mixer_daemon`, `mt7925_sta::daemon`, the console pump), idle CPUs 16 % in C0 against Linux's ~1 %; without sound 6.6k/s and 12 %. Decode unchanged (42.7) |
| placement policy | `/dev/power` `placement=0` | unchanged |
| OpenMP waits | `OMP_WAIT_POLICY=active`, `GOMP_SPINCOUNT=10M` | unchanged (`passive`: 36.3) |
| faults, eviction | `[PSTATS]` over a 68 s decode, `/proc/meminfo` | faults only at load; MemFree and Cached flat; 0.5 % of the run in the kernel |
| memory system | `membw` (same static binary on both): 4-thread stream, 1-thread stream, 1 GiB pointer chase, mmapped model read | 63.2/62.8 GB/s, 46.5/46.3 GB/s, 148/148-157 ns, 41-42/38 GB/s (Akuma/Linux): equal or better |

**Where it is: llama-server's own per-thread stats** (`GGML_CPU_THREAD_STATS=1`; same musl binary, `-t 4 -tb 4
-c 4096`, whole process on CPUs 2-5, two 256-token completions each):

| | Linux | Akuma |
|---|---|---|
| decode | 46.5 tok/s | 27.1 tok/s |
| compute per thread | 5.1 s | 6.0 s |
| barrier wait per thread | 0.29 s | 2.9 s |
| per graph node (139,294) | ~2 us of barrier | ~21 us of barrier |

Two separate deficits:

1. **Barriers 10x slower.** The threads are evenly loaded, so this is not imbalance. With the server's other
   threads pinned to the same four CPUs, a thread that takes a compute thread's CPU at a barrier keeps it for a
   round-robin slice (10 ms tick) while the other three wait; Linux preempts within microseconds. llama-bench has
   no extra threads, which is why its gap was smaller. Hypothesis, not yet shown: a tick profile of what runs on
   CPUs 2-5 during a barrier is the next measurement.
2. **Compute 18 % slower** with memory bandwidth equal: the llama-bench gap. Unexplained.

## The barrier is OpenMP's wait (2026-12-26, 02:30-04:00)

Compute threads strict on 2-5 (`-C 3c --cpu-strict 1`), the rest of llama-server elsewhere; same
musl binary on both systems; raw numbers in the gym (`docs/runs/20261226T030000Z-lfm3-barrier-cost-akuma-vs-linux.md`).

| llama-server | Akuma | Linux |
|---|---|---|
| process mask CPU 1 (libgomp sees 1 CPU for 4 threads and stops spinning) | 14.5 tok/s | 45.7 |
| process unpinned | 39.7 | 47.5 |
| unpinned, `OMP_WAIT_POLICY=passive` (every barrier a futex sleep) | 12.5-31.2 | 45.3 |
| **built with `GGML_OPENMP=OFF`** (ggml's spinning threadpool), unpinned | **45.6** | not run |
| llama-bench `3c` t4, OpenMP / no OpenMP | 41.8 / **45.7** | 49.7 (OpenMP) |

Barrier time per thread with ggml's own threadpool: 0.16-0.30 s, Linux's figure. The wake itself is
what is slow: `barprobe` (4 self-pinned threads, no OpenMP) costs 12.5-14.6 us per futex barrier
round on Akuma against 3.2-6.0 on Linux; spin barriers 1.6 vs 0.45 us. Migration is ruled out: a
single-CPU process mask before the threads self-pin changes nothing and no thread is ever seen off
its CPU. The IPI is ruled out too: `idlemwait=1` now waits on the core's own `HALTED` line
(`smp::wait_halted`), so 802k wakes went out with no IPI, and neither the probe nor the server moved.
The ~10 us is software on the futex wake path.

Linux measured with the no-OpenMP build too (llama-bench tg128): t4 on 2-5 49.7, t6 one per core
50.5, t6 free 51.5, t8 free 49.9, the same as its OpenMP build within noise. Akuma without OpenMP:
46.9, 49.9, 48.7, 48.0. Best against best, 49.9 vs 51.6: 3.4 %, down from 15 %.

The passive OpenMP row was 12.5 on one boot and 31.2 on two later ones; the earlier boot had the
:8080 production server (8 threads, idle) running. Unexplained.

## The wake path traced, and the lock it queued on (2026-12-26, 04:00-04:45)

`crate::wakepath` (power-stats builds) stamps each hop of a futex wake. `barprobe futex` on CPUs 2-5, ~1 us
of work per round, per wake: the waiter is readied 0.6 us after the waker's `futex` entry, its core leaves
`hlt` 1.0 us later, is switched into it 4.0 us after that, and the call returns 0.9 us later; the waker's
`FUTEX_WAKE` is 1.3 us. Of the 4.0 us, **2.9 us is the woken idle core waiting for the BKL** in its locked lap
(`wakeidle=`: loop top 0.25, before the lock 0.3, under it 0.2, `try_yield` to the switch 0.5).

The cause: amd64's `syscall_handler` took the BKL for every syscall and never read
`akuma_bkl::policy`'s opt-out list, on which `futex` has been since AArch64's Phase 7f tranche 3. So
every futex body, the waker's included, queued on the lock beside the idle cores. The user named this
twice before it was measured ("an extra lock?", "a syscall that is not on the list because we missed it?"),
about an hour and a half before the trace confirmed it. The user's review of the investigation, in full:
"I told you about this man. I warned you dawg" (the Homestuck stairs meme: "I warned you about stairs
bro!!!! I told you dog!").

Fix (akuma 93eeb266): the `futex` arm runs the glue body inside a dropped-BKL window when it is listed;
prologue and epilogue stay locked. Same boot, `futexbkl=0` -> `1`:

| | lock held | body outside the lock |
|---|---|---|
| futex barrier, ~1 us work | 15.0 us | 8.5 us (Linux 7.2 on the same machine: 3.2 us) |
| futex barrier, ~9 us work | 12.8 us | 12.1 us (Linux: 6.0 us) |
| llama-server OpenMP passive / OpenMP / no OpenMP | 31.4 / 39.6 / 45.0 | 33.2 / 40.3 / 45.0 |

`switches_without_bkl` 0, no `[BKL] stuck`; futexops, futexkey, futextest 7/7 and futexkill pass on amd64.
The woken core still waits ~3 us for the lock: what queues now is the syscall prologues and epilogues and
the three idle cores' locked laps.

## The last 3%: daemons holding the BKL while idle cores queue (2026-12-26, 05:00-05:40)

With the decode threads one per core (CPUs 0-5), the SMT siblings 6-11 sat 10-14% busy against Linux's ~1%.
Busy siblings cost a lot: holding all six in a `pause` loop took decode from 49.5 to 31.7 tok/s. The runtime
timer knobs (`deadline_bsp=1`, `pumppark_ms=1000`) did not change the 12%. A tick that took the BKL only when
a signal was pending (`ticklockless`, tried and reverted) changed nothing either.

Measured instead, with counters added to the new `/proc/bkl` (`locking.md` § amd64: `/proc/bkl`):

- `idlelap=`: each idle core's locked lap held the BKL for ~15 us but **waited ~460 us** for it, 2,000 laps/s:
  about one CPU's worth of time spinning on the lock, on an idle machine.
- `bklwait=` put 64% of that waiting behind tag 501 "irq/sched". That tag is a catch-all: every tick
  stamps the core with it until the next switch.
- `bklsite=` (per `bkl_enter` call site): 16% of wall time held from `sched.rs` `allow_tick`'s re-acquire,
  218 us per hold. `bklslot=`: all of it the boot core's task, slot 0, whose park loop holds the lock while
  it switches into the threads pinned to core 0.
- `runslot=` named them: the console pump (91 laps/s of **0.9 ms**, the touchpad's I2C input report) and the
  mt7925 station daemon (426 laps/s of 0.2 ms), 8% of wall time each, both BKL-held. Both keep their state
  behind locks of their own.

Fix (akuma, this branch): the touchpad poll and the station daemon's steady-state lap run in dropped-BKL
windows; the daemon's nap closes its window before parking.

| no-OpenMP llama-bench tg128, t6 one per core | tok/s | idle-lap BKL wait |
|---|---|---|
| before | 49.1-49.6 | 455 us |
| touchpad poll unlocked | 50.03, 50.22 | 103 us |
| + station lap unlocked | **50.55, 50.46** | 98 us |
| Linux 7.2, same placement | 50.45 | |

The best free placements are still apart (Linux t6 unpinned 51.5); that run is not repeated here. Wifi
stayed up (ssh at once, 20 MB in 8.8 s); the touchpad kept polling.

## Still open

- Linux decode on the yoga7 at 8/10/12 threads (Pop), to compare like with like.
- The idle cores still wait ~100 us per locked lap: syscall entries (5%) and slot 0's own laps hold it.
  The boot core's task parks by switching into core 0's threads with the lock held; giving it a real idle
  thread would end that.
- The rest of the futex wake: the woken idle core still waits ~3 us for the BKL. Next: let the idle
  loop's lockless lap go straight to `try_yield` when work arrived and housekeeping is not due, and audit
  amd64's syscall prologue/epilogue so an opted-out call skips the lock entirely as on AArch64.
- Build llama.cpp with `GGML_OPENMP=OFF` on Akuma (45.6 vs 39.7 tok/s); measure that build on Linux too.
- Compute 18 % slower at equal clocks and bandwidth.
- The idle wake storm: only one core should arm for another thread's deadline (`deadline_bsp=1` measured as a
  no-op, its own bug), and the mixer and MT7925 daemons should not poll sub-millisecond.
- Akuma has no `/sys/devices/system/cpu`; Cera decides whether to pin from it, and libgomp's "Affinity not
  supported" may come from the same absence.
- libgomp's "Affinity not supported on this configuration" on Akuma.

## Background

- `docs/archive/LLAMA_CPP_MMAP_PATCH.md` (the 43.6 tok/s figure), `docs/archive/YOGA7_THERMAL_RUN.md`.
- `docs/archive/AKUMA_SCHED_CORE_AWARE.md` (placement over core types).
