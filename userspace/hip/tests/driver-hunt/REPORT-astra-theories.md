# Decode on the 840M

**First trial** Swap in [draft/ngram-adapt.h](draft/ngram-adapt.h) for a paired server run with past turns. On eight reserved tasks it moved simulated decode from **102.36 to 106.37 tok/s** at 6.45 µs of host work per pass. The gain was consistent across tasks only with past turns. On hardware, first separate grid length from K with fixed-K row sweeps.

**Evidence labels** Measured means supplied target results or explicitly identified local runs. Read includes source inspection and arithmetic. Estimates include simulated speeds, probabilities, extrapolations and proposed experiments. No new GPU measurements.

## Ranked bets

**Estimates** Conditional savings in ms per emitted token, subjective probability of success and their product. Server for the predictor and cursor rows, ordinary single-token decode for kernels. The scales differ and gains overlap. The products order experiments without accounting for engineering time. Each comparison can also regress.

|Rank and intervention|Saving if successful|Probability|Product|Prediction and rejection criterion|
|---|---:|---:|---:|---|
|1. Count and blend followers with past|0.35|65%|0.228|At least 0.25 ms faster in a paired fresh server trace. Reject if repeated runs fail that threshold.|
|2. Overlap a two-step CPU predictor|1.10|15%|0.165|Beat 101.32 tok/s under shared power. Kill on contention or poor conditional hits.|
|3. Shorten Q4 dependency stalls|0.25|25%|0.063|Down stays slower per block on hot weights. Kill on matched hot slopes.|
|4. Group independent projections|0.09|60%|0.054|Recover ~3 µs per removed boundary. Kill if four independent grids tie one.|
|5. Change packed wave stride|0.28|15%|0.042|Load-only and full rates respond together to padding. Kill on flat sweep.|
|6. Spread activation loads over time|0.08|15%|0.012|Down gains disproportionately with synthetic LDS fill. Kill on equal per-byte effect.|
|7. Track source cursor explicitly|0.02|30%|0.006|Require ≥0.02 ms beyond long suffix blending on new tasks. Kill if cursor matches are redundant.|

**Low-return development results** Blanket sibling verification, forced gap repair, ignoring parent paths and additional calibration by depth each failed the tests below. I assign them zero positive expected saving in the forms tested.

Replay plan fixed before scoring. Develop on tasks 0–5 and 11 (23,997 output tokens), reserve the other eight (balanced by output volume). Leave one development task out at a time. For final testing seed each task with all seven development tasks only. Use recorded order, same startup and end accounting as draft-sim. Report pooled tokens divided by summed pass time. No GPU access.

## Development observations (measured locally, speeds modeled)

98 turns. At all 23,899 post-first positions, the most recent continuation of the longest 1–6 token suffix was right 8,551 times. In order of exclusion, 4,186 targets were absent, 2,365 were older continuations of that suffix, 1,326 only matched after backing off to the last token, 298 followed a one-token gap after the preceding pair (last five occurrences), and 7,173 remained. See draft/misses.py. This diagnoses the raw lookup before abstention or pass grouping. Keeping four counts per suffix and blending lengths and sources looks more promising than single-gap repair.

The steady perfect limit is 4000/21.8 = 183.49 tok/s. Development finite-turn oracle 182.20, arbitrary seen-token oracle 161.59, contiguous history copy oracle 150.00. These are hindsight scheduling bounds. For each turn seed D[1]=12.7 and relax D[i+k+1] with D[i]+C[k] for k=0..3 subject to availability in the prompt plus output before i. Leave room for the final regular token. A context-only function without a model class has no identifiable optimal causal score from this sample.

## Replay results

**Measured locally** on recorded IDs. **Estimates** in tok/s use the supplied server costs throughout, excluding CPU. The test was run once after selecting the variant. The original 94.7 and 101.7 in BRIEF use all 14 other tasks for warmup, so compare within rows here.

