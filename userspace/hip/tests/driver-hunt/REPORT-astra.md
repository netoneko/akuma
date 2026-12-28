# Radeon 840M decode review

**Estimate — first test** `draft/q4-down.patch` keeps the weight order and cuts activation LDS by two thirds. A 10% down speedup saves roughly 0.13 ms/token. The evidence for a slow Q6 class is weak. Split its timing before tuning it.

**Measured** means supplied target results from BRIEF.md (timings and machine) or the named HISTORY.md section. **Read** includes arithmetic from those inputs and the cited sources. **Estimate** covers predictions, assumptions and proposed tests. No new target measurements. File references to CU below mean the original src/mmvq-rdna35.cu. Shape assumptions come from LFM3_DECODE_TOKEN_CATALOGUE.md lines 72–80, 154–159, 169, an older trace. Verify these against the current grid before trusting byte rates.

## Ranked by likely return per effort

**Estimate** in ms saved per emitted token, conditional on the mechanism working. Zero or regressions are possible throughout. Single-token baseline **measured** 12.2 ms queued, 12.5 ms isolated sum (HISTORY “There is no idle time”). Server baseline **measured** 91.9–92.0 tok/s on 20 requests (HISTORY “Guessing by measured odds”), or **read** 10.87 ms/emitted token. Do not sum these estimates.

|Rank|Change|Estimated saving|Confidence / effort|Deciding comparison|
|---|---|---:|---|---|
|1|Stage plain Q4 down ten blocks at a time|0.07–0.20|medium-low / small|Original vs patch, then pad staged LDS back to original size|
|2|Calibrate draft survival by position and actual cost|0.03–0.15 server|low / small|Held-out replay vs existing predictor, then timed crossover|
|3|Shorten Q4 few-column live ranges|0.20–0.60 per wide pass, 0.02–0.06 server at 0.10 such passes/emitted token|low / moderate|Compare N=2,3,4 code objects and per-shape timings|
|4|Specialize Q6 down staging for 30 blocks|0–0.08|low / moderate|Time head, V and down separately first|
|5|Schedule independent attention projections together|0.03–0.10|low / high|Separate vs grouped projections with identical outputs and one end wait|

## 1. Q4 down has much less room to hide waits

**Read** from CU 98–142, 301–310, 350–425, 552–560, 1081–1156, 1297–1311. Decimal MB and GB/s below count packed weights once. These are useful rates, not DRAM counters. Waves/SIMD is a launch average over eight SIMDs, distinct from residency.

|Single-column product|Rows/wave|Waves / groups|Waves/SIMD|LDS bytes/group|Packed bytes/wave|
|---|---:|---:|---:|---:|---:|
|Q4 gate/up|4 paired|1920 / 480|240|4352|9216|
|Q4 down|8|256 / 64|32|16320|34560|
|Q4 conv in|8|768 / 192|96|4352|9216|
|Q4 Q, conv out or attention out|8|256 / 64|32|4352|9216|
|Q4 K or V|8|64 / 16|8|4352|9216|
|Q4 attention gate|8|2 useful / 1 group of 4|0.25 useful|4352|9216|
|Q6 down|8|256 / 32|32|5120|50432|
|Q6 head|8|16000 / 2000|2000|5120|13440|
|Q6 V|8|64 / 8|8|5120|13440|

**Read** Q4 gate/up moves 424.67 MB in 4.3 ms (98.8 GB/s), down 106.17 MB in 1.4 ms (75.8). Matching gate/up saves 0.325 ms at most at that rate. Both compute eight physical rows/wave. Down has 30 vs 8 blocks, four waves/group in both cases. All large grids divide evenly over the two WGPs and eight SIMDs. There is no fractional row tile on down. Each Q4 group requests 4K bytes of x before caching, 30,720 vs 8,192. Relative to weights that's the same fraction. The difference is three rounds of five F4 loads vs one of four before the first weight, and 2K + K/8 bytes tied up in LDS.

