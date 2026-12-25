# Why llama.cpp runs slower on Akuma: source theories (2026-12-25)

Theories only, from a read-only reading of the Akuma tree at `3028d0c6` (branch `mic-yoga7`)
against the Pop!_OS comparison in the gym repo (branch `pop-results`: `docs/pop-results.md`,
`docs/akuma.md`, `evidence/akuma`, `evidence/pop`). Written by Codex (gpt-6.3-astra, high
reasoning) with no builds, runs or network; nothing here has been measured yet beyond what the gym
data already shows. Citations are `file:line` at `3028d0c6`. The gym paths are in that repo.

What the data already settles (gym `docs/pop-results.md`): decode is capped by powersaved's fabric
ceiling (8-thread tg128 44.7 tok/s at `fclk_max=1200`, 64.7 at 2000, Pop Balanced 66.3); all-core
prefill is not slower on Akuma; the zen4+BLAS collapse and the occasional 12-thread stall happen
on Linux too. The open gaps are few-thread prefill (1.2-1.3x) and startup (model load 2x,
context creation 7-13x).

---

My leading explanation is that **three largely independent mechanisms account for the three performance gaps**.

| Rank | Theory | Primarily explains | Confidence |
|---:|---|---|---|
| 1 | Fabric clock ceiling restricts sustained memory bandwidth | Decode | Very high |
| 2 | Scheduler placement ignores heterogeneous cores and SMT topology | 1–4 thread prefill | High |
| 3 | A displaced worker stalls the entire ggml thread pool | 12-thread collapse | High |
| 4 | Expensive anonymous page faults and physical-page allocation | Context creation | Medium-high |
| 5 | File-backed mmap incurs considerable work even with a warm cache | Model loading | Medium-high |
| 6 | Firmware-controlled CPU performance and CPPC policy differ | Few-thread prefill | Medium |
| 7 | BKL, scheduling and futex overhead amplify synchronization delays | Multithreaded performance | Medium |
| 8 | Small pages, TLB pressure and address-space switches | Residual decode and startup | Low-medium |
| 9 | Timer interrupts and idle-core wakeups disturb computation | Variance and synchronization | Low-medium |
| 10 | Incorrect memory caching or unfavorable physical placement | Residual decode | Low |

The strongest evidence is that changing one existing Akuma power setting recovers almost the entire eight-thread decode deficit against Pop Balanced, while leaving prefill essentially unchanged.

I conducted this as a read-only source investigation. I did not build, execute benchmarks, modify files, access the network, or consult external source trees.

## Measurement qualifications

Three details affect how confidently the results can be interpreted.

- **The original comparisons are not completely binary-identical.** The original Akuma zen4 llama-bench wrapper has hash `46b95414…`, whereas Pop and the later Akuma fabric experiments use `ccf8e742…`. Similarly, the Akuma `zen4-speed` runs use gym `10945211…`, while Pop uses `2e0dd0c2…`. The underlying llama.cpp implementation is reported as the same. The fabric experiment is consequently a particularly useful comparison.
- **The startup measurements have fewer independent samples than the JSONL suggests.** Gym opens the model once, creates one context, and reuses those timings across four inference rows. The first inference is the warmup. See gym `src/probe.c:188–211` and `src/probe.rs:65–77`.
- **There are some Akuma clock measurements.** Although `pop-results.md` says there is no clock record, gym `docs/akuma.md:331–336` records single runs of 3.41 and 4.23 GHz, a six-thread mean of 3.02 GHz, and a twelve-thread mean of 2.63 GHz.

The hash discrepancies are visible at line 8 of the respective gym run notes, particularly `20261224T200332Z-llama-bench-zen4-p1-9074.md`, `20261224T205931Z-llama-bench-zen4-fclk2000-p1-33229.md`, `20261224T215158Z-pop-llama-bench-zen4-p1-29825.md`, `20261224T184342Z-zen4-speed-1-796.md` and `20261224T221002Z-pop-speed-1-60360.md`.

---

## 1. The fabric clock ceiling is the dominant decode bottleneck

**Supported by source — very high confidence.**

### Mechanism

The Yoga's enabled power daemon explicitly selects the experimental adaptive policy. This policy has three fabric clock ceilings.

| Condition | Maximum FCLK |
|---|---:|
| Idle | 400 MHz |
| Sustained CPU load | 1000 MHz |
| Sustained heavy DRAM traffic | 1200 MHz |

The transition to 1200 requires three consecutive samples of at least 14 GB/s of DRAM traffic. There is no higher performance level in this policy.

The daemon submits the requested limit through `/dev/power`, which sends the SMU `SetSoftMaxFclkByFreq` message.

**Akuma source**

- `overlays/yoga7/rootfs/etc/herd/enabled/powersave.conf:10–11`
- `userspace/powersaved/src/policy.rs:33–65,85–106`
- `userspace/powersaved/src/main.rs:97–100,130–150`
- `crates/akuma-kernel-amd64/src/power.rs:662–667`
- `crates/akuma-amdgpu/src/lib.rs:56–61`

### Evidence

The interleaved eight-thread experiment is unusually convincing.

