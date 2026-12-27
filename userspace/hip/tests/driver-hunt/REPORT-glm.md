# REPORT-glm -- lost performance in the Akuma GPU stack (Radeon 840M, gfx1153)

Scope: the GPU path of LFM3-1.7B Q4_K_M decode under Akuma's userspace driver + HIP shim:
one token ~13.2 ms at 2.4 GHz, ~400 launches, 1.04 GB of weights read per token.
Read first: docs/archive/{LFM3_GPU_DECODE_840M,AMDGPU_DRIVER_LOG,AMDGPU_LAUNCH_PATH_HANGS}.md.
Settled there (not re-proposed): GPU clock ceiling/floor and sppt, FCLK/MEMCLK ladder,
batched doorbells, fence parking, launch cost 21.7 -> 6 us, GART fragment/big-K for
*streaming* bandwidth, weight layouts ("one run of memory") to 113 GB/s, speculative-round
sampling cost (top-k fix).

Code read line-by-line: akuma-amdgpu (compute.rs, gart.rs, codeobj.rs, gc11.rs),
gpu-run/src/lib.rs (whole), hip/src/runtime.rs (whole), hip/src/abi.rs (first half),
gpu/src/main.rs (queue/ping/gart commands), plus the docs. Files the sandbox's noisy output
channel did not deliver (akuma-amdgpu/lib.rs, psp.rs, gpu-map, kernel gpudev.rs, amdgpu.rs,
the .cu kernels) are marked "not read"; nothing below cites them beyond what the read code
says about them.

Framing arithmetic (measured + inferred):
- Weight-stream floor: 1.04 GB / 113 GB/s = 9.2 ms (BRIEF + LFM3 doc).
- LPDDR5X at MEMCLK ~1000 MHz on a 128-bit bus ~ 120 GB/s theoretical (inference from the
  smu_metrics MEMCLK reports; UNSURE on the exact part): 113 GB/s is ~94% of DRAM. Memory is
  nearly saturated; whether the last 6% is DRAM/fabric (not TLB/GL2) is what the Linux
  comparison in section 3 settles.
- Measured 13.2 ms - 9.2 ms weights = ~4 ms of everything else. Kernels measured at 70-80% of
  their own reads-alone rate (LFM3 doc) put ~2.5-3 ms on kernel-side inefficiency no driver
  change recovers. The driver-controllable remainder is ~1-2 ms: launch boundaries, copy
  drains, and the MTYPE/SNOOP question.

---

## 1. Top ten hypotheses, best first

### H1. The per-kernel barrier pair: CS_PARTIAL_FLUSH + full RELEASE_MEM fence, ~400x per token (~0.7-1.3 ms, 5-10%)
- Code: every queued launch is cs_partial_flush() + dispatch + release_mem(fence, seq)
  (userspace/gpu-run/src/lib.rs:531-543); the fence carries
  gcr_seq | gcr_gl2_wb | gcr_glm_inv | gcr_glm_wb | cache_policy=3 |
  CACHE_FLUSH_AND_INV_TS_EVENT(idx 5) (crates/akuma-amdgpu/src/compute.rs:459-477).
- Why it may cost: CS_PARTIAL_FLUSH drains all waves of kernel N before kernel N+1's first
  wave starts: the machine empties and refills 400 times a token. The fence's GL2/GLM
  write-back+invalidate adds a cache walk on top of every launch even though the host waits
  on fences only at copies (runtime.rs:659-665); fence bookkeeping (done_seq) does not need
  cache ops, only the sequence write. How expensive the GL2 walk is depends on the MTYPE
  question (H2): with UC there is almost nothing dirty; with NC the previous kernel's
  activation writes are dirty lines being flushed at every boundary.