**Estimate** assuming 128 KiB/WGP as suggested by HISTORY “Q6_K in one run” (over 32 KiB drops four groups to three), LDS alone admits 8 down groups vs 30 gate groups before rounding, VGPR, wave and group caps. Eight groups of four waves give only eight waves/SIMD on average. The patch admits up to 24 groups before rounding. Actual occupancy could be identical if registers dominate. Down has just 32 groups/WGP, exactly four rounds at eight resident groups. No obvious integer imbalance, but delayed groups have 30 iterations to finish and fewer successors to cover them. Test by doubling independent output rows with distinct weights and comparing time/row at fixed K.

**Read** Each block advances 1,152 bytes, two 576-byte tiles, so the second starts 64 bytes off a 128-byte boundary for either K. Wave strides in 128-byte units are 72 and 270. Modulo 32 they visit 4 and 16 starts respectively. A simple low-bit partition model would actually spread down better. Within LDS, four consecutive pairs per lane start at 4×(lane mod 8), repeated across row groups, with 32/64-pair shifts and 128 pairs/block. Same bank pattern. **Estimate** Actual channel hashing unknown. If residency fails, compare load-only replay for both K values with and without 128 B padding per wave, holding useful bytes and grid fixed. A stride-sensitive change there would justify repacking. No evidence for a 2 MiB translation issue.

**Read** Patch uses three equal spans, five F4 reads/thread each, unchanged global block indices, local pairs and sums rebased, same reduction order. Three ready barriers plus two before reuse replace one. Tail waves participate throughout. Other K and gated variants retain one stage. **Estimate** Compare rotating packed buffers at 2048×7680, baseline 116.7 µs/launch. Check bitwise results including 1, 7, 31, 33 and 2048 rows, inspect emitted LDS, scratch, VGPRs and barrier count, then alternate warmed tg128 runs at 2400 MHz with matched memory clocks. Target <107 µs and repeatable whole-token improvement. Reserve the original LDS via extra dynamic LDS in a control and verify allocation. Loss of the gain there implicates residency. Check gate/up codegen too. Keep production launch bounds (bench.hip blanks them, a measured pitfall in HISTORY “Q6_K in one run”).

## 2. Price guesses using survival to each depth

**Read** src/ngram-adapt.h 20–29, 116–198 scores actual next tokens, then multiplies bucket accuracies along hypothetical continuations. Later verified tokens may have different contexts because push updates the tables between tokens while draft freezes them. COST ratios from BRIEF are 1, 1.124, 1.421, 1.752. With RATE=1.15 the incremental break-even prefix probabilities are 0.143, 0.342, 0.380 vs current 0.138, 0.322, 0.368. The code maximizes over whole prefixes, so these are marginal comparisons. Ratio changes alone look small.

**Estimate** Shadow-predict up to three on every committed position, including rejected opportunities. Score frozen proposals against subsequent committed text, conditional on surviving earlier guesses. Pool sparse bins toward existing odds. Replay by whole held-out task with identical prior history, compare predicted ms/emitted token using measured server round times including rollback and all logits, then time both policies with fresh tables and identical requests. Saving 0.03–0.15 requires avoiding roughly 1–4 wasted 3.6 ms extensions per 100 emitted tokens with no lost accepts. Reject on unchanged time or text divergence. HISTORY “Guessing by measured odds” documents repeat leakage.

## 3. The third column adds real work

**Measured** BRIEF pass increments are +1.5, +3.6, +4.0 ms. **Read** ../llama-akuma-hip/ggml/src/ggml-cuda/mm.cu:515 and CU 865–1014, 1081–1156, 1473–1546 route eligible packed N=2,3,4 through the same family with different template constants. No default WMMA switch at three. Check fallbacks, especially packing failure, and output selection (../llama-akuma-hip/src/models/lfm3.cpp:184–194 can gather before the final FFN). Compare with identical logits coverage.

**Read** Per wave per 256 of K, either format adds 32 vector dot2 instructions per column. Q4 also reads four U4 activation vectors per lane per column, adds eight accumulator FMAs and has 32 decoded H2 values in source. Q6 holds 8N accumulators per lane. Q4 LDS at N=2/3/4 is 8704/13056/17408 B, Q6 10240/15360/20480 B. Neither crosses 32 KiB. At full head coverage about 621k Q4 and 223k Q6 wave-blocks imply ~1.41 ms of dot issue per additional column at one per SIMD clock and 2.4 GHz. Q4 activation reads alone represent ~1.55 ms at 12 clocks per 128-bit LDS load (HISTORY “Q6_K in one run”). These are separate issue budgets with overlap.