|Available information|Dev tok/s|Test tok/s|Test accepted / proposed|Test mean host µs/pass|
|---|---:|---:|---:|---:|
|Original context|93.93|95.37|6,532 / 13,193|0.84|
|New context|94.42|95.59|6,828 / 14,711|4.76|
|Original with past|100.33|102.36|8,730 / 17,482|1.09|
|New with past|104.79|106.37|9,687 / 18,269|6.45|

**Read** With past, 3.9% higher held-out rate, 9.769 to 9.401 ms per token. Test IDs 6,7,8,9,10,12,13,14 respectively improved by about 3.4, 7.3, 3.2, 12.0, 13.0, 4.0, 4.1, 12.0 tok/s. Context only saved 0.024 ms/token and won four of eight. No strong claim there. The two largest test tasks account for 64% of test tokens. Similar workloads can recur across task numbers. No assumption of independent turns or guaranteed transfer.

|Hindsight constraint|Dev|Test (107 turns, 24,938 tokens)|Pooled|
|---|---:|---:|---:|
|Any draft|182.20|182.15|182.18|
|Each guessed ID previously visible|161.59|163.48|162.55|
|Entire draft visible as a span|150.00|151.50|150.76|
|Span previously followed the current last ID|117.20|118.89|118.06|
|Best causal conversation lookup tested in main comparison|94.42|95.59|95.01|

**Read** The last oracle corresponds to choosing the best occurrence in a prompt lookup with minimum match one. Arbitrary recombination of continuations or allowing an unseen ID changes the ceiling. The causal context rows share reliability statistics across turns like mode 1, with token candidates from the current history only. Cold start per development task gives 93.59 original and 94.51 new. No recorded answer is used to initialize its own task. Within a task the predictor learns as it goes. Turn end can leave accepted tokens unindexed until begin and a final acceptance can lack its bonus token, following draft-sim.

### What survived the development tests

**Measured locally** unless labeled. All one-step comparisons below use development positions only.

* **Stay on the source while it agrees.** After a correct raw match, advance its pointer instead of looking up again until mismatch. Right 5,626 vs 5,559 on 8,646 eligible tokens. Only 199 changed predictions. A real effect here, too few opportunities to explain most misses. The shipped version uses longer exact suffixes without a second cursor.
* **Jump across an edit.** Continuing one position beyond that mismatch got 311 vs 729 right on 3,013 opportunities. An independent wildcard table masking the last token also hurt, from 104.35 to 104.01 with the opening anchor enabled. A wrong continuation usually signals more than one changed token.
* **Tool templates and paths.** The first four IDs 2083 1094 310 1440 recur in 20 of 98 openings. Anchoring the generated prefix up to 12 tokens at turn start changed 104.345 to 104.348. After frequent pair 3570 19370 the raw rule got 177/235, after 640 it got 571/775. Treating 640 as a path-like separator and matching only from the latest separator within eight tokens gave 1,441 vs 2,031 right in 2,914 cases. Keep parent context. These are structural proxies. No tokenizer or tool annotations were supplied to identify literal slashes or calls. Kill this interpretation by decoding the motifs and repeating on labeled argument and path spans.
* **Blend.** In draft/ngram-adapt.h, retain up to four followers per hash, with one recent slot and eviction by low count among the others. Weight each observed distribution by 2^min(length,10) at lengths 1–6, 9 and 12. Past output counts get 1.5×, local counts 1×. Calibrate the winner by share decile and strongest vote's source and length, before inserting each real generated token. No wildcard or opening anchor. With both off, extra unit vote for latest and past weight 0.55 gave 104.35. Removing the vote gave 104.70, increasing the past weight gave 104.79. The comparison to 100.33 also changes history length, confidence buckets and width policy. It doesn't isolate counting alone.
* **Depth.** Maximize summed prefix survival minus 0.101 tokens/ms times extra pass cost. Marginal thresholds 15.15%, 36.36%, 40.40%. The implementation multiplies conditional odds. Recalibrating those products by position and 5-point probability bands with 32 prior observations gave 104.62 vs 104.79. Shadow proposals are scored even after abstention by keeping three pending passes. Counting only continuations observed in the very next pass censors failures and gave misleadingly optimistic odds.
* **Two siblings.** On 8,422 one-guess development passes with past, the runner-up would rescue 923 (11.0%). Assuming a branch costs the same as a third column, need 3.6 × 0.10479 = 37.7% additional unconditional hits, or an incremental cost under 1.05 ms at observed rescue. Reject blanket branching even before tree masking, recurrent state forks and rollback. This is a fixed-position counterfactual, not a tree replay. Reconsider for a preselected near-tie bin beating that threshold out of sample.