- Estimate: the archive measured merging a small launch saves ~2-3 us (LFM3 doc, "Merging
  small launches buys little"): 400 x ~2.5 us = ~1.0 ms = ~7.6% of a token. Part of that is
  the host's asynchronous 5-6 us (hidden), part is this barrier pair.
- Experiment (no firmware): (a) boundary cost B: post K=2000 no-op kernels through the mode-4
  path with no copies, wall/K. (b) A/B release_mem with the GCR word cleared (keep data_sel
  and the seq write), and a variant replacing the fence with EVENT_WRITE + WRITE_DATA(seq).
  (c) A/B dropping CS_PARTIAL_FLUSH between two provably independent no-op kernels to split
  drain vs fence cost. Sizes H1, H5 and H10 in one afternoon.
- Kills it: B < ~1 us, or tok/s unchanged (within +-0.3) after (b).
- Hang risk: low. The fence write lands in UC RAM regardless of GCR bits; the BAR0 read-back
  before the doorbell (gpu-run:478-483) stays.

### H2. MTYPE/SNOOP of the gpumem block: the tree says UC, the brief says NC -- and either way, 1.04 GB of weight reads per token snoop the CPU caches (first: find which one production is; then <=5%, 0-0.7 ms)
- Code: system_pte always sets SNOOPED (gart.rs:59-69); gart_desc defaults the whole block to
  Mtype::Uncached (gpu-run:352-360); `gpu gart [mtype=uc|nc]` overrides "for A/B
  measurement", default uc (main.rs:480-495). BRIEF's measured facts say "MTYPE NC" -- a
  direct contradiction with this tree, and the archives never record a uc-vs-nc run (the
  HANGS "GART page size" table varied only frag/big-K). The runtime comments manage to
  reference both states (runtime.rs:99-103 "mapped uncached (MTYPE_UC), snooped";
  runtime.rs:480-482 "with the GART's pages cached in L2 (`gpu gart mtype=nc`)...").
- Why it may cost: weights are written once at load and never by the CPU again. Under UC +
  SNOOPED every one of the ~17M weight lines a token reads walks the fabric snoop path
  against CPU caches it can never hit, and nothing is cached. Under NC + SNOOPED the stream
  thrashes a small GL2 harmlessly but still snoops. Only activations/KV/args (a few MB,
  genuinely shared) need snooping.
- Experiment:
  1. Print desc.mtype in the production gart invocation (one line) -- resolves the
     contradiction for free.
  2. mtype=uc vs mtype=nc x gpubench 10 512 and the reads-alone kernel: the missing cell of
     the archive's own table. Kill: no difference.
  3. Weights' sub-range SNOOPED=0 (fill() builds PTEs arithmetically, gart.rs:167-176, so
     this is a 3-line change) after a one-time CPU clflush of the weight range post-load;
     re-measure reads-alone GB/s. Kill: 113 GB/s does not move (+-2).
- Hang risk: low. SNOOPED=0 is a wrong-answer risk only if the CPU writes weights after the
  switch -- it does not (weights are copied once; host_wrote bookkeeping is per-runtime,
  runtime.rs:111-113, not per-page, so keep activations/KV/args snooped). Under NC, the
  after-copy acquire already has GL2_WB|GL2_INV (runtime.rs:548-549).

### H3. The 10-launch rolling window meets the copy drains and the ka-ring wrap (~0.3-0.6 ms, 2-5%)
- Code: mode 4 keeps at most MAX_IN_FLIGHT = 10 launches queued (runtime.rs:67), bound by the
  1024-dword ring (Q_RING_BYTES = 4096, gpu-run:46; "each is under 90 dwords", runtime.rs:66);
  the window rolls by waiting for the oldest launch (runtime.rs:541-544); every
  to_device/from_device/device_to_device/memset first drain()s everything
  (runtime.rs:303-357, 659-665); ~10 copies per token (LFM3 doc); KA_RING_BYTES = 1 MiB wraps
  every ~1000 launches and its wrap is a full drain (runtime.rs:531-536) ~ once per 2-3
  tokens; the launch after a copy pays GL2_WB|GL2_INV (runtime.rs:546-552).
- Why it may cost: a copy waits out up to ~10 kernels (~330 us of useful work), then the GPU
  idles while the host wakes (~5 us), memcpys (~10-60 us) and re-posts. 10 copies x ~30 us =
  ~0.3 ms, plus the wrap drains.