| Configuration | pp512 | tg128 |
|---|---:|---:|
| Akuma, ceiling 1200, pass 1 | 536.4 | 44.4 |
| Akuma, ceiling 2000, pass 1 | 524.9 | 64.8 |
| Akuma, ceiling 1200, pass 2 | 522.7 | 45.1 |
| Akuma, ceiling 2000, pass 2 | 531.5 | 64.5 |
| Pop Battery | 451.1 | 64.5 |
| Pop Balanced | 519.5 | 66.3 |
| Pop Performance | 584.5 | 75.1 |

Source: gym `docs/akuma.md:306–329`, `docs/pop-results.md:161–169`, and `evidence/akuma/llama-bench-zen4-fclk*.jsonl:1–2`.

The model contains 521,555,200 bytes of weights according to the raw llama-bench rows. A rough estimate assuming one model-sized weight traversal per decoded token gives:

| Decode rate | Equivalent weight bandwidth |
|---:|---:|
| 44.7 tok/s | 23.3 GB/s |
| 50.0 tok/s | 26.1 GB/s |
| 64.7 tok/s | 33.7 GB/s |
| 66.3 tok/s | 34.6 GB/s |
| 75.1 tok/s | 39.2 GB/s |

These are estimates of useful weight traffic, excluding other reads, writes, repacking and cache effects. The reported approximately 29 GB/s of measured DRAM traffic at the default policy is consistent with that scale.

The earlier policy calibration is especially interesting. Akuma's power experiment found that 1200 MHz was within approximately 4% of an unrestricted ceiling on its tested workloads, including a streaming `dd` workload. llama.cpp appears substantially more sensitive.

See `docs/archive/POWER_EXPERIMENT_YOGA7.md:479–503`.

### An important distinction

The experiment establishes the effect of the **requested fabric ceiling**. It does not establish that the memory clock itself increased proportionally.

The previous Yoga measurements showed 1200/1000 MHz FCLK/MEMCLK at the 1200 ceiling and approximately 1300–1800/950 MHz at the 2000 ceiling. Fabric bandwidth or latency could improve considerably while MEMCLK remains similar.

Furthermore, the firmware metrics during gym's manual runs were stale. The kernel returns the last metrics snapshot, and the daemon normally requests fresh copies.

See `crates/akuma-kernel-amd64/src/power.rs:673–678,752–755` and `userspace/powersaved/src/main.rs:145–150`.

### Cheap experiment

With powersaved stopped, repeat zen4 tg128 and pp512 at 1, 4, 8 and 12 threads with ceilings of 1000, 1200, 1600 and 2000.

Explicitly request `smu_metrics=1` through `/dev/power` before reading each `/proc/power` sample. Record actual FCLK, MEMCLK, DRAM traffic, socket power and display underflow.

**Prediction:** Most of the sustained multithreaded decode deficit disappears at the higher ceilings. Single-thread decode retains more sensitivity to CPU placement and boost.

---

## 2. The scheduler can put single-threaded inference on a compact core

**Supported by source — high confidence.**

### Mechanism

The actual shared scheduler performs a round-robin scan over runnable thread slots. It checks whether another CPU already owns a candidate and whether the current CPU is permitted to run it.

The amd64 eligibility function considers:

- Explicitly pinned threads.
- Affinity masks.
- Reserved cores.
- Idle threads.

There is no ranking by boost capability, core performance class, physical-core occupancy or SMT sibling occupancy in this selection path.

The scheduler simulator in `akuma-scheduler` should not be confused with the production picker.

**Akuma source**

- `crates/akuma-threading/src/lib.rs:2443–2482`
- `crates/akuma-sched-amd64/src/platform.rs:231–247`
- `crates/akuma-kernel-amd64/src/sched.rs:428–430`
- `crates/akuma-scheduler/src/lib.rs:8–12`

### Evidence

The frequency ratio between the two types of core is remarkably close to the observed performance ratio.

| Comparison | Ratio |
|---|---:|
| Full versus compact maximum clock, 4.67 / 3.43 GHz | 1.36 |
| Pop versus Akuma zen4 pp512, one thread | 1.33 |
| Pop versus Akuma gym prefill, one thread | 1.34 |
| Pop versus Akuma gym prefill, two threads | 1.26 |

The raw single-thread Akuma samples are even more suggestive:

- First pass: 119.8, 117.7, 112.9, **152.2, 148.9** tok/s.
- Second pass: 106.2, 117.8, 98.1, 112.2, 117.9 tok/s.
- Pop: approximately 155–157 tok/s throughout both passes.

Source: gym `evidence/akuma/llama-bench-zen4-p1.jsonl:1`, `-p2.jsonl:1`, and corresponding Pop rows.

Akuma has already demonstrated single-thread performance within about 3% of Pop's median. A permanent instruction-throughput disadvantage is therefore an unlikely explanation for the entire gap.

At four threads, placing two workers on SMT siblings while another physical core remains available could also reduce effective throughput. At twelve threads, both systems necessarily occupy every logical CPU, substantially reducing the importance of placement.

### Cheap experiment