### Server reconciliation

**Measured** HISTORY lines 436–460 reports 43% and 44% accepted on 20 requests, against 49.5% and 49.9% in the original header's local test. Development cold mode 2 loses only 0.96 tok/s from resetting before each task. Repeated agent rounds in HISTORY move 90.5 to 95.7. Table warmth matters, and neither request mix nor initial state is matched.

**Measured local sensitivity** Reset the original tables at the start of each consecutive 20-turn development window, in recorded order. Across 79 overlapping windows, context only ranged from 89.40 to 97.70 (median 93.43), with 9 at or below 90.3. Past ranged from 91.38 to 99.67 (median 95.49), with 7 at or below 92.0. These modeled rates show that workload and startup can reproduce the gap without any extra GPU cost. The windows are correlated and the actual server request IDs are unknown.

**Estimate** Freeze the original test width counts and replace acceptance only. With past, counts for 0–3 drafts are 3895/8726/2029/1566. (Passes + 0.44 × proposals) / summed cost gives 98.1 tok/s. Context only gives 92.1 at 43%. Reaching 92.0 and 90.3 at these mixes would require another 1.00 and 0.29 ms/pass respectively. These residuals include sampling and workload differences. They are not measurements of rollback. The new past policy shifts counts to 2874/8833/1211/2338. At 15,256 passes, an extra 0.60 ms per new pass relative to the original would erase its entire modeled saving.

**Killing test (estimate)** Log ordered requests, actual outputs, initial tables, per-pass draft IDs, accepted prefix, stop condition, width, KV/state restore, sampling, logits transfer and wall time. Replay the same 20 cold and warm. If decisions agree and measured width costs close the gap, reject predictor mismatch. If matching workload alone closes it, reject extra overhead. Stratify by rejection at fixed width and context length before blaming restores. Compare time to complete identical tasks as well as tokens/s.

### Reproduction and limits

Run from this directory, with build outputs also here.

```sh
python3 draft/misses.py
python3 draft/structure.py
sh draft/check
g++ -O3 -std=c++17 -I../llama-akuma-hip/include -I../llama-akuma-hip/ggml/include draft/windows.cpp -o draft/windows
draft/windows
sh draft/build
draft/replay
draft/replay test
```

**Measured locally** Standalone ASan/UBSan assertions passed for two sequences, caps 0–4, same-length tail replacement, shrink and fast-forward. Leak detection disabled because the tracer prevents LeakSanitizer from running. Recomputing pooled speeds from the saved width counts matched every row to rounding.

**Read** Saved raw outputs dev.txt and heldout.txt under draft/. Task speeds precede pooled totals, p1 enables past, mx3 caps draft length, cold1 skips warmup. First four development rows per mode are original/new warm then original/new cold. Remaining rows use variants.h for experiments. Flag bits 1/2 disable gap/start, 4 enables depth calibration, 16 removes the latest bonus, 32 raises past weight. Variant 51 matches the shipped policy. CPU means include begin, prompt maintenance, acceptance checks and a diagnostic second lookup on one-guess failures, excluding construction and warmup. Local Ryzen 7 8845HS, g++ -O3. No target latency or worst-case guarantee. Clearing a table or indexing a long new prompt can exceed 50 µs individually. Tables cost about 6 MiB per sequence and 24 MiB shared when enabled. Keep mode 2 inside a trust boundary. Same constructor, begin and draft as used by common/speculative.cpp lines 2532–2575. As before, call begin on edits outside the checked 16-token tail and serialize mutations.

