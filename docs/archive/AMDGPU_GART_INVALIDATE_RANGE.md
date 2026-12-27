# amdgpu: the TLB invalidation covered one page, so every GART comparison compared nothing (2026-12-27)

## Symptom

`gpu gart mtype=uc` and `mtype=nc` gave the same speed in every test. The same compiled kernels
(`userspace/hip/tests/cross-os`) on Linux read a 1 to 2 MiB buffer repeatedly at 510-650 GB/s; on Akuma at 114, which is
DRAM speed. The GPU's 2 MB L2 never had a hit, whatever the page table said. `mtype=nc` also crashed at a 512-token prefill.

## Cause

Two things, one hiding the other:

1. **`gpu gart` mapped all of `gpumem=` uncached** (`MTYPE_UC`), the safe choice when the driver was young.
2. **A second `gpu gart` had no effect.** An invalidation engine drops only pages inside its
   `GCVM_INVALIDATE_ENGn_ADDR_RANGE`. The range resets to 0..0 and we never wrote it. The engine acknowledged each
   request anyway, so the GPU went on using the translations cached since the first `gpu gart` of that boot.

So every comparison of fragment, big-K and memory type within one boot, on 26 and 27 December, ran its first setting throughout.
The crash was the mixture: translations replaced by ordinary eviction became cached, including the argument ring, which the CPU
writes without telling the GPU.

Found by dumping ~1,000 named GC registers on Linux (`amdgpu_regs` in debugfs, under load) and on Akuma (`gpu reg`) and
comparing. The cache configuration was identical. The `INVALIDATE` registers had been filtered out of the first
comparison as noise; a boot that happened to start with `mtype=mix` showed the L2 working and pointed back at them.

## Fix

- `gart::invalidate` writes the full range (`0xffff_ffff`, `0x1f`: what AMD's driver leaves in the engines) before each request.
  A host test checks it.
- `gpu gart` defaults to `mtype=mix`: cached, except the first 2 MiB (`GART_CONTROL`), which hold the HIP runtime's fence and
  argument ring. `Runtime::init` refuses to start if the ring is outside. `uc` and `nc` remain for comparisons.
- `gpu gart` takes all its options (two were read, a third was ignored), and `gpu reg SEG OFF [N]` reads registers.

## Verified

Switching back and forth in one boot now changes the results each way. Same machine code, ~2.93 GHz:

| | Linux | Akuma, uncached | Akuma, now |
|---|---:|---:|---:|
| 512 KiB read repeatedly, GB/s | 629 | 118 | **645** |
| 2 MiB read repeatedly, GB/s | 513 | 114 | **526** |
| random reads in 8 MiB, GB/s | 124 | 14 | **125** |
| random reads in 256 MiB, GB/s | 8.5 | 11.6 | 11.5 |
| gate/up weights streamed, GB/s | 112-115 | 118 | 117 |
| Q4 gate/up kernel, us | 180-182 | 191 | **171** |
| Q4 down, us | 109-113 | 104 | **101** |
| Q6 down, us | 124-126 | 119 | **116** |
| 8-column gate/up, us | 502-504 | 422 | **401** |
| launch, queued, us | 1.33 | 0.96 | 1.00 |

`llama-bench` at the 2400 MHz ceiling, alternating:

| tok/s | uncached | now |
|---|---:|---:|
| LFM3-1.7B tg128 | 75.4, 75.4 | **83.1, 83.0** |
| LFM3 pp512 | 954, 954 | 968, 968 |
| Ministral 3 3B tg128 | 38.9 | **41.9** |
| Ministral pp512 | 449 | 452 |

Matrix tests 102/102 and fusion tests 9/9 pass; decode perplexity is unchanged (59.2787). Of 20 recorded requests, 17 to 20 give the
same reply as an uncached run, which is also how far uncached runs differ among themselves.

**Page size, measured again** (the old table in `AMDGPU_LAUNCH_PATH_HANGS.md` is void). Streaming is within ~1 % either way, but 2 MiB
fragments are worth 5 % of decode: 82.5 and 82.3 tok/s against 78.3 and 78.2 with `frag=0`. Random reads in 256 MiB: 11.5 against
8.2 GB/s. Big-K 9 changes nothing with 2 MiB fragments and costs 4 % on the Q4 kernel with 4 KiB ones. Zero-copy weights in
scattered 4 KiB pages would therefore cost about 5 % of decode, not nothing.

## Still open

- `hipHostMalloc` and `hipMallocManaged` return cached arena memory. A kernel reading it directly after the CPU wrote it can see old
  data: only the copy functions set `host_wrote`. ggml only copies through such memory.
- Why Linux is slower on the model kernels has not been looked into; its fragments, placement and launch path all differ.
- Unsnooped pages, tested again after the fix: streaming reads stay at 120 GB/s, and a later test hung the GPU, probably on stale data. Not used.

## Background

- `AMDGPU_LAUNCH_PATH_HANGS.md`, `AMDGPU_DRIVER_LOG.md`, `LFM3_GPU_DECODE_840M.md`
- `userspace/hip/tests/driver-hunt/`: two model reviews that preceded this, and what they got right