**Estimate** The second column can use issue capacity hidden by weight waits. The next two appear closer to linear compute cost. No proof of a spill cliff. Record per-N routing, scratch, VGPR allocation and timings for gate/up, down and head. Compare rotating weights with a cache-hot replay of the same loop. Try decoding one Q4 group at a time across all columns, keeping 16 decoded pairs live instead of 32, preserving accumulation order and reusing x across both tiles. Inspect actual ISA for repeated loads. Require 5–15% of the last increment recovered without hurting N=2. Measure wide-pass frequency before investing further.

## 4. Reconcile Q6 before optimizing

**Read** CU 552–560, 1018–1156. Per wave, round 16 bytes × blocks up to 128 bytes for factors, then add 1664 bytes × blocks. Twelve downs total 154.93 MB, the 128k head 215.04 MB and five V 4.30 MB. That's **110.1 GB/s** over the supplied 3.4 ms. At 120 GB/s the class has only 0.28 ms of theoretical room assuming cold weights. Even granting head and V peak, down gets at most 1.57 ms, or at least 98.6 GB/s under those assumptions. A 75 GB/s down would leave only 1.33 ms for 219 MB. The historical 503 µs head (HISTORY “Q6_K in one run”) would imply 428 GB/s at this shape. Verify vocabulary, benchmark shape, cache state and timing boundaries before using that number.

**Read** Down's 394 vs head's 105 units of 128 B/wave visit 16 vs 32 low-five-bit positions. Both advance 13 units/block plus a separate factor stream. LDS U4 and float arrays are indexed by consecutive lanes for both. Q6 already chunks K, with four stages (8+8+8+6) vs one for the head. Last stage uses 192 of 256 activation loaders, all live waves still compute six blocks. No Q4-style LDS expansion.

**Estimate** Log (K, rows, grid, type, duration) separately, rotate weights and compare per-byte time. If down lags, test a K=7680, N=1 specialization with three 10-block stages, 320 activation slots (6400 B), first 64 threads loading a second vector. This removes one stage and allows fixed-trip loops. Check register cost and compare against existing 8-block stages. Saving 6–7 µs per down yields ~0.08 ms. Skip if head and down are both near peak.

## 5. Projection ramp and safe overlap

**Read** The 76 Q4 products comprise 13 conv in, 13 conv out, 11 each Q, K, attention gate and output, 6 V. Together 184.82 MB / 2.3 ms = 80.4 GB/s. At gate/up rate the residual is 0.43 ms or 5.7 µs/launch, at 120 GB/s 0.76 ms or 10.0 µs. These include all efficiency losses and isolated timing overhead. **Estimate** A few µs is plausible, but the aggregate cannot identify ramp or a flush latency. The 0.3 ms isolated/queued difference across 333 launches is not a barrier measurement. The gate's two useful waves and K/V's eight waves/SIMD are most exposed.

**Read** ../llama-akuma-hip/src/models/lfm3.cpp:110–194 and lfm-base.cpp:7–55. After operator norm, Q, K, V and the 16-row sigmoid gate's projection share cur_in. The gate appears later in graph construction and needs lifetime replanning to move. Q and K each feed their own norm/RoPE. K/V cache writes must precede attention reads, attention and sigmoid precede multiply, then output projection. Conv in and out have intervening state and convolution dependencies. FFN gate/up already share a kernel. QKV alone exposes 22 internal boundaries, adding gate gives 33 including five mixed Q6 V layers.

**Estimate** First time one queued batch of equal total rows as separate Q4 launches vs a single contiguous grid, e.g. four 512 vs one 2048 with distinct weights. Sweep 512/2048/6144 and fit a large-grid slope and intercept. Compare actual 2048+512+512+16 bundles with and without internal serialization on disjoint scratch. Keep initial acquire and final join, time many bundles per host wait. A 1–3 µs reduction per boundary gives 0.033–0.099 ms/token, consistent in scale with HISTORY “Merging small launches”. Only the second comparison isolates the practical overlap benefit. A grouped Q4 grid can handle 28 boundaries (six × three plus five × two) with Q6 V separate.