## Hardware (theory only)

**Measured inputs** from BRIEF and HISTORY lines 283–378, 421–422 and 465–470. 333 launches, 12.2 ms queued, no holes. Isolated times sum to 12.5. Down staging 109.1 → 107.6 µs, only 0.018 ms for twelve and whole-token +0.3% in noise. Deprioritize LDS capacity. The experiment also changed barriers, so it cannot identify every occupancy effect. Earlier gate/up reads alone hit 113 GB/s in one layout while full code took 244 µs. The old 204 µs optimized time predates the memory caching fix. Do not combine those as a current matched pair.

### How low can a single ordinary token go?

**Read and derived** from PREVIOUS-REPORT shapes and src/mmvq-rdna35.cu lines 350–425, 550–562, 1081–1156. Decimal useful MB, one cold read per packed weight. Clock ceiling 2.4 GHz. Counts need confirmation on the current trace.

|Class|Launches|MB|Isolated ms|Useful GB/s|ms at 120|Excess ms|
|---|---:|---:|---:|---:|---:|---:|
|Q4 gate/up|24|424.67|4.3|98.8|3.54|0.76|
|Q4 down|12|106.17|1.4|75.8|0.88|0.52|
|Other Q4|76|184.82|2.3|80.4|1.54|0.76|
|Q6|18|374.27|3.4|110.1|3.12|0.28|
|Other|203|unknown|1.1|–|–|–|

**Read** Q4 costs 144 bytes per 256 weights. Gate/up is 24 × 2 × 7680 × 2048, down 12 × 2048 × 7680. Smaller products sum to 160,432 rows at K=2048, including 11 tiny gates. Q6 per eight rows costs round_up(16B,128) + 1664B bytes for B blocks of 256, giving 154.93 MB down, 215.04 MB for 128,000 head rows, 4.30 MB for five V. The later down baseline alone implies 81.1 GB/s. Treat 76–81 as the range across timing methods.

**Estimate** Conditional traffic floor 1089.93/120 = 9.08 ms, 74% of queued time. At 110 sustained it is 9.91 ms. Arithmetic sanity check using HISTORY's measured one dot2 per SIMD clock and eight SIMDs. About 621k Q4 and 223k Q6 wave-blocks × 32 dot instructions / 19.2 billion per second = 1.41 ms just for dots. Q4 would have about 184 SIMD clocks per wave-block at peak memory (1152 bytes × 19.2/120), versus 223 at 99 and 276 at 80. That budget must also cover shifts, scales, reductions, LDS and issue stalls. Count actual ISA per block and compare cache-hot clocks against 184 before claiming memory alone. Use max of overlapping compute and traffic bounds, never add the dot time to streaming.

**Estimate** Holding the residual work fixed at 0.8–1.1 ms (assigning all or none of the 0.3 ms isolation discrepancy to it) gives 9.88–10.18 at peak, 10.71–11.01 at 110. Around 1.2–1.5 ms looks contestable at the latter rate. This is a scenario, not an irreducible latency. The weakest addition is that residual. It includes context-dependent KV traffic, norms, recurrent updates, inter-kernel transitions and possible fusion opportunities. The weakest premise of the byte floor is the full cold head. The historical 503 µs for 215 MB would require 428 GB/s. Check actual vocabulary, grid, cache residency and timing with rotating buffers and external read counters. Removing that whole assumed stream moves the floor by 1.79 ms. Extra activation, cache-line and KV traffic can raise it. Queued occupancy excludes a host bubble explanation but allows GPU waits. Multi-token verification amortizes the floor.

### Competing explanations for Q4

**Read** Both variants stage x, consume two 576-byte tiles per block per wave, do the same two sums and differ at the epilogue. Gate/up even pays for SiLU. Gate/up has 1,920 waves of 8 blocks, down 256 of 30, smaller projections 768/256/64/2 of 8. At four waves/group and eight SIMDs, gate/up supplies 240 waves/SIMD over its lifetime, down 32 and K/V only eight. These are grid totals. No partially filled down row tile. The shared K=2048 of gate/up and small outputs argues against a K-only explanation.