- Experiment: AKUMA_HIP_STATS=400 already splits host/wait/copy; add a GPU-timestamps-in-arena
  counter (a 1-us chained kernel) to see idle gaps directly; A/B: Q_RING_BYTES 65536
  (`gpu queue` reload) + MAX_IN_FLIGHT 60; move the logits D2H behind the single end-of-token
  drain. Kill: tok/s within noise of 70-73.
- Hang risk: low; the ring is plain VRAM and `gpu queue` reloads it.

### H4. ENABLE_L2_FRAGMENT_PROCESSING = 0 while PTEs claim 2 MiB fragments (<=3%, and only for random access)
- Code: hub_enable writes ENABLE_L2_FRAGMENT_PROCESSING = 0 (compute.rs:206) while the GART
  fills PTEs with frag = 9 (gpu-run:358; gart.rs:67).
- Why it may cost: with fragment processing off, UTCL2 presumably caches 4 KiB translations
  individually and the fragment bits are ignored or unvalidated (UNSURE). Weight *streams*
  are settled -- the frag 0/9 x big-K 0/9 table showed no change (HANGS doc). Never measured:
  random access, which is decode attention over F16 KV (seq x 13 layers x a few KB).
- Experiment: gpu gart frag=0 vs frag=9 (and bigk 6/9 via gart::set_bigk_fragment,
  gart.rs:282-288) x a random 4 KiB-strided read kernel over a 2 GiB window (new microbench
  next to gpubench readsum). Kill: no difference on random access -- then UTCL1/2 are simply
  not on the critical path; close the file.
- Hang risk: low; invalidation via engine 17 + ACK wait exists (gart.rs:266-275).

### H5. Per-launch SET_SH_REG burst re-programs constants (~0.1-0.3 ms, 1-2%)
- Code: dispatch_with emits 11+ packets per launch including
  COMPUTE_STATIC_THREAD_MGMT_SE0/SE2 = 0xffffffff, COMPUTE_RESOURCE_LIMITS = 0 and
  COMPUTE_RESTART_X (codeobj.rs:376-377, 400, 404), which never vary within a token; only
  COMPUTE_PGM_*, USER_DATA_0 (kernargs), START_X and the initiator do.
- Why it may cost: ~14 extra dwords x 400 of WC traffic + CP decode per launch.
- Experiment: move the three constants into Launcher::setup (once per process); re-measure B
  (H1) and tok/s. Kill: no change.
- Hang risk: low; there is exactly one queue today (gpu-run:322-336), so nothing else dirties
  those registers.

### H6. VRAM (FB-window) fetches may run uncached: GCMC_VM_MX_L1_TLB_CNTL.MTYPE = UC (small; the field's scope is UNSURE)
- Code: hub_enable sets the L1 TLB's MTYPE field to MTYPE_UC (compute.rs:202; constant at
  compute.rs:113).
- Why it may cost: if this field names the MTYPE for untranslated (FB-window) accesses --
  kernel code, PM4 ring, EOP, rptr report -- then icache refills and ring fetches bypass GL2
  on every dispatch. AMD's gfxhub gart_enable sets this field too (from memory), but which
  accesses it governs on gfx11.5 is not established from permissive sources: UNSURE, flagged
  not claimed.
- Experiment: set the field to Mtype::Cached (0), invalidate (gart.rs:invalidate), re-run
  gpubench (weights are GART, unaffected) and the empty-kernel chain B (H1). Kill: B unchanged.
- Hang risk: NC on the FB window means stale ring/fence lines after direct VRAM writes unless
  invalidated -- the code's acquire-after-new-code path (runtime.rs:546-552) is the hook.

### H7. D2D copies go through the CPU in 64 KiB chunks (prefill only; decode ~ 0)
- Code: device_to_device stages through d2d, D2D_CHUNK = 64 KiB (runtime.rs:82, 326-345):
  read chunk to CPU, write it back.
- Why it may cost: prefill's big concats (16 MB, LFM3 doc) then cost 2x16 MB of CPU memcpy
  (~1.5-3 ms) instead of one ~0.3 ms copy kernel; decode's ~10 small copies are fine. pp512
  = 1118 says this is not today's bottleneck, and the fused kernels removed the biggest
  concat.