Use the existing affinity syscall to run the same one-thread pp512 benchmark individually on every logical CPU, with a fixed fabric ceiling. Repeat with two and four threads using masks that select distinct physical cores, then masks that deliberately select SMT siblings.

The kernel supports affinity and inherits the mask on thread creation.

- `crates/akuma-kernel-amd64/src/usermode.rs:855–884`
- `crates/akuma-kernel-amd64/src/sched.rs:267–283`
- `crates/akuma-sched-amd64/src/platform.rs:284–289`

Check the actual Akuma CPU numbering first. Secondary CPU indices follow firmware MADT enumeration, so Pop's CPU numbers should not be assumed to identify the same cores without verification.

See `crates/akuma-kernel-amd64/src/smp.rs:472–495`. The last CPU used is exposed in `/proc/<pid>/stat` field 39 through `crates/akuma-vfs-glue/src/proc.rs:470–471` and `crates/akuma-procfs/src/lib.rs:207–212`.

**Prediction:** The one-thread results separate into two performance bands, approximately 115–120 and 150–157 tok/s. Pinning the fast cores removes most of the few-thread deficit.

---

## 3. The twelve-thread collapse is a barrier stall caused by displacement

**Supported by source — high confidence in the mechanism, medium confidence in the identity of the competing process.**

### Mechanism

With twelve runnable ggml workers on twelve logical CPUs, any additional runnable thread can displace a worker needed at the next barrier.

The production picker has no priority boost or run-next hint for a worker whose peers are waiting. The periodic timer requests rescheduling with a nominal 10 ms period, and user-mode preemption enters the scheduler through the BKL.

**Akuma source**

- `crates/akuma-threading/src/lib.rs:2443–2482`
- `crates/akuma-lapic-amd64/src/lib.rs:52`
- `crates/akuma-kernel-amd64/src/lapic.rs:86–104`
- `crates/akuma-kernel-amd64/src/sched.rs:530–550`

### Evidence

The original background sweep and foreground rerun behave like different workloads.

| zen4, twelve threads | Background | Foreground |
|---|---:|---:|
| pp512 | ~287 | 557.5 |
| tg128 | ~8 | 48.6 |

The first eight-thread samples in the same background sweep remained near 50 tok/s.

Source: gym `docs/akuma.md:259–271`, `evidence/akuma/llama-bench-zen4-p1.jsonl:5–8`, `-p2.jsonl:5–8`, and `-t12fg-p1.jsonl:1–2`.

A normal 48.6 tok/s decode takes approximately 20.6 ms per token. A collapsed 8.2 tok/s decode takes approximately 122 ms. The difference is about ten nominal scheduling ticks per token.

That is a plausible scale for repeated barrier stalls across a token's computation. It does not prove that each delay lasted one tick.

Pop's isolated 17 tok/s twelve-thread sample supports the general vulnerability of this workload to interference.

### Cheap experiment

Run foreground tg128 at 10, 11 and 12 threads. Repeat with one deliberate, continuously runnable background computation pinned to a known logical CPU.

Collect per-process CPU usage and `switch_ins` from `/proc/<pid>/status`, supported by `crates/akuma-kernel-amd64/src/sched.rs:2255–2259` and `crates/akuma-procfs/src/lib.rs:255–256`.

**Prediction:** Twelve threads degrade disproportionately. Eleven workers restricted to the remaining CPUs recover nearly all their performance.

This would distinguish ordinary oversubscription from a scheduler defect that appears merely because twelve workers exist.

---

## 4. Anonymous allocation and first-touch faults dominate context creation

**Supported by source — medium-high confidence.**

### Mechanism

This is my leading explanation for the unusually expensive context creation.

Akuma's anonymous memory allocation has two paths.

| Allocation | Behavior |
|---|---|
| Ordinary anonymous mapping up to 16 pages | Eager allocation and zeroing |
| Larger private anonymous mapping | Lazy, with allocation on first touch |
| Heap growth through `brk` | Eager page-by-page allocation |
| `MAP_POPULATE` anonymous mapping | Eager allocation |

See `crates/akuma-config/src/lib.rs:515`, `crates/akuma-syscalls-mem/src/mmap.rs:66–87`, `crates/akuma-syscalls-glue/src/mem.rs:480–482,600–614,653–655`, and `crates/akuma-exec/src/process/mod.rs:1331–1378`.

For an anonymous demand fault, the amd64 kernel performs the following operations:

1. Enters the BKL and records fault statistics.
2. Finds the corresponding mapping through the region table.
3. Allocates a physical page through the locked PMM.
4. Zeroes the page.
5. Checks whether another mapping already exists.
6. Registers the frame in the address-space ledger.
7. Installs the page-table entry and invalidates the local translation.

Relevant implementation:

- `crates/akuma-kernel-amd64/src/idt.rs:605–655`
- `crates/akuma-kernel-amd64/src/mm.rs:313–325,391–401,584–634`
- `crates/akuma-mmap/src/region.rs:513–518`
- `crates/akuma-pmm/src/lib.rs:1891–1899,2126–2129`
- `crates/akuma-user-space/src/lib.rs:101,152–169`
- `crates/akuma-mmu/src/lib.rs:2999–3024,3507–3516`