**Estimates and killing tests** Use production launch bounds, verify loaded binaries and actual clocks, rotate distinct weights beyond cache, check results against the original, time repeated queued groups with one final wait and alternate arms. Keep activation, epilogue and arithmetic order fixed except for the named intervention. Report useful bytes and actual reads separately.

1. **Grid startup and drain.** Fit time = intercept + slope × bytes using plain rows 512, 2048, 6144, 15360 at each K. If the down deficit is all fixed, 109.1 minus 8.85 MB at 99 GB/s gives ~20 µs per launch. Smaller products need only ~5.7 µs average, so one universal toll is already unlikely. Predict large K=7680 grids recover above 93 GB/s and a positive intercept that grows with wave duration. Kill if long-grid slopes remain near 80. If supported, compare four independent 512-row products in one grid against four separate dispatches. Q/K/V/gate allow up to 33 internal boundaries, fewer with mixed Q6. Preserve independent outputs and one completion after all writes.
2. **Memory request ordering.** A 34,560 B down wave stride versus 9,216 B can couple simultaneous loads to controller mapping. Idealized 128-byte starts modulo 32 visit 16 versus four positions, so simple low bits predict the wrong sign. Run a load-only checksum with identical instructions at fixed large grid and sweep 0/128/256 B padding between waves, shifting buffer base independently. Predict at least 8% recovery at some stride, also visible in full code after repack. Kill if the load-only gap disappears or padding moves both under 2%.
3. **Long dependency chains or code generation.** Same source loop can hide fewer waits with 30 iterations and more staging registers. Compare long grids reading 16 hot rows repeatedly at both K values, normalized by blocks, with a core clock sweep at fixed memory. Inspect VGPR, scratch and waits. Predict down pays at least 10% more cycles/block even hot and tracks core clock. Kill if within 3% hot and slow only streaming. If confirmed, pipeline two independent partial sums in a diagnostic, then try scheduling independent loads without changing reduction order. Recheck numerical equivalence.
4. **Activation prologue.** Down stages 30,720 input bytes/group vs 8,192, the same fraction of weight bytes. Longer synchronized initial bursts might delay all waves together. Compare against a diagnostic initializing the same LDS addresses from lane-generated values with identical barrier and reserved LDS, matching register occupancy. Predict a disproportionate down recovery of at least 5 µs after subtracting the per-byte gate improvement. Kill if normalized differences vanish. This tests staging traffic, distinct from already tested storage capacity.

### A speculative bet worth a millisecond

**Estimate, 15% chance of ≥1 ms per emitted token on the current 92 tok/s server.** Use a small CPU model to predict the token *after* the target's next token while that next token is still unknown. Train a two-step marginal predictor from separate target traces, conditioned on committed history through the last input already known at dispatch. Keep its recurrent state current, a compact frequent-ID head plus a pointer into the prompt, and return a ranked hint before GPU completion. When the actual intervening token arrives, use a cheap CPU reranker conditioned on that ID. For passes that accept guesses, prepare states for likely accepted prefixes or discard stale hints. Keep ordinary target verification and fall back to lookup on low confidence. This spends idle CPU time to improve the cheap second column without waiting for a serial drafter. The risky part is predicting across a missing token, especially in novel prose.

**Read arithmetic** Saving 1 ms requires 101.32 tok/s. At a uniform 14.2 ms per two-column pass that takes 43.9% first hits if every pass tries one and no extra costs. With 0.4 ms extra it takes 47.9%. Existing 44% server acceptance is over selected drafts at mixed depths and does not meet that test by itself. For a hybrid, measure end-to-end time directly. **Killing test** Train on disjoint tasks, replay with the missing token genuinely hidden until reranking, then time with CPU running concurrently under the shared power and DRAM budget. Reject if target-verified output diverges under deterministic sampling, the hybrid misses 101.32, or CPU contention erases the gain. HISTORY's parking result is weak support for CPU headroom, not evidence that inference is free.