**Read / safety constraint** src/lib.rs:535–560 brackets dispatch with partial flush and a sequence release. src/runtime.rs:526–665 treats completion as a prefix. Removing just the flush may leave release/acquire serialization or permit premature resource reuse. **Estimate** Prefer a grouped grid. For a PM4 test prove no input/output, scratch, descriptor or allocator aliases, warm packing first, retain all kernargs until a single joined release, reserve ring space by actual dwords, and validate output and completion under deliberately skewed durations. Never let a fast sibling publish completion of a slow one.

## Correctness audit, separate from speed ranking

- **Read — concrete error path.** src/runtime.rs:549–568 clears code_dirty and host_wrote before fallible Launcher::launch. src/lib.rs:535–545 can return from dispatch_with before enqueue. A rejected launch can consume invalidation state. Clear only on success, including code_dirty in the synchronous path at 486–493. Test by injecting one dispatch error after host overwrite and after new code load, then inspect the next successful acquire mask and output.
- **Read — timeout path.** runtime.rs:495–514, 596–665, 810–824. Synchronous modes can set wedged without advancing last_seq. drain returns Ok on equal counters without checking wedged. A later CPU copy or free can therefore proceed after an in-flight timeout. Check wedged at drain entry. Force a timeout with a mock fence and assert copy/free refusal. Normal queued reuse looks bounded at 10 × (2+72+8) = 820 of 1024 dwords, with argument wrap drained and pending rings published before waits (lib.rs:46,465–488,535–545). **Estimate** Launcher::new's low 32 clock bits shifted by 16 are not globally unique. Simulate equal seeds after clock wrap with an older queued fence targeting the reused address before relying on restart isolation.
- **Read — cache ownership.** CU 1224–1294 keys packed copies by addresses and checks only native byte count. Same bytes reshaped from 2048×7680 to 7680×2048 require different wave strides. Include type and dimensions or enforce immutable one-layout storage. Compare both views at the same address against forced repack. The mutex ends before consumer enqueue, so concurrent forget can synchronize and free in that gap. Likewise half_activation (1416–1452) has one reusable slot/context. Require serialized graph use or pin through enqueue with ordered stream reuse. Stress with paused lookup and concurrent invalidation. No evidence of this race in serial decode.
- **Read — tails.** CU 877–906, 1018–1059 skips loads outside K while store consumes next unconditionally. At 7680 the final 64 loaders reuse earlier values in unused slots. At a first partial stage these would be indeterminate, though supported K starts at 2048. Padded Q4 second rows and Q6 factors/scales can also be unwritten. Live results are guarded and rows independent. Test odd row counts with poisoned padding and scalar references. Preserve all stage barriers.
- **Local reproduction — n-gram history.** src/ngram-adapt.h:151–198 validates the prefix in begin, but draft only detects shrinkage. draft/check-ngram.cpp with the supplied header produced history 1 2 3 4 5 after replacing 4 by 9 at equal length. Caller reachability remains unverified. Ensure every rewrite calls begin or use an edit generation. Replay rollback and context shifts against a fresh index. ../llama-akuma-hip/common/speculative.cpp:2552–2574,3661 passes an initially empty result. The nine-token tail fits six plus three and generated keys have a nonzero high bit. Shared past and odds require serialized mutation. Even mode 1 shares odds across requests, so reset the object for independent trials. Stale proposals should affect acceptance, with target verification retained.

## Local checks

**Read / local results** Run `python3 draft/check.py` here. Patch application, isolated Clang 14 AMDGCN gfx1030 syntax with HIP declarations stubbed, and a host model of pair/sum indexing passed. This does not verify gfx1153 code generation, numerical equivalence or timing. The helper reproduction compiled with `g++ -std=c++17 -I../llama-akuma-hip/include -I../llama-akuma-hip/ggml/include draft/check-ngram.cpp -o draft/ngram-test`. Run `draft/ngram-test` to reproduce. Apply the performance draft from this root with `git apply draft/q4-down.patch`. Original sources remain unchanged.