The important detail is that anonymous demand faults populate **one 4 KiB page at a time**, and their service is serialized through the BKL.

The shared memory syscall bodies do have a default-enabled BKL release mechanism, but the amd64 page-fault handler independently acquires the lock.

See `crates/akuma-syscalls-glue/src/mem.rs:25–55,557`, `crates/akuma-bkl/src/policy.rs:100–114`, and `crates/akuma-kernel-amd64/src/idt.rs:615–620`.

### Zeroing has an additional cost

`zero_and_clean` writes zeroes and invokes a cache-clean abstraction. On amd64, the per-cache-line cleaning primitive does nothing, but the final barrier becomes an `mfence`.

- `crates/akuma-frame-raw/src/lib.rs:41–65`
- `crates/akuma-cpu/src/lib.rs:881–891,984–991`

Batch allocations also invoke the zero-and-clean operation separately for every frame.

See `crates/akuma-pmm/src/lib.rs:2486–2514`.

### Evidence

Gym's context creation measurements are:

| Threads | Pop | Akuma | Extra time |
|---:|---:|---:|---:|
| 1 | 8.6 ms | 64.5 ms | 55.9 ms |
| 4 | 9.3 ms | 76.4 ms | 67.1 ms |
| 8 | 8.8 ms | 74.2 ms | 65.4 ms |
| 12 | 8.6 ms | 114.4 ms | 105.8 ms |

Source: gym `docs/pop-results.md:129–144`.

For scale, if context initialization touches 64 MiB of fresh anonymous memory, that is 16,384 pages. An additional four microseconds per page produces 65.5 ms of additional time.

That is an illustrative calculation. The actual context allocation size and fault count have not been measured.

The large penalty at one thread makes worker synchronization alone an unlikely explanation.

### Cheap experiment

Use the existing `mem_fault_cost` probe, which separately measures eager mapping, lazy reservation and the incremental cost of demand faults.

See `userspace/probes/memprobe/c/mem_fault_cost.c:85–116,178–195,216–231`.

Compare its results against the kernel's existing fault accounting:

- `[FAULTSTAT]` includes BKL wait and service time.
- The separate file-fault counters permit estimation of anonymous fault costs by differencing totals.

See `crates/akuma-kernel-amd64/src/sched.rs:1139–1180`.

A diagnostic boot with `strace_nr=9,12,28` would also reveal mmap, brk and madvise calls. The numbers are defined in `crates/akuma-syscalls-abi/src/lib.rs:482–489`, and the trace is implemented at `crates/akuma-kernel-amd64/src/boot.rs:499–501` and `usermode.rs:737–743`.

Run timing measurements separately from tracing.

**Prediction:** Anonymous fault count multiplied by measured per-fault cost accounts for a substantial fraction of the extra 50–100 ms.

---

## 5. Warm file-backed mmap is still expensive

**Supported by source — medium-high confidence.**

### Mechanism

The file-backed mmap implementation is lazy by default.

- `crates/akuma-config/src/lib.rs:531`
- `crates/akuma-syscalls-glue/src/mem.rs:616–644`

The amd64 file fault path reads ahead sixteen pages, corresponding to 64 KiB.

A roughly 520 MB model therefore represents approximately:

- 127,000 individual 4 KiB pages.
- 8,000 sixteen-page fault windows for a sequential first traversal.

See `crates/akuma-kernel-amd64/src/mm.rs:675–706`.

There are three potential sources of overhead.

### A. A file-page-cache hit still requires substantial kernel work

For an eligible read-only page, a cache hit avoids allocation, disk I/O and copying. It still requires a cache lookup, a reference-count increment, an address-space lookup, frame adoption and PTE installation.

The shared cache uses a locked lookup keyed by file identity and offset. The process frame ledger is a locked `BTreeMap`.

- `crates/akuma-fpcache/src/lib.rs:321–350`
- `crates/akuma-kernel-amd64/src/mm.rs:745–760,790–805,911–925`
- `crates/akuma-user-space/src/lib.rs:101,152–169`

The base file-page-cache capacity is one-eighth of physical RAM, with additional elasticity.

See `crates/akuma-config/src/lib.rs:437` and `crates/akuma-fpcache/src/lib.rs:189–207,246–274`.

I would initially suspect the cost of mapping resident pages over insufficient cache capacity, assuming a reasonably unconstrained machine.

### B. `MADV_WILLNEED` may perform a large, unproductive scan

This is one of the more interesting findings in the source.

The implementation walks the requested range in 4096-byte increments, checking existing translations and looking up lazy mappings. It prefaults anonymous mappings only. File-backed mappings remain on the demand-fault path.

The source explicitly mentions llama.cpp's use of `posix_madvise(WILLNEED)` over an entire model mapping.

See `crates/akuma-syscalls-glue/src/mem.rs:1156–1195` and `crates/akuma-exec/src/process/children.rs:1157–1166,1267–1269`.

If this llama.cpp build issues that advice, Akuma may perform approximately 127,000 page checks before the first actual traversal, followed by the ordinary file faults.

That is a plausible additional startup cost even when every model page is resident.

### C. A cache miss involves several layers of work