- Experiment: AKUMA_HIP_STATS copy counters during pp512; if D2D bytes > 8 MB/run, add a copy
  kernel behind a "large D2D" branch. Kill: counters show < 2 MB D2D per 512-token prefill.
- Hang risk: none.

### H8. hipOccupancy answers are guesses (mis-sizing risk, no measured cost)
- Code: occupancy assumes "2 SIMDs of 16 waves" and 1024 VGPRs/lane for a 4-CU/8-SIMD part
  (runtime.rs:730-746; the SE count is admitted unread at runtime.rs:59-61).
- Why it may cost: only if ggml sizes grids from it (the comment says it does not). Then some
  kernel could under-fill 8 SIMDs.
- Experiment: grep the ggml-hip fork for hipOccupancyMaxActiveBlocksPerMultiprocessor
  consumers; if a grid depends on it, fix the constants (CU count from discovery, SE count
  from the GC bind table) and A/B that kernel. Kill: no consumer; close.

### H9. Fence-in-RAM parking at token end (~0.1-0.3 ms; included to close it, not to propose work)
- Code: PARK_TICKS = 100_000 bounds a park ~50 us (runtime.rs:68-70); wait_for parks on the
  arena fence (runtime.rs:615-652, 574-578).
- The archives already measured parking vs spinning: same speed, less CPU (LFM3 doc). Only a
  missed wake pays the bound, and the measured ~1.2 polls a wait says wakes work. Killed by
  that measurement; listed so nobody re-litigates it.

### H10. Speculative rounds amplify every per-launch cost (~2 ms of a round's non-kernel time)
- Measured: a round is 35.6 + 0.95n ms vs 16.45 per token; after the top-k fix ~3 ms of an
  8-column round is still "not explained" (LFM3 doc), plus ~4 ms graph rebuild.
- Code: a round is ~400 launches carrying 8 columns each, so H1's boundary cost is paid ~400x
  and the round's copies (rollback through device_to_device staging, runtime.rs:326-345) add
  drains; the 10-deep window and ka-ring behave identically.
- Experiment: run the 8-column round with H1's stripped fence and copies behind one drain;
  the round should drop by ~8 x B + drain tail. Kill: round time unchanged.

Ranking rationale: H1 has the best cost/risk (pure PM4 words, no state); H2 is the
"page tables and memory attributes" item the archives have not settled -- and its step 1 is
free; H3/H5/H7 are bounded engineering; H4/H6 are the brief's explicit first targets, carried
with honest "probably nothing" priors; H8-H10 close loops.

---

## 2. Bugs and hazards (wrong even if not slow)

1. Tree vs brief contradiction on the GART's memory type: gart_desc/main.rs default UC
   (gpu-run:359, main.rs:480-495) while BRIEF's measured facts say "MTYPE NC". One of them is
   not what production runs. This is also a measurement gap: no uc-vs-nc run exists in the
   archives (see H2).
2. Stale comment: "Launches are synchronous for now" (runtime.rs:12-13) contradicts the
   default mode-4 queued path (runtime.rs:101-103, 468-470). Misleads anyone auditing the
   copy/drain paths.
3. Mmio::write's allowlist name lies (gpu-run:151-165): every GC/NBIO register write passes
   through psp::mailbox_write_allowed(mp0, index); since the driver demonstrably programs the
   HQD, that function must allow all non-C2PMSG indices. I could not read psp.rs through the
   sandbox channel: verify the logic keys on "inside the C2PMSG block minus the ring's five",
   and rename the function (it is not "mailbox_write_allowed", it is
   "this write is not to the PSP").
4. release_mem's event index 5 (compute.rs:465) matches what I remember of
   gfx_v11_0_ring_emit_fence (MIT headers, from memory), but its meaning for
   CACHE_FLUSH_AND_INV_TS_EVENT on gfx11.5 is not confirmed in this tree. UNSURE. If fences
   ever stop landing after a firmware bump, this field is the suspect.
5. acquire_mem's magic word 0xa (compute.rs:515): payload word 6 is a bare 0xa whose field
   name I cannot confirm from permissive sources (UNSURE). It is sent on every launch; name
   it from nvd.h in a comment.
