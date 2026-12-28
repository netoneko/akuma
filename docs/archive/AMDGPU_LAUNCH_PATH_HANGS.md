# amdgpu: the persistent launch path hung kernels on arguments that had not landed

Date: 2026-12-26. Machine: yoga7 (Radeon 840M, gfx1153), Akuma kernel e60e4ca0 (926bbb6d, `no-tests,yoga7`).
Fix: 9a5aa60e on `amdgpu-user` (`userspace/gpu-run`, `userspace/hip`, `crates/akuma-hip`).

## Symptom

`libamdhip64` launched every kernel through `gpu_run::dispatch_and_wait`, 21.7 us an empty launch. The
first faster path (`gpu_run::Launcher`) kept the queue open between launches: doorbell mapped once, shader
registers set once, one burst into the ring per launch. Launch cost fell to 4.8-6.5 us, but:

- `vaddtest` (one launch per process) passed in every mode;
- `gpubench`'s `readsum` (512 MiB streaming read, after 30+ empty launches) never completed. The CP had
  consumed every packet (`rptr == wptr`), the fence was never written, and `grbm_status` stayed busy. The
  queue was wedged: `gpu queue` failed `hqd load: Busy`, and the yoga was rebooted three times
  (Akuma -> Pop -> Akuma) to clear it.

Later runs showed a different face of the same bug: the very first launch of a process timed out with
`rptr=0x0 wptr=0x0` in the HQD and a published write pointer of 0x74, and a kernel that echoes its
arguments back reported `p=0 n=0` where the host had passed `p=0x10000001000 n=65536`.

## Ruled out

- **GFXOFF / lost registers.** Re-running `shader_setup` before every launch (`AKUMA_HIP_RESETUP=1`) still
  hung. A boot with GFXOFF forbidden broke even the old path, but that queue was very likely already wedged by
  the run before it.
- **The kernels.** Descriptors show no scratch, no dynamic stack. `readsum` passes under the old path at the
  same sizes.

## Bisect

On a fresh queue each time (`gpu queue; gpu gart` turned out to recover a wedged queue without a reboot),
`gpubench 3 1 diag`: three empty launches, then the argument echo.

| variant | empty launch | echo |
|---|---|---|
| mode 0 (old `dispatch_and_wait`) | 33.7 us | correct |
| mode 2 + split submit + remap doorbell per launch | 19.3 | correct |
| mode 2 + remap doorbell per launch | 15.0 | correct |
| mode 2 + split submit | 6.0 | **`p=0 n=0`, then timeout** |
| mode 1 (fence in VRAM) | 16.3 | **`p=0 n=0`, then timeout** |
| mode 2 | 6.0 | **`p=0 n=0`, then timeout** |
| mode 2 + print the write pointers before each launch | 13.0 | correct |
| mode 2 + re-read `Q_WPTR` from VRAM before each launch | 20.7 | correct |