The first miss in a fault window triggers allocation and zeroing of a temporary buffer, an inode-based read, and allocation, zeroing and copying into individual destination frames.

The ext2 implementation resolves logical-to-physical blocks into a vector, checks its own block cache and coalesces contiguous uncached reads.

- `crates/akuma-kernel-amd64/src/mm.rs:815–869,543–557`
- `crates/akuma-kernel-amd64/src/fd.rs:850–852`
- `crates/akuma-vfs-glue/src/lib.rs:1015–1028`
- `crates/akuma-ext2/src/ext2.rs:3750–3758,3789–3800,3817–3853`

The distinction between the ext2 block cache and the shared file-page cache matters. An ext2 cache hit can still involve copying data into a newly allocated file-mapping frame.

### Evidence

Gym records approximately 0.49–0.77 s for model loading, against a typical Pop warm result of 0.26 s. Even Pop's cold measurement is only 0.35 s.

At eight threads, the difference is approximately 366 ms. Spread over 127,000 pages, that corresponds to roughly 2.9 microseconds of extra work per page, or approximately 46 microseconds per sixteen-page window.

These are plausible costs for the combination of operations above. However, gym's `load_s` also includes backend initialization and llama.cpp's own model processing.

### Cheap experiment

Use Akuma's existing `mmap_file` probe against `q.gguf`, repeatedly, beginning with a fresh boot.

It maps the file read-only and touches precisely one byte per page.

See `userspace/probes/forktest/c_stress/mmap_file.c:51–74`.

Collect deltas of `[FAULTSTAT]` fields `file_faults`, `pages`, `shared` and `file_service`. The print implementation is at `crates/akuma-kernel-amd64/src/sched.rs:1170–1179`.

Also check whether gym issues a model-sized `MADV_WILLNEED` using the syscall trace described above.

**Prediction:** If the warm page-touch probe itself remains hundreds of milliseconds slower, the kernel mapping path is implicated. If it becomes inexpensive, attention should shift to anonymous allocations, the advice scan and llama.cpp's model initialization.

---

## 6. CPPC policy and boost behavior contribute to the few-thread gap

**Speculative — medium confidence.**

### Mechanism

A significant finding is that powersaved's normal adaptive policy does not set an EPP value. Its control loop manages fabric, idle, polling and display settings.

The kernel detects CPPC availability at boot but leaves the firmware's existing performance policy in effect until an explicit `epp=` request.

When requested, the kernel constructs an autonomous CPPC request.

| CPPC field | Requested value |
|---|---|
| Desired performance | 0, autonomous |
| Minimum performance | Reported lowest |
| Maximum performance | Reported highest |
| EPP | User-selected value |

**Akuma source**

- `userspace/powersaved/src/main.rs:130–154`
- `crates/akuma-kernel-amd64/src/power.rs:168–208`
- `crates/akuma-cppc-amd64/src/lib.rs:52–58,83–90`
- `docs/archive/POWER_EXPERIMENT_YOGA7.md:381–391`

There are two subtleties:

1. The request is constructed using capabilities read on the CPU handling the write, then the same packed request is distributed to the other CPUs.
2. Other CPUs apply a pending request from their idle loops, so writing EPP while all CPUs are occupied may leave a temporary mixture of policies.

See `crates/akuma-kernel-amd64/src/power.rs:199–238` and `sched.rs:1266–1269`.

The first point could matter if CPPC capabilities differ among the heterogeneous cores. The actual differences need to be measured.

### Evidence

The dependent-add clock probe reported:

| Threads | Akuma | Pop |
|---:|---:|---:|
| 1 | 3.41, 4.23 GHz | 3.31, 4.09, 4.57 GHz |
| 6 | 3.02 GHz mean | 3.51 GHz mean |
| 12 | 2.63 GHz mean | 3.28 GHz mean |

Source: gym `docs/akuma.md:331–336`, `docs/runs/pop-clock.txt:1–5`.

The six-thread Akuma run also reached 4.50 GHz on one worker. This weakens any theory that boost is categorically unavailable.

The twelve-thread frequency result conflicts with Akuma's superior twelve-thread prefill. The add-chain probe estimates effective execution rate, including scheduling delays, and cannot directly establish the frequencies during AVX-512 inference.

### Cheap experiment

Pin a single worker to a confirmed full core. Hold FCLK at the same ceiling throughout. Compare:

1. Fresh boot with firmware policy.
2. `epp=128`.
3. `epp=0`.
4. `epp=255`.

Apply settings through `/dev/power`, allow the machine to idle, and confirm `cppc_cores` has reached the online CPU count before benchmarking.

The kernel exposes CPPC capabilities, request fields and applied-core counts through `crates/akuma-cppc-amd64/src/lib.rs:108–125`.

**Prediction:** If EPP 0 materially improves pinned single-thread performance, firmware performance selection explains part of the gap. If pinning alone produces near-Pop performance, placement is the stronger explanation.

---

## 7. The BKL and futex implementation amplify synchronization costs

**Supported by source — medium confidence as a secondary contributor.**

This deserves careful attention because the architecture-independent policy and the amd64 execution path can give different impressions.