6. Scratch sizing assumes 2 shader engines (runtime.rs:59-61): SCRATCH_SES = 2, "not read from
   the hardware yet". Harmless while every shipped kernel is scratch-free (the descriptor
   check refuses scratch kernels without a buffer, codeobj.rs:105-122), but a spill kernel
   would allocate twice the waves it needs and, worse, TMPRING_SIZE.WAVES counts per SE: read
   the SE count from discovery before anyone ships a spill kernel.
7. gart_desc silently degrades fragments (gpu-run:358): a gpumem= block whose size misses a
   2 MiB multiple drops frag to 0 with no log line. Harmless for speed (measured) but it
   would hide a boot-args regression; log it.
8. Fence sequence bases across paths: dispatch_and_wait uses 0x4_0000_0000 | us
   (gpu-run:410), Launcher uses 0x5_0000_0000_0000 | us<<16 (gpu-run:503). They cannot
   collide with each other or with a previous process (monotonic base), but the invariant
   lives in two constants; one shared constructor would keep it that way.
9. occupancy's wave math truncates (runtime.rs:741-742): 2 * waves_per_simd / waves_per_block
   loses the remainder; a 3-wave block loses a wave in the estimate. Harmless until a
   consumer appears (see H8).
10. pm4::header underflows on a 0-length payload (compute.rs:442-444): (payload_dwords - 1)
    with payload_dwords: u32. Add a debug_assert; every current caller passes >= 1.

---

## 3. The Akuma-versus-Linux experiment

Purpose: classify what limits the 113 GB/s (DRAM vs fabric vs GL2 vs TLB) and decide whether
Akuma's launch path adds anything on top of identical kernels.

Setup: one yoga7, two boots; identical machine code, identical layout, identical clocks.
1. Build once: the llama.cpp HIP fork with the RDNA3.5 kernels, a standalone reads-alone
   kernel, an empty kernel; extract the gfx1153 code objects from the offload bundle.
2. Akuma arm: production settings (mode 4, `smu=p:1b:960` ceiling, FCLK/MEMCLK free), plus
   `AKUMA_HIP_STATS` on.
3. Linux arm: Pop boot, amdgpu with ppfeature=1; pin the same clocks via pp_dpm_sclk/fclk and
   verify from amdgpu_pm_info against Akuma's smu_metrics. Load the *same code objects* via
   ROCm's HSA/hipModule path (no recompile), weights in the same packed layout and tensor
   offsets, in hipHostRegister'ed RAM (the analogue of the gpumem block).
4. On both arms, same binaries: (a) tg128 tok/s, 10 alternated runs; (b) reads-alone GB/s
   (17.7 MB and 512 MiB variants); (c) boundary cost B: 2000 empty kernels posted without
   intermediate waits, wall/K; (d) the per-kernel table of one token.
5. Attribution on Linux only: UTC_PERF (UTCL1/UTCL2 hit/miss, TLB stall cycles), GC perf
   counters, and DRAM bandwidth counters if wired on gfx1153 -- they classify the bottleneck.
   Akuma has no counters wired, so Linux classifies and Akuma's *delta* against Linux (same
   code, same clocks) attributes the rest to the driver stack; H1+H3+H5 predict the delta's
   size (B x 400 + drain tails).
6. Kill criteria: Linux reads-alone ~113 GB/s => the ceiling is DRAM/fabric; close the TLB
   question and H4's prior drops further. Linux decodes > 2% faster at equal clocks => the
   difference is Akuma's launch path: fix H1/H3/H5, re-run. Linux slower => Akuma's
   UC-for-nothing design is already ahead; H2 dies.

---

## 4. Checked and found fine (one line each)

- PSP surface: only SETUP_TMR / LOAD_IP_FW / LOAD_TOC / AUTOLOAD_RLC are ever sent (guardrail
  in psp per the DRIVER_LOG; psp.rs not re-read).
- Doorbell aperture enable and the MEC doorbell range (compute.rs:122-123, 420-421) match the
  HQD's doorbell dword (gpu-run:69).
