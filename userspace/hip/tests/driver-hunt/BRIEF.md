# Brief: hunt for lost performance in an inference-only GPU stack

You are reviewing the whole GPU path of a small operating system that has its own userspace driver for an AMD Radeon 840M
(gfx1153, RDNA3.5, 4 CU = 2 WGP = 8 SIMD32, up to 2.9 GHz, GL2 cache, shared LPDDR5X system memory). It runs one thing: LLM
inference (LFM3-1.7B Q4_K_M, 1.0 GB of weights read per token). Theorycraft: read the code, form hypotheses, and rank them. You
cannot run anything on the hardware. Every hypothesis needs a cheap experiment that would kill it.

Everything is in `src/` (a copy; do not change it):
- `crates/akuma-amdgpu/src`: rings, PM4, PSP firmware load, `compute.rs` (GFXHUB/VM init, MEC queue, HQD/MQD), `gart.rs` (page table)
- `crates/akuma-gpudev`, `crates/akuma-drivers-amd64/src/amdgpu.rs`, `crates/akuma-kernel-amd64/src/gpudev.rs`: the kernel's side
- `userspace/gpu` (bring-up tool: `gpu psp ring; psp load; queue; gart`), `userspace/gpu-map`, `userspace/gpu-run` (dispatch), `userspace/hip` (our HIP runtime)
- `mmvq-rdna35.cu`, `mm.cu`: the llama.cpp kernels; `rate.hip`: instruction rate test
- `docs/archive/*.md`: what was tried and measured. READ THESE FIRST; do not propose what they already settled.

## Measured facts (2026-12-27, GPU at 2.4 GHz)
- One token: ~13.2 ms, about 400 launches (host 5-6 us a launch, asynchronous), memory reads dominate. Weights alone, no math:
  157 us for 17.7 MB (113 GB/s) in the best layout, 85-105 GB/s in others. Whether ~113 GB/s is DRAM, fabric, GL2 or TLB is NOT known.
- Raising the memory/fabric clock from the driver is done (FCLK/MEMCLK already at the top while busy). GPU clock 2.4 -> 2.9 GHz gives only 4-6 %.
- Clocks an instruction and SIMD: any VALU 1.0; VOPD of two dot2acc 2.0; ds_load_b32 2, b64 4, b128 12; v_wmma_f32_16x16x16_f16 36.
- Batching doorbells: no gain in sustained decode. Parking on fences instead of polling: less CPU power, same speed.
- GART: one flat level of 4 KiB PTEs in context 0, fragment field 9 (2 MiB) by default, MTYPE NC, `ENABLE_L2_FRAGMENT_PROCESSING` = 0.
- Speculative rounds of 8 tokens cost ~2.5 tokens' time and are sensitive to fixed overhead.

## Areas to cover (a reviewer's list)
Command submission (queue writes, doorbells, barriers, ACQUIRE_MEM, cache actions between dispatches); GPU virtual memory (page size,
UTCL1/UTCL2 misses, fragments, PDE-as-PTE, table placement and its memory type); allocation (placement, alignment, channel/bank
interleave, contiguous physical memory); coherency (needless flushes, snooping, MTYPE, GLV/GL1/GL2 policy bits, the SPM/no-alloc
bits); clocks; scheduling (idle gaps between dispatches, CU masks, waves limits, queue priority/quantum, TG split/WGP mode, scratch
or prefetch settings in the program registers); fences (polling, wakeups). First targets: page tables and memory attributes. Also
design the experiment comparing this driver with Linux on the same machine with identical machine code, layout and clocks.

## Rules
- NEVER open, fetch or quote GPL/LGPL source (Linux kernel C files outside MIT-licensed headers, ROCm GPL parts, glibc, ...). AMD's
  ISA/register documents, MIT-licensed amdgpu files, LLVM and Mesa are fine; name your source and say when it is from memory.
- Do not claim a register bit's meaning you are not sure of: mark it UNSURE.
- Cite code as file:line. Separate what the code says, what is measured, and what you infer.
- Do not look outside this directory.

## Write REPORT-<your name>.md
1. Top ten hypotheses, best first: what the code does now (file:line), why it may cost, estimated gain in % of a token (with the
   arithmetic), the exact experiment (what to change, what to measure, what result kills it), risk of hanging the GPU.
2. Bugs or hazards you noticed (wrong even if not slow).
3. The Akuma-versus-Linux experiment.
4. What you checked and found fine, one line each.