### What happens on `sched_yield`

On amd64, the syscall handler acquires the BKL before dispatch. `SchedYield` calls the machine scheduler directly.

The yield path:

1. Services any pending shootdown.
2. Releases the BKL.
3. Executes four spin-loop iterations.
4. Reacquires the FIFO ticket lock.
5. Scans for another runnable thread.
6. Returns to the original thread if no eligible alternative exists.

A yield can therefore cost two BKL acquisitions even when no useful context switch happens.

See:

- `crates/akuma-kernel-amd64/src/usermode.rs:546–560,768–774`
- `crates/akuma-kernel-amd64/src/usermode/dispatch.rs:980–985`
- `crates/akuma-kernel-amd64/src/sched.rs:2321–2325,2367–2377`
- `crates/akuma-kernel-amd64/src/smp.rs:316–322,365–374`
- `crates/akuma-bkl/src/sync.rs:511–528`
- `crates/akuma-threading/src/lib.rs:3291–3305,3846–3851`

If several ggml workers repeatedly enter `sched_yield`, they can produce considerable contention while all are waiting for one worker.

### What happens on futex wait and wake

The shared BKL policy includes FUTEX among the syscalls eligible for opting out of the lock (`crates/akuma-bkl/src/policy.rs:219–235`).

However, the amd64 syscall entry explicitly acquires the lock, forwards FUTEX directly to shared glue, and the futex body has no equivalent of the memory management syscall's explicit BKL-drop guard in the path examined.

See `crates/akuma-kernel-amd64/src/usermode.rs:555–559`, `usermode/dispatch.rs:1102–1107,1466–1468`, and `crates/akuma-syscalls-glue/src/lib.rs:521–530,962`.

The actual operations are:

| Operation | Kernel behavior |
|---|---|
| WAIT | Validate the address, acquire the global waiter-table lock, read and compare the futex word, enqueue or return `EAGAIN` |
| Blocking | Park the thread and transfer execution to another runnable thread or idle |
| WAKE | Remove matching waiters into a vector, release the waiter-table lock, wake each selected handle |
| Untimed WAIT | Revalidate using a rolling 200 ms deadline |

Sources:

- `crates/akuma-syscalls-glue/src/sync.rs:66–67,294–308,357–376,646–679,714–735,838–840`
- `crates/akuma-syscalls-sync/src/table.rs:127–141`
- `crates/akuma-syscalls-sync/src/deadline.rs:21,76–81`
- `crates/akuma-threading/src/lib.rs:4547–4561,4632–4645`

A parked worker does **not** monopolize the BKL for its entire sleep. The expensive parts are kernel entry, queue manipulation, scheduling and resumption. The 200 ms revalidation deadline is a fallback mechanism, not the normal wake latency.

### AVX-512 adds switch cost

The amd64 switch path saves and restores extended register state. On this Yoga, the enabled state image is 2,432 bytes.

- `crates/akuma-sched-amd64/src/platform.rs:204–218`
- `docs/archive/AMD64_AVX512_STATE.md:33–44,58–59`

This is additional work on actual switches. There is little evidence for AVX-512 state handling as an independent steady-state bottleneck given the excellent multithreaded prefill results.

### Evidence against this being the primary decode explanation

Gym's Akuma `--poll 0` and `--poll 50` foreground results are broadly similar. Pop's `--poll 0` and `--poll 100` results are virtually identical at eight threads.

Most importantly, Akuma reached 64.7 tok/s with its existing scheduler and synchronization implementation.

### Cheap experiment

At a fixed 2000 MHz fabric ceiling, run poll 0, 50 and 100 at eight and twelve threads, both unloaded and with controlled background contention.

Use the existing `wakelat` probe's futex, futex-plus-busy and four-thread ring measurements to characterize the synchronization path independently.

See `userspace/probes/forktest/c_stress/wakelat.c:10–22`.

For long-running tests, inspect `[PSTATS]` syscall counts. Its timing begins after the initial BKL acquisition, and blocking durations are included. Consequently, it cannot directly measure time queued for initial BKL entry.

See `crates/akuma-kernel-amd64/src/usermode.rs:559,602–604,724–732` and `crates/akuma-exec/src/process/stats.rs:147–163`.

**Prediction:** Synchronization costs become much more visible with competing runnable work than in an uncontended eight-thread decode.

---

## 8. Small pages and TLB churn can explain some residual performance loss

**Speculative — low-medium confidence.**

### Mechanism

The amd64 user address-space implementation uses four-level page tables and 4 KiB user leaves. The mapping path descends to the final PT and does not create 2 MiB user mappings.

`MADV_HUGEPAGE` falls into the ignored-advice behavior.

- `crates/akuma-pagetable/src/amd64.rs:1–13,180–203`
- `crates/akuma-mmu/src/lib.rs:2999–3024,3889–3893`
- `crates/akuma-syscalls-mem/src/madvise.rs:23–24,42–45`
- `crates/akuma-syscalls-glue/src/mem.rs:1255–1259`

For the model alone:

| Mapping granularity | Approximate translations |
|---|---:|
| 4 KiB | 127,000 |
| 2 MiB | 249 |