Everything that cured it put **something between the last write to VRAM and the doorbell**: an `mmap`
syscall (the remap, and the old path's per-launch doorbell mapping), a `write` to stderr (the trace), or a
read through the VRAM BAR (the re-read). The old path had worked only because of its syscall.

## Cause

The ring, the write pointer and (in modes 1 and 2) the kernel arguments are written through the VRAM BAR
(BAR0), which `gpu-map` maps write-combining. The doorbell is a write to a different BAR. `store_fence`
(`sfence`) drains the CPU's write-combining buffers in order, but it does not wait for the writes to reach
the GPU, and nothing orders posted writes to two different BARs at the device. The doorbell could arrive
first; the CP then read packets or arguments that were not there yet. Arguments of zero explain the echo,
and a kernel streaming from address 0 with `n = 0`, or from a half-written packet, explains the hang.

Where the writes were held (the GPU's host data path, or the fabric before it) is not established. The fix
does not depend on it: a read through BAR0 cannot complete before the posted writes to BAR0 ahead of it.

## Fixes

1. **`Submitter::ring` reads back through BAR0 before the doorbell** (`userspace/gpu-run/src/lib.rs`):
   `w.u32_at(COMPUTE + Q_WPTR)` after the store fence. It costs ~0.5 us. This covers both `gpu run` and
   every HIP launch, since both submit through `Submitter`.
2. **The fence sequence is unique per process.** `Launcher` started every process at 0x5_0000_0000, and the
   fence word (in the arena, which outlives the process) still held the previous run's last value. The wait
   compares for equality, so the new run's launch with that same number would read as complete at once, and
   the program would reuse its arguments while the kernel still ran. Sequences now start from the monotonic
   clock (`0x5_0000_0000_0000 | (us & 0xffff_ffff) << 16`). This one was found by reading the code while
   bisecting; no run isolated it.
3. **`Arena::check` uses the size asked for** (`crates/akuma-hip`). The arena recorded the size rounded up
   to 256 bytes and checked against that, so a copy 64 bytes past the end of a 4000-byte buffer was allowed.
   `vaddtest 1000` caught it as soon as the faster launches let its copies race differently. It now keeps
   both sizes: the free list uses the rounded one, checks the asked-for one. New host test.

## Verified

After fix 1, on one queue, with no reboot between steps:

- `gpubench 30 1 diag`, five processes back to back: echo correct every time, GC idle after.
- Every mode, `gpubench 5000 512` plus `vaddtest` at 4096 and 16M, back to back:

| mode | empty launch | 512 MiB read (64 / 256 / 1024 groups) | vaddtest |
|---|---|---|---|
| 0, one-shot | 21.7 us | 112.0 / 116.6 / 116.0 GB/s | PASS |
| 1, launcher, fence in VRAM, full acquire | 11.5 | 112.9 / 115.2 / 117.0 | PASS |
| 2, fence in RAM | 6.5 | 112.7 / 114.1 / 113.8 | PASS |
| 3, kernel args in RAM, narrow acquire (the default) | 6.0 | 112.8 / 112.9 / 114.7 | PASS |

- With the default and fixes 2 and 3: `vaddtest` 1000 / 4096 / 16M PASS, `gpu run vadd` 4096 and 4M from RAM
  correct. About 20 000 launches in all, with no hang and no new line in `/var/log/gpu-refusals.log` beyond
  the tests' own deliberate bad pointers.
- `akuma-hip` 8 host tests, `akuma-amdgpu` 59; clippy clean; pre-commit hook passed.

## Still open

- **One hang that fix 1 was not yet there for, and the trace did not prevent:** a process started right
  after `echo smu=p:1c:b54 > /dev/power` (the clock floor) hung on its second launch even with the trace's
  syscall before each doorbell. A syscall is a delay, not an ordering, so a clock change widening the
  window is consistent with the cause. It has not recurred with the read-back, but it was not retried
  directly after a clock change.
- **Recovery is still a queue reload.** `gpu queue` + `gpu gart` recovers a wedged queue on the yoga without
  a reboot, but nothing kills a hung wave. `SQ_CMD` (0x111b) exists in the MIT GC 11.5 headers; its command
  values do not appear in any permissive source found so far.
**2026-12-28 update.** Mode 4 added queued launches and drains on host access (`bbf33e1a`).
Doorbell batching landed in `8c04b70b`. See [the runtime record](LFM3_GPU_DECODE_840M.md#the-runtime-draining-parking-and-a-comparison-that-was-not-one)
for the corrected comparison.

## Afterwards: GART page size does not change streaming bandwidth

**Void (corrected 2026-12-27).** Every row below ran with the first row's page table: the TLB invalidation did not work. Measured
properly, 2 MiB fragments are worth 5 % of decode: `AMDGPU_GART_INVALIDATE_RANGE.md`.

Measured the same session with `gpu gart frag=N bigk=N` (added for it), `gpubench 10 512`, two runs of three
grids per arm. The firmware leaves `GCVM_L2_CNTL3` at 0x8010000c (big-K fragment size 0); AMD's MIT
`gfxhub_v11_5_0_init_cache_regs` sets 9 or 6, so that was a second variable.

| PTE fragment | L2 big-K size | 512 MiB read, GB/s |
|---|---|---|
| 9 (2 MiB) | 0 (firmware) | 112.4-114.9 |
| 0 (4 KiB) | 0 | 111.6-114.5 |
| 9 | 9 | 111.7-114.7 |
| 0 | 9 | 112.2-114.2 |
| 9 | 0, set back | 112.6-114.4 |

All within run-to-run noise. A streaming read (decode's weight access) hides the GPU's page walks, so
zero-copy weights in scattered 4 KiB page-cache pages need no 2 MiB frames for bandwidth. A random-access
pattern was not tested. The Linux CPU-side numbers in the gym were also on 4 KiB pages (THP `madvise`,
`AnonHugePages: 0`), so they never compared the two.

## Background

- `docs/archive/AMDGPU_DRIVER_LOG.md`: the driver this runs on (queue, GART, `gpumem`).
- `docs/archive/CLAIMED_RAM_FORK_COW.md`: the previous gpumem bug.
- `overlays/yoga7/BUILDS.md`: the libamdhip64 (3b234349...), `gpu` (c8559df4...) and `gpubench` builds measured here.