- HQD program order and values mirror gfx_v11_0_compute_mqd_init (compute.rs:384-429);
  UNORD_DISPATCH=1 is fine for the single in-order queue; rptr report and wptr poll sit
  outside the ring (gpu-run:49-52).
- Ring wrap arithmetic in Submitter::put (gpu-run:461-471) handles partial writes; wptr is a
  monotonic u64 of dwords; the BAR0 read-back before the doorbell is the right (and measured)
  fix for the posted-write reorder in the HANGS doc.
- GART placement checks: 44-bit VA, FB/system-aperture keep-out, fragment alignment
  (gart.rs:132-153); the PTE table lives in VRAM (fast walks) and is sized 8 B / 4 KiB x 64 GiB
  (gpu-run:76-79).
- GART invalidation waits for engine 17's ACK with a bounded loop (gart.rs:266-275) and the
  request covers L2 PTEs/PDE0-2/L1 (gart.rs:191-197).
- shader_setup: TCP_CNTL golden bit, GRBM_CNTL read timeout, SH_MEM_CONFIG
  64-bit/unaligned/prefetch-3, and VMID 0's LDS/scratch aperture bases
  (compute.rs:283-289) -- the flat-scratch fault their comment describes is handled.
- Dispatch encoding: wave32 from the descriptor, LDS in 512-B granules capped at 64 KiB,
  kernarg pointer in USER_DATA_0, FORCE_START_AT_000 with START 0 (codeobj.rs:395-410).
- Copy guardrails: every device pointer is checked against live allocations before bytes move
  (runtime.rs:291-297); expected-fallback refusals log once (runtime.rs:38-45); hipMemcpy
  DEFAULT kind is resolved by is_device, not trusted (abi.rs:223-233).
- Queue takeover on init drains a dead process's launches (runtime.rs:597-612) and the wedged
  flag fails fast afterwards (runtime.rs:117-119) -- matches the measured kill -9 recovery.
- Fence parking: volatile read (runtime.rs:574-578), bounded park, clock-checked every 32nd
  poll when spinning (runtime.rs:629-644).
- Mode 4's acquire narrowing (code_dirty -> ALL; host_wrote -> +GL2_WB|GL2_INV; else
  GLK|GLV|GL1) is correct for the UC mapping, and under NC it is still correct because the
  previous fence wrote GL2 back (runtime.rs:546-552, 480-482).
- Clocks: nothing to add -- the ceiling/floor and sppt analysis in the LFM3 doc is complete;
  the 2400 MHz setting trades 4-6% for ~35% power as documented.
- The three test-kernel launches (ping/iota/vadd) fence and verify with poison values, and
  `gpu queue` zeroes its whole VRAM area before loading the HQD (main.rs:287-316).

---

## 5. Honest bottom line

The stack is in better shape than "13.2 ms vs 9.2 ms of reads" suggests: ~2.5-3 ms of the gap
is kernel-side (the archives' 70-80%-of-reads-alone), ~0.5 ms is sampling/graph overhead
already measured, and the driver-controllable slice this review adds up to is roughly
1-2 ms (8-15%): H1 ~0.5-1 ms, H3 ~0.3-0.6 ms, H2 up to ~0.7 ms if the snoop path is indeed
costing (unknown until measured; its step 1 costs one print), H5/H7 the rest. The single
cheapest decisive number is B, the per-boundary cost, from H1's empty-kernel chain: it sizes
H1, H5 and H10 in one afternoon of gpu-run work with no firmware risk.

---

## 6. Provenance note

This review ran in a sandbox whose shell output channel served stale/mismatched chunks for
most of the session (a `python3` file-dump pipeline with unique markers was the workaround;
file integrity was cross-checked with `md5sum`/byte-counts on everything quoted). Files
quoted above were read in full unless marked "not read" in the header. No GPL source was
opened; register meanings I could not confirm from permissive sources are marked UNSURE
(compute.rs:113 MTYPE enum, event index 5, acquire_mem word 0xa, L1-TLB MTYPE scope, LDS
512-B granule semantics, PARK/wake latencies from the archives only).