The 4 KiB mapping requires roughly 1 MiB of leaf PTE storage. It puts substantial pressure on translation caches during a streaming traversal.

There is another difference. Akuma deliberately does not use PCID. Switching to a different address space reloads CR3 and discards non-global translations. The normal scheduler avoids the reload when the address-space root is unchanged.

See `crates/akuma-mmu/src/lib.rs:3390–3401`, `crates/akuma-sched-amd64/src/platform.rs:44,170–183`, and `crates/akuma-kernel-amd64/src/sched.rs:155–164`.

### TLB invalidation is particularly relevant during startup

The amd64 mapping implementation locally executes `invlpg` for every installed page, including the nominal no-flush batch mapping path. Eager mmap subsequently requests a range flush.

- `crates/akuma-mmu/src/lib.rs:3021–3024,3564–3581`
- `crates/akuma-syscalls-glue/src/mem.rs:746–756`

For remote invalidation, the shootdown implementation normally targets CPUs using the same address space. A receiving CPU performs a full non-global TLB invalidation and acknowledges it.

- `crates/akuma-kernel-amd64/src/shootdown.rs:106–108,132–142,165–195`
- `crates/akuma-mmu/src/lib.rs:4468–4487`

This means frequent mapping changes can be costly. Ordinary reads from already resident model pages do not execute those mapping operations.

### Evidence

The translation theory has two significant weaknesses:

1. Pop's THP setting was `madvise`. There is no measurement showing that Pop's GGUF mapping actually used huge pages.
2. The same Akuma 4 KiB mappings reached approximately 97–98% of Pop Balanced's eight-thread decode rate after the fabric change.

Consequently, I would investigate this as a residual effect and a contributor to startup cost.

### Cheap experiment

With the fabric ceiling fixed, use a resident-memory probe that measures page-strided accesses across progressively larger working sets, both in isolation and while another process is scheduled repeatedly. Compare against sequential streaming accesses.

For inference itself, compare steady-state decode in a long-lived process against repeated short invocations, keeping worker affinity constant.

**Prediction:** Translation pressure will become more apparent with large page-strided working sets and cross-process scheduling. A large degradation confined to first traversal would favor mapping overhead instead.

---

## 9. Timer interrupts and idle-core wakeups introduce avoidable jitter

**Supported by source — low-medium confidence as a throughput contributor.**

### Mechanism

The nominal LAPIC timer period is 10 ms. Every running core requests rescheduling on a tick.

A tick interrupting user mode also acquires the BKL to process pending signals. The preemption path may subsequently acquire it again and enter the scheduler.

- `crates/akuma-lapic-amd64/src/lib.rs:52`
- `crates/akuma-kernel-amd64/src/lapic.rs:86–104`
- `crates/akuma-kernel-amd64/src/idt.rs:1359–1368,1401–1405`
- `crates/akuma-kernel-amd64/src/sched.rs:530–543`

At twelve continuously busy logical CPUs, that represents approximately 1,200 nominal timer interrupts per second, before other interrupt sources.

A synchronized computation can amplify the cost of even short interruptions when every worker must wait for the interrupted worker.

### Idle behavior

The idle loop releases the BKL, announces that it is halted, checks again for runnable work, and normally enters `sti; hlt; cli`. It can use one-shot timers for earlier deadlines and longer idle budgets.

- `crates/akuma-kernel-amd64/src/sched.rs:1229–1289`
- `crates/akuma-cpu/src/lib.rs:1202–1216`
- `crates/akuma-kernel-amd64/src/lapic.rs:420–450,458–483`

The current wake path deserves emphasis. It sends a wake IPI to a halted core and separately attempts to wake the thread's last CPU if halted.

- `crates/akuma-threading/src/lib.rs:4230–4251`
- `crates/akuma-kernel-amd64/src/sched.rs:452–461`
- `crates/akuma-kernel-amd64/src/smp.rs:698–735`

Thus, a normal futex worker wake need not wait for a periodic tick. When all CPUs are busy, these halted-core kicks cannot immediately displace an executing thread.

The current powersaved policy sets `idlesleep=0` in both candidates and changes `deadline_bsp` according to recent input and load.

See `userspace/powersaved/src/policy.rs:15–31`.

### Cheap experiment

Hold FCLK fixed and compare `deadline_bsp=0` and `deadline_bsp=1` with `idlesleep=0` at one, four and eight threads. Record `cpu_irqs`, halted time, and the distribution of individual benchmark samples.

The combined interrupt counter is implemented at `crates/akuma-kernel-amd64/src/power.rs:268–278`.

I would avoid enabling `idlemwait=1` on this laptop. The previous Yoga experiment recorded immediate returns from MWAIT, approximately 30 W of package power and very little halted time.

See `docs/archive/POWER_EXPERIMENT_YOGA7.md:195–213`.

**Prediction:** These settings affect jitter and occasional slow samples more strongly than the median sustained decode rate.

---

## 10. Memory-type mistakes or physical-page placement are unlikely primary causes

**Speculative — low confidence.**

### PAT and MTRR

The ordinary user mapping path explicitly selects `MemAttr::WriteBack`. Its PTE encoder leaves the cache-type selector bits clear for writeback RAM.

The framebuffer driver programs PAT index 4 for write combining, separate from the ordinary writeback mapping.

- `crates/akuma-mmu/src/lib.rs:3488–3490`
- `crates/akuma-pte-amd64/src/lib.rs:45–53,138–170`
- `crates/akuma-drivers-amd64/src/fbcon.rs:317–318,341–349`

I found no affirmative evidence that ordinary inference buffers are mapped uncached or write-combining.

The effective type still depends on the actual hardware PAT and MTRR state. A source inspection cannot establish the firmware's register values.

### Cache flushing

The apparent cache-clean operation during frame allocation resolves to an amd64 fence, as discussed in theory 4. The file-cache hit path explicitly ignores instruction-cache maintenance on x86.

See `crates/akuma-kernel-amd64/src/mm.rs:790–801` and `crates/akuma-cpu/src/lib.rs:984–991`.

There is no corresponding per-token cache flush in the resident-page access paths examined.

### Physical placement

The physical allocator scans a bitmap using a next-free hint. Its normal single-page allocation selection does not take core identity or NUMA locality as an input.

See `crates/akuma-pmm/src/lib.rs:651–680,1891–1899`.

Fragmentation, memory-controller interleaving and placement-dependent bandwidth remain possible. Their importance on this particular APU is unmeasured.

### Cheap experiment

Compare a large anonymous streaming-memory benchmark against the same size file-backed, fully resident mapping, at a fixed fabric ceiling. Repeat across boots and after substantial unrelated allocation activity.

The existing Yoga power experiment's large-block streaming test provides a starting point (`docs/archive/POWER_EXPERIMENT_YOGA7.md:481–495`).

**Prediction:** A systemic cache-type error would produce a much larger and more persistent bandwidth deficit, including with the fabric ceiling opened. Strong dependence on allocation history would increase the credibility of physical-placement effects.

---

# What I would measure first

If only a few additional runs are available, I would prioritize them in this order.

| Priority | Experiment | Question answered |
|---:|---|---|
| 1 | Pinned one-thread pp512 on every logical CPU at fixed FCLK | Does core type explain the single-thread gap? |
| 2 | tg128 at 1, 4, 8, 12 threads with 1200/1600/2000 ceilings and fresh SMU samples | How much decode deficit survives the fabric change? |
| 3 | Warm `mmap_file` and `mem_fault_cost`, with `[FAULTSTAT]` deltas | Are startup costs primarily anonymous faults or file mapping? |
| 4 | Pinned full-core pp512 under firmware policy, EPP 128 and EPP 0 | Does CPPC improve performance independently of placement? |
| 5 | Controlled oversubscription with 11 versus 12 workers | Can the catastrophic barrier collapse be reproduced? |
| 6 | Poll sweep and `wakelat` with fixed power policy | How much synchronization overhead remains? |

# What source alone cannot determine

The remaining uncertainties are substantial enough that I would avoid assigning precise percentages of the total slowdown to individual kernel paths.

- **Actual core residency.** The existing benchmark rows do not identify which logical CPU ran each worker or how often it migrated.
- **Actual delivered frequency.** The dependent-add probe cannot distinguish frequency, scheduling displacement and instruction throughput. There are no simultaneous per-worker APERF/MPERF measurements.
- **Actual fabric and memory clocks during the manual runs.** The stale metrics prevent separating FCLK, MEMCLK and other firmware-controlled changes.
- **Huge-page usage on Pop.** The enabled policy alone does not establish whether the model or repacked buffers used large pages.
- **The true memory access pattern.** The llama-bench rows report repacking enabled, so the hottest weight accesses may include anonymous repacked buffers in addition to the GGUF mapping.
- **The allocation breakdown during context creation.** The amount of anonymous memory touched, number of faults, `brk` growth, allocator behavior and thread initialization costs remain unknown.
- **The actual BKL contention.** Source establishes where serialization can occur. It does not establish how many cycles this workload spends waiting for it.
- **The competing process during the original collapse.** The terminal activity explanation fits the data, but no contemporaneous CPU accounting proves it.
- **Equivalent power consumption.** Pop's 9.5 W is a profile-run package-power mean. Akuma's inference-specific power at the open ceiling was not measured reliably. Matching throughput does not yet establish matching energy efficiency.

**Overall judgment:** The fabric ceiling is sufficient to explain almost the entire measured eight-thread decode deficit against Balanced. Heterogeneous-core placement is the strongest remaining explanation for poor few-thread prefill. The unusually expensive context creation deserves a separate memory-management investigation, particularly the serialized 4 KiB anonymous fault path. The scheduler and BKL are credible amplifiers of interference and tail latency, with substantially weaker evidence that they impose a universal inference throughput penalty.
## Background

- gym `docs/pop-comparison.md` (the plan), `docs/pop-results.md` (the measurements)
- [POWER_EXPERIMENT_YOGA7.md](POWER_EXPERIMENT_YOGA7.md) — the fabric clock ladder
- [AMD64_AVX512_STATE.md](AMD64_AVX512_STATE.md) — the zen4 plugin's state
