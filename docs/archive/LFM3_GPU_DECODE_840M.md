# LFM3 decode on the Radeon 840M: 24 to 85 tok/s (2026-12-26, 27)

LFM3-1.7B Q4_K_M, `llama-bench`, ggml-hip (llama.cpp fork `akuma-hip`) on Akuma's HIP runtime, yoga7 on the charger.

| state | tg128 tok/s | pp512 tok/s |
|---|---:|---:|
| ggml's kernels | 22-25 | ~290 |
| + Q6_K weights on the GPU | ~34 | |
| + RDNA3.5 mat-vec kernels (`userspace/hip/tests/matvec`) | ~40 sustained, 50.7 at best | 505 |
| + packed gate/up and Q6_K down | 42 sustained, 55 for the first ~8 s | |
| + no 2900 MHz GPU clock floor (measured at 2400) | **54.3 +- 0.5** (10 runs back to back) | **718 +- 43** |
| + activation loads in batches, packed Q4_K down | **57.9** (57.6-58.2, 3 runs of 4) | |
| + two rows per lane group for plain Q4_K | **66.35 +- 0.94** (15 repetitions) | **749 +- 9** |
| + FP16 WMMA prefill (2026-12-27) | 66 | **1009 +- 2** |
| + prefill gate/up and convolution fused, no spill | 66 | **1118 +- 5** |
| + one run of memory a wave, Q6_K too | 75.7 | |
| + GPU memory cached in L2 (2026-12-27) | **85.4 +- 0.3** | **1147 +- 4** |

All on one machine, 27 December 2026, Q4_K_M, `llama-bench` tg128 / pp512, 5 repetitions (CPU prefill 3):

| tok/s | LFM3-1.7B | Ministral 3 3B |
|---|---:|---:|
| Akuma, CPU (6 pinned threads, prefill 11) | 48.7 / 297 | 25.3 / 143 |
| Linux, Vulkan (llama.cpp b13710, RADV, flash attention) | 66.5 / 698 | 35.2 / 346 |
| Akuma, GPU, 2400 MHz ceiling | 82.4 / 968 | 42.0 / 452 |
| **Akuma, GPU, 2900 MHz ceiling** | **85.4 / 1147** | **42.9 / 529** |

This compares whole stacks: stock kernels on Vulkan against ours. (Corrected: this page used to give Vulkan ~900 for prefill. That was
Q4_0; Q4_K_M is 695-698.)

The same model on the same boot, one after the other, with the package power the firmware reports (`gpumem=4096`):

| | decode tok/s | W | J/token | prefill tok/s | W | J/token |
|---|---:|---:|---:|---:|---:|---:|
| GPU | 66.6 | 44.3 | 0.67 | 736 | 42.1 | 0.057 |
| CPU (6 threads decode, 12 prefill) | 50.4 | 31.0 | 0.61 | 310 | 42.4 | 0.137 |

## Q6_K ran on the CPU

ggml's MMQ rule leaves Q6_K above 256 columns to hipBLAS on RDNA3.5. Our build has none, so `supports_op` refused such a
product. llama.cpp's loader places a weight by asking about a batch of 512, so every Q6_K tensor (the head, half the
`ffn_down`, five `attn_v`) was loaded into CPU memory and decoded there: 37 graph splits. It showed as Q6_K kernels
missing from `AKUMA_HIP_STATS` and ~10 ms a token unaccounted for. Without hipBLAS, MMQ is now always used.

## The clock floor starved the memory

Decode ran at 55 tok/s for ~8 s and then stepped down to 42. `/proc/power` through a run (`smu_metrics=`):

| | FCLK | MEMCLK | GFXCLK | socket |
|---|---:|---:|---:|---:|
| first seconds, floor 2900 | ~1210 | 999 | 2900 | 48.4 W |
| sustained, floor 2900 | ~850 | ~700 | 2900 | 42.0 W |
| sustained, floor 2400 or 2000 | ~1200 | ~1000 | ~2820 | 42.0 W |

`sppt` is the only throttle counter that climbs: the package's sustained limit is 42 W. The hand-set floor
(`smu=p:1c:b54`, 2900 MHz) kept the firmware from lowering the GPU clock, so it took the power from the fabric and the
memory, which is what a mat-vec needs. A floor of 2400 (`smu=p:1c:960`) gives up 3 % of GFXCLK and keeps memory at full
speed. Back and forth twice: 41-42 against 54-55.

**No floor is needed.** At the boot level (600, `smu=p:1c:258`) the firmware ramps GFXCLK itself, 600 to ~2800 within
about 4 s of load, and decode is the same: 54.2, 55.0, 55.0 tok/s. The floor's price is at idle:

| floor, MHz | 600 | 800 | 1200 | 2400 |
|---|---:|---:|---:|---:|
| idle socket, W | 5.4 | 5.7 | 6.3 | 14.0 |

So do not send one after boot.

## powersaved follows the GPU

On battery its fabric ladder opened on CPU load alone. That worked by accident: the launch thread spins, one core of
twelve is 8.3 % and the threshold is 8 %. Sleeping while the GPU works would have closed the fabric to 400 MHz in the
middle of a decode. `policy::Fabric` now takes the firmware's `gfx_mw`: 2 W or more puts the ceiling at 1200, and it
stays until the GPU is under 1 W. Decode under `policy=trial`, on the charger: 54.6-55.5 tok/s, old and new daemon
alike (the old one still sees the spinning thread). Not yet run unplugged.

## The activation was loaded one vector at a time

Every mat-vec workgroup copies the activation to LDS first. The loop waited for each load before issuing the next: 4
round trips to memory for K = 2048, 15 for K = 7680. With up to five in flight (`stage_x`), medians on the 840M: Q4_K
down 217 -> 195 us, Q6_K down 182 -> 163, head 2772 -> 2593, gate/up 259 -> 248 (`userspace/hip/tests/matvec`).
`__syncthreads()` after it also invalidated L0 for every workgroup, because it fences global memory; an LDS-only
barrier is enough, though alone it measured within noise.

## Two rows per lane group

By throughput the mat-vecs fell into tiers: Q6_K down 91 GB/s, head 85, fused gate/up 74, and every plain Q4_K one at
33-42, although gate/up does the same arithmetic. It streams two matrices against one activation block. Giving a single
matrix that loop, on rows r and r + 16 of a 32-row tile (`q4_matvec_pair`), medians on packed weights: 6144x2048 157 ->
105 us, 2048x2048 61 -> 43.5, 2048x7680 195 -> 125. The same on Q6_K (down 166 -> 182, head 2528 -> 2518) and on four
gate/up streams (249 -> 264) does not pay.

Three chat prompts, 200 greedy tokens each, against ggml's kernels: they part after 118, 16 and 172 tokens, each time
between two tokens within 0.1 in log-probability; up to there log-probabilities agree within 0.21. Perplexity one token at a
time (so through these kernels), 12 chunks of 512 tokens of `docs/reference`: 43.118 against 43.120.

Every packed copy together is ~870 MB beside the 1.04 GB model, so the yoga7 now boots with `gpumem=4096`.

## Prefill: 760 to 1009 tok/s

83 % of a prefill was ggml's MMQ. Ceilings measured with `userspace/hip/tests/matmul/ceilings.hip`: 2.79 TMAC/s for WMMA
from registers, int8 and FP16 alike, 2.5 and 2.3 from LDS; MMQ ran at ~1.4. It scales and offsets in FP32 after every 32
weights. `mm_wmma` unpacks weights to FP16 with the scales applied and has nothing but WMMA left.

That alone was slower than MMQ (490-550 tok/s). `extract.py` builds the kernel without its loads or without its matrix
instructions; with neither, a 7680x2048x512 product still took 4.6 of 10 ms, all of it writing results:

| 7680x2048, 512 columns | us |
|---|---:|
| each result its own 4-byte store, a quarter superblock a load | 9961 |
| results through LDS and out as whole lines, a superblock a load | 4439 |

Two guesses before that measurement (transfer sizes, prefetch) were worth 10 %. Perplexity at a batch of 512: 45.319
against 45.332. Decode reads for comparison, no arithmetic, packed Q4_K: 87-100 GB/s, where the kernels run at 70-80 % of it.

### Then 1007 to 1118: what never has to reach memory

Codex's review of the assembly (`sol-cast`) found `mm_wmma` using 288 bytes a lane of private memory: the write-back indexed
the accumulators at run time. Unrolled, none. Then, each measured with the other off: gate, up and SWIGLU as one kernel (two of
three 16 MB results are never written) +41-62 tok/s, the short convolution along the batch's rows instead of through a
transposing concat +40-62. Nothing is computed less: perplexity is 45.319 as before, and the convolution is bit-identical at
ubatch 2 to 512.

A 1 % perplexity difference in that check was a process that found the GPU taken and ran on the CPU without a word
(83.5707, the CPU's exact value). The build now refuses to start without a GPU.

## Agent tasks: GPU against CPU

The gym's 16 terminal tasks, twice each, agent on the workstation, `llama-server` on the yoga7 on the charger (GPU: kernels
as of tg128 66 / pp512 1007, F16 KV; CPU: `serve-q.sh`, Q8_0 K). Package power sampled each second:

| | GPU | CPU |
|---|---:|---:|
| tasks passed | 25/32 | 28/32 |
| wall time | 470 s | 575 s |
| generated | 25054 tokens at 59.7/s | 23545 at 45.6/s |
| prompt tokens not cached | 5866 at 473/s | 4946 at 227/s |
| time generating / prefilling | 419 s / 12 s | 517 s / 22 s |
| average power | 41.2 W | 29.7 W |
| verified tasks an hour | 192 | 175 |
| verified tasks a Wh | 4.6 | 5.9 |

The pass counts differ by less than the runs vary. 94 % of the model's time is decode, so prefill hardly matters here, and
per Wh the CPU is ahead. A 3-gram lookup over these outputs (words, not model tokens; three guesses) has a mean of 1.2 accepted
and covers 38 % of the output.

## Merging small launches buys little

The five launches in the middle of each short convolution are one kernel now (12 of 13 layers; the last falls to an overlap
check): 48 launches a token fewer for ~0.1 ms, 66.4 -> 66.9 tok/s, about the noise. So a small launch costs a batched
decode ~2-3 us. Grouping Q, K, V and the attention gate would remove at most 33 more, ~0.1 ms, and was not built.

### The same tasks with a clock ceiling and lookup, and with Ministral 3 3B

The 16 tasks twice each again; the GPU at 2400 MHz with prompt lookup (match 5, guess 7), the first two columns from above:

| | CPU, LFM3 | GPU, LFM3, 2900 MHz, no lookup | GPU, LFM3 | GPU, Ministral 3 3B Instruct |
|---|---:|---:|---:|---:|
| tasks passed | 28/32 | 25/32 | 27/32 | 24/32 |
| wall time, s | 575 | 470 | 395 | **87** |
| s a turn, output tokens a turn | 5.47, 224 | 4.70, 251 | 4.16, 232 | **1.36, 25** |
| decode in the server, tok/s | 45.6 | 59.7 | 63.5 | 31.1 |
| average power, W | 29.7 | 41.2 | 29.0 | 22.3 |
| verified tasks an hour | 175 | 192 | 246 | **990** |
| verified tasks a Wh | 5.9 | 4.6 | 8.5 | **44.2** |

LFM3's passes vary from run to run; Ministral's do not: it failed the same four tasks (ic-12, ic-14, nl-292, nl-905) both times and passed the
other twelve both times. Four of the sixteen ask for nothing to be done, and a server that is down passes those. Half of Ministral's guessed
tokens were accepted (178 of 356), against 39 % of LFM3's on replayed turns. Its kernels: the row lengths 3072, 4096 and 9216 were added, tg128
19.5 -> 29.5 tok/s, pp512 363 -> 530 against ggml's paths; `gpumem=6144` holds the model, the packed copies and 16k tokens of context.

*A second run, 27 December.* Ministral again, after the direct top-k below but before its residual products moved to the RDNA3.5 kernels:
25/32 passed, 124 s, 724 verified tasks an hour, 29.9 a Wh. Decode was faster (36.1 tok/s); one attempt at ic-12, which it never solves, ran into
the limit of 20 requests and took 44 s instead of 4. **So 990 an hour and 44.2 a Wh are the better of two runs, not a typical value**, and
its failures are not all fixed: nl-905 passed once.

## A GPU clock ceiling: a third less power for 6 % of the speed

`SetSoftMaxGfxClk` (`smu=p:1b:<MHz, hex>` to `/dev/power`), no floor, package power averaged from 6 s into each run:

| ceiling, MHz | tg128 tok/s | W | J/token | pp512 tok/s | W | J/token |
|---:|---:|---:|---:|---:|---:|---:|
| 2900 (top) | 67.3, 67.1 | 43.9, 45.7 | 0.65-0.68 | 1088 | 43.3 | 0.040 |
| 2600 | 65.1 | 32.2 | 0.49 | | | |
| **2400** | 63.3 | 30.4 | **0.48** | 951 | 31.9 | 0.034 |
| 2200 | 61.2 | 27.8 | 0.45 | | | |
| 2000 | 56.1 | 24.7 | 0.44 | 807 | 25.3 | 0.031 |
| 1700 | 52.7 | 21.2 | 0.40 | 694 | 21.1 | 0.030 |
| 1400 | 45.3 | 18.0 | 0.40 | | | |
| 1100 | 36.5 | 15.0 | 0.41 | | | |
| CPU, 6 threads / 12 for prefill | 50.4 | 31.0 | 0.61 | 310 | 42.4 | 0.137 |

Memory and fabric stay at 1000 and 1200 MHz throughout, which is what decode waits for. At 1700 MHz the GPU is faster than the CPU on two
thirds of its power. The server script sets 2400.

## Speculative rounds: what a pass of a few tokens costs

Prompt lookup runs in the server since 2026-12-27 (+5 % on recorded agent turns, same text; policy and survival curve in the
gym's `docs/hto-notebook.md` 3.5). A round costs 35.6 + 0.95n ms for n guesses against 16.45 for a token. The sums below are
the GPU kernels alone, each timed by itself, weighted by their count in a pass, output head for every column included:

| kernel | 2 columns | 4 | 8 | 16 |
|---|---:|---:|---:|---:|
| `mm_wmma` (in use) | | 30.8 | 31.6 | 32.0 |
| the same without global loads | | 21.6 | 22.2 | 22.9 |
| the same without loads or WMMA | | 17.0 | 17.5 | 18.4 |
| tiles of 128 or 64 rows, 16 columns | | 28.6-29.9 | 29.1-29.6 | |
| decode loop with C activations (dot2) | 27.5 | 54.1 | 124.7 | |
| weights unpacked to registers, no LDS or barriers (`mm_few`) | 29.1 | 30.4 | 35.4 | |

*Corrected the same day.* The 17 ms were first put down to unpacking Q4_K/Q6_K to FP16. Taken apart at 8 columns they are not: 17.8 ms as
they are, 17.4 without the unpack arithmetic, 16.6 without the write-back, 16.6 without the barriers, 15.6 without all three. What is left is
the traffic through LDS (each weight stored once as FP16 and read by both halves of a wave, ~19 GB a pass by count) and occupancy; not yet
taken apart further. `mm_few` with two row tiles a wave: 29.4 and 33.0 ms. Storing the weights unpacked is worse: FP16 is 3.9 GB a pass instead of 1.09, ~39 ms of reading. The estimates that
led to the last two rows (18 and 20 ms) counted instructions and were wrong by a factor of 1.5 to 3. `mm_few-not-used.patch` beside
`extract.py` is the last one.

### Int8 WMMA does not help, and most of what is left of a round is not in the kernels

Two register-fed int8 designs, no LDS and no barriers, against the FP16 ones (840M, 2026-12-27):

- A drafted transposed int8 kernel (raw nibbles, Q8 activations; correct against a scalar reference): 6144x2048 at 8 columns 334 us, against
  238 for `mm_few` with two tiles; 2048x2048 142 against 90. Slower at 2, 3 and 4 columns too.
- ggml's own `mmq-few` (`GGML_HIP_RDNA35_MMQ=0`), whole passes in `llama-bench`, ms:

| tokens in the pass | 2 | 3 | 4 | 8 | 16 |
|---|---:|---:|---:|---:|---:|
| LFM3, ours | 25.3-25.5 | 25.7-25.8 | 25.7-26.1 | 27.0 | 28.9-29.0 |
| LFM3, ggml int8 | 36.6 | 37.3 | 39.4 | 38.7 | 47.5 |
| Ministral 3 3B, ours | 48.5 | 50.4 | 50.5 | 51.7 | 54.6 |
| Ministral 3 3B, ggml int8 | 67.7 | 74.9 | 81.8 | 75.1 | 95.7 |

A pass of 8 tokens is 27.0 ms here and a round of 7 guesses (also 8 tokens) 42.2 ms in the server. The output head for eight positions
instead of one accounts for about 2.3 ms of that by the kernel benches. **About 13 ms a round are unexplained**; candidates, none measured
yet, are copying and sampling eight rows of 128,000 logits, rollback of the recurrent state and rebuilding the graph.

### A round and a token, timed in the server

24 recorded requests (4,322 tokens, temperature 0), no clock ceiling, means in ms:

| | ordinary token | 8-token round |
|---|---:|---:|
| graph build and allocation | 0 | 0.7 |
| submission, waiting, copying the logits | 15.6 | 32.5 |
| **sampling and accepting** | **1.02** | **4.43** |
| other | 0.4 | 2.2 |
| whole iteration | 17.0 | 39.8 |

The token after a round costs 1.0 ms more for its own graph build, and its submission takes 1.2 ms longer.
Of the 13 ms called unexplained above, 4.4 were sampling, about 4 are graph rebuilding and its neighbours, and the pass itself is
about 3 ms slower than `llama-bench` plus the head estimate; that rest is not explained.

Sampling ran LFM3's repeat penalty (1.1 over 64 tokens, from the GGUF) as a hash lookup for each of 128,000 tokens and then a top-k over
all. It now takes the `top_k + penalty_last_n` largest logits straight from the output. Penalties only lower logits, so the result is
the same: 3,000 random top-k cases and 4,000 with penalties agree with the full computation, and all 24 replies are identical.

| | before | after |
|---|---:|---:|
| sampling and accepting, ordinary token / round, ms | 1.02 / 4.43 | 0.16 / 0.65 |
| whole iteration, ordinary token / round, ms | 17.0 / 39.8 | 15.9 / 36.3 |
| server, tok/s | 64.0 | **68.7** |

With the 2400 MHz ceiling, 20 of these requests run at 67.2 tok/s (no ceiling-on measurement of the same requests from before).

### Ministral 3 3B: products with a residual add, and its own lookup rule

A kernel profile put 41 % of Ministral's decode time in ggml's generic kernels: `MUL_MAT` + `ADD` was fused into them before the RDNA3.5
kernels were asked, and those have no bias. That was every `ffn_down` and `attn_output`. The pair is now left unfused when the kernels fit:
tg128 29.5 -> **34.4 tok/s**, pp512 530, LFM3 unchanged (67.0).

Lookup on 33 of its own recorded requests (872 tokens, temperature 0, 2400 MHz ceiling, the same text every time), tok/s:

| match \ guess | 5 | 7 | 10 | 15 |
|---:|---:|---:|---:|---:|
| 2 | 34.9 | | 35.3 | |
| 3 | | 36.0 | | 36.7 |
| 4 | | 36.5 | | **37.1** |
| 5 | | 36.0, 36.2 | | 36.6 |

33.0 without lookup. Differences of a few tenths are within repeats. For LFM3 the simulator, with a round at its new cost, puts match 5 and
guess 7 within 0.3 % of the best rule (66.7 against 66.9), so there is nothing left in that choice.

### What an ordinary token waits for: gate/up taken apart

Per launch, 7680x2048 twice, packed, in microseconds (reads alone: every word loaded, no dots; compute alone: 16 rows read over and over):

| GPU clock ceiling | whole | reads alone | compute alone |
|---:|---:|---:|---:|
| 2900 | 224 | 191 | 175 |
| 2400 | 239 | 193 | 211 |
| 2000 | 265 | 196 | 252 |

So memory leads at 2900 MHz and compute at the 2400 the server runs with. For the plain two-row kernel, taking the activation from a constant
instead of LDS cuts compute alone from 88 to 48 us; not staging it saves 4.

| tried | result |
|---|---|
| FP16 bias taken out of the inner loop (32 of its additions gone) | 67.4 -> 67.3 tok/s, not used |
| 2, 4 or 8 row tiles a work group, staging once | gate/up 3-11 % slower at 2900, plain unchanged |
| next block's loads before this block's dots | slower or equal |
| 2 or 5 rows per lane group, gate/up | 7 and 83 % slower |
| **3 rows per lane group, gate/up** | **5 % faster at 2400, 1 % at 2900** |

With the last one, tg128, alternating runs:

| | 2900 MHz | 2400 MHz |
|---|---:|---:|
| LFM3-1.7B | 67.1, 67.6 -> 67.9, 67.7 | 63.6, 63.3 -> **65.2, 65.2** |
| Ministral 3 3B | 34.1 -> 34.5 | 32.8 -> **33.6** |

In the server, 20 recorded requests under the 2400 MHz ceiling: 67.2 -> 68.7 tok/s. 18 of 20 replies are identical, the other two part at a near-tie
and stay sensible. It is rounding: decode perplexity over 6 x 512 tokens is 59.2913 against 59.2864, chunks move both ways, and a second run
repeats the first exactly.

### What a wave reads belongs in one run of memory

The table above has the reads of gate/up at 191 us, taken with one row per lane group. With the three rows of the kernel in use the same
reads, no arithmetic, take **249 us**, longer than that whole kernel (222). So the limit was neither arithmetic nor bandwidth but the order of the requests: a wave
read 12 places at once, three tiles of rows in each of two matrices, each with its headers in a separate plane.

The packed copy now holds what each wave reads as one run: for every block of K two tiles of four rows with their headers, two of one matrix, or
one of `up` and one of `gate` in the same copy. Microseconds, 7680x2048 pair, 2400 MHz:

| | reads alone | whole kernel |
|---|---:|---:|
| separate tiles and headers, 3 rows per lane group (before) | 249-253 | 222-225 |
| one run, 1 row per lane group | 172 | 225 |
| one run, 3 rows per lane group | **157** (113 GB/s) | 244 |
| one run, 1 row, activation spread over LDS banks | | 209 |
| one run, 1 row, spread, nibbles as shift and mask (**in use**) | | **204** |

The last two steps are Sol's (GPT) drafts: eight lanes read four pairs of the activation each, which natural order puts on a quarter of the
LDS banks; and nibbles stored so that a shift, an AND and an OR make the FP16 operand 16 + q, the 16 taken off once a group. On the old layout
both made the compute-alone time shorter and the kernel no faster. **Neither the layout nor the arithmetic was worth much without the other.**

Result, tok/s, alternating runs:

| | before | after |
|---|---:|---:|
| LFM3-1.7B tg128, 2900 MHz | 67.2, 67.1 | **73.3, 73.5** |
| LFM3-1.7B tg128, 2400 MHz | 64.7, 64.7 | **70.6, 70.4** |
| Ministral 3 3B tg128, 2900 / 2400 MHz | 34.5 / 33.7 | **37.5 / 36.1** |
| LFM3 in the server, 20 recorded requests, 2400 MHz | 68.7 | **73.4** |

19 of 20 replies are identical; decode perplexity over 6 x 512 tokens is 59.277 against 59.291. The copies take the same memory.
The earlier "about 100 GB/s is all memory gives" was a property of the layouts measured, not of the memory. Q6_K followed, below.

### Q6_K in one run of memory, and passes of 2 to 4 tokens from packed weights

llama.cpp fork 510b7fe18 and 80449b456. Q6_K now has the same arrangement, eight rows a lane, the output head included (+215 MB). A new
kernel multiplies 2 to 4 columns from the packed Q4 weights; larger batches still use the FP16 WMMA kernel. Alternating at 2400 MHz:

| tok/s | before | after |
|---|---:|---:|
| LFM3 tg128 | 70.4 | **74.9** |
| LFM3 pp2 / pp3 / pp4 / pp8 | 70 / 102 / 136 / 262 | **131 / 166 / 178** / 268 |
| Ministral tg128 | 36.0 | **38.85** |
| Ministral pp2 / pp3 / pp4 / pp8 | 37.5 / 54 / 71 / 140 | **69.3 / 86 / 92.5** / 140 |

The head went from 734 to 503 us, the speed of reading it. `ffn_down` went from 142 to about 120.

Clocks per instruction and SIMD, measured (2.4 GHz, 8 SIMDs): any VALU 1; a VOPD pair of `dot2acc` 2, so pairing gains nothing; `ds_load`
of 32, 64 and 128 bits 2, 4 and 12; WMMA 16x16x16 FP16 36; `permlanex16` 1.

What did not work:

- **Eight columns in the new kernel** looked fast alone and made the server slower (70.9 against 75.0). The bench had blanked
  `__launch_bounds__`, which held back the WMMA kernel it was compared with (854 us in the bench, 490 in the model).
- **128-bit LDS loads split in two** break the bank arrangement and are slower.
- **Loading weights a step ahead** helps Q4 slightly and hurts Q6. **Capping VGPRs** spills. **More than 32 KB of LDS** in a group of 256
  threads takes a WGP from four groups to three.
- clang 23: `__builtin_bit_cast(H2, v[i])` of an `ext_vector` element always reads element 0. Pass the element by value first.

### GPU memory cached: 75 to 83 tok/s

All of `gpumem=` was mapped uncached, and a driver bug made every comparison say it did not matter. Fixed, LFM3 decodes 10 % faster and
Ministral 8 %, with the same kernels: `AMDGPU_GART_INVALIDATE_RANGE.md`. The same kernels on Linux are slower than here.

### Short guesses win now

A pass of two tokens costs little more than one, so guessing one token after a single matching one is best for both models.
Server, 20 recorded requests, 2400 MHz, match/guess. LFM3 uncached | cached, Ministral cached (its own requests):

| | 1/1 | 2/2 | 3/3 | 1/2 | 2/3 | 3/5 | 4/5 | 5/7 | 4/15 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| LFM3, uncached | **80.1** | 79.1 | 77.9 | 71.8 | 74.6 | | | 77.7 | |
| LFM3, cached | **87.5** | 85.1 | | 77.0 | | 77.5 | | | |
| Ministral, cached | **47.3** | 46.9 | 45.3 | | | | 45.5 | | 47.3 |

Guesses are kept at 5 tokens or fewer for now.

### Agent tasks after the evening's changes

Before the three-row kernel, 2400 MHz, lookup 5/7 for LFM3 and 4/15 for Ministral:

| | LFM3, 2 rounds | Ministral, 4 rounds |
|---|---:|---:|
| passed | 26/32 | 48/64 |
| verified tasks an hour, a Wh | 229, 7.7 | 937, 41.2 |
| decode in the server, tok/s | 66.7 | 41.1 |
| wall time of each round, s | 138, 270 | 39, 36, 76, 33 |

LFM3 decodes 5 % faster than in the run before (246 an hour) and did fewer tasks: it wrote more tokens, and two rounds differ by a factor of two.
Runs this short cannot show a change of a few per cent; use the replays for that. Ministral's 76 s round is ic-12 at its request limit again.

### Agent tasks with cached GPU memory

2400 MHz, lookup 1/1, the same 16 tasks:

| | LFM3, 2 rounds | Ministral, 4 rounds |
|---|---:|---:|
| passed | 25/32 | 49/64 |
| verified tasks an hour, a Wh | 308, 10.6 | 1196, 55.0 |
| decode in the server, tok/s | 86.8 | 46.0 |
| package power, W | 28.9 | 21.6 |

### There is no idle time in a token

An earlier count put a token at 223 launches and 8.4 ms of kernels, and left 3.5 ms unexplained. The count was wrong: it divided by the wrong
number of tokens. The logits kernel ran 60 times in 20 000 launches, so an LFM3 token is **333 launches**. Timed one at a time the kernels add up to
12.5 ms a token (752 ms over 60 tokens); queued, a whole token takes 12.2 ms. The GPU is busy all the time, so a deeper queue or a cheaper host path has
nothing to win. Per token: gate/up 4.3 ms (24 launches), Q6_K 3.4 (18), small Q4 products 2.3 (76), Q4 down 1.4 (12), the rest about 1.1.

Measured and not kept:

- **Writing GL2 back only before the host looks** instead of after every launch: 82.65 and 82.58 tok/s as it is, 81.78 and 81.70 lazily; Ministral 42.56
  and 42.27. A first comparison had shown "no difference" because `libggml-hip.so` names the HIP library by absolute path and both arms had run the
  installed one. Swap the file with `userspace/hip/tests/hipswap.sh`, which puts the default back.
- **A second scheduler for passes of 2 to 8 tokens**, so that they and single tokens stop evicting each other's graph: builds fell from ~200 to ~20 us a
  pass, 87.3 -> 88.0 tok/s. Too little for the code it takes.
- Reusing the graph with Ministral's attention temperature is kept (one line, 0.3 ms a token).
- The ~130 ms a request spends outside the server's own timers in the agent runs is the workstation's WiFi round trip. On the yoga it is ~3 ms.

### Guessing by measured odds: 87.6 to 92 tok/s, Ministral 47.7 to 52.8

Lookup 1/1 guesses after every token it has seen before and is right 32 % of the time. `LLAMA_NGRAM_ADAPT` (`common/ngram-adapt.h` in the fork) keeps contexts of
1 to 6 tokens and scores every generated token against the guess it would have made, by context length and by how consistent the context has been. It
then drafts 0 to 3 tokens, as many as pay for the wider pass (1 : 1.12 : 1.40 : 1.72 for 1 to 4 tokens). The odds are learned while it runs; no table ships.
Mode 1 looks at the conversation only, mode 2 also at what the model wrote for earlier requests. It costs about 1 us a pass.

| 20 recorded requests, tok/s | LFM3 | accepted | Ministral | accepted |
|---|---:|---:|---:|---:|
| 1/1 | 87.6, 87.5 | 32 % | 47.7, 47.7 | 35 % |
| mode 1, up to 3 | 90.3, 90.3 | 43 % | 49.2 | 48 % |
| mode 2, up to 3 | 92.0, 91.9 | 44 % | 52.8, 52.8 | 54 % |

Simulated on 205 recorded LFM3 turns with every task held out of its own table, the same code gives 88.8, 94.7 and 101.7. Without that hold-out mode 2 looked
better still, because repeats of a task had seen its answers. The same leak is in the agent runs below: only the first round is a fair comparison.

| agent tasks, tok/s by round | 1 | 2 | 3 | 4 |
|---|---:|---:|---:|---:|
| LFM3 1/1 | 87.3 | 86.3 | | |
| LFM3 mode 2 | 90.5 | 95.7 | | |
| Ministral 1/1 | 45.5 | 45.2 | 45.0 | 47.3 |
| Ministral mode 2 | 50.4 | 56.2 | 57.8 | 58.7 |

LFM3: 25/32 passed, 305 tasks an hour, 10.6 a Wh, no change: it wrote 7 % more tokens. Ministral: 51/64, 1346 an hour, 67.6 a Wh (these include the
repeats). Mode 2 is the default of `serve-gpu.sh`; **use `ADAPT=1` when runs must not influence each other's speed.**

### A review by Astra: one draft measured, three bugs fixed

`gpt-6.3-astra` at low effort read the kernels, the launch path and the guessing code (`userspace/hip/tests/driver-hunt/REPORT-astra.md` in the Akuma repository).

- **Q6_K is not slow.** It counts 374 MB a token for that class, 110 GB/s over 3.4 ms.
- **Q4 `ffn_down` staged ten blocks at a time**, a third of the LDS, so that more groups fit: 109.1 -> 107.6 us a launch, tg128 82.31-82.62 against
  82.48-82.84, 102/102 matrix tests. Within the noise and not kept; LDS is not what holds this kernel at ~76 GB/s.
- **Fixed:** a refused launch used up the pending cache invalidation; `drain` reported success after a timeout in the synchronous modes; the guess table
  did not notice tokens replaced at the same length. None was seen to happen. Speed is unchanged (91.7-91.9 tok/s before and after).
- **Open, by its reading:** the packed-weight cache is keyed by address and size, not by shape, and its lock ends before the consumer is queued.
- **Untested:** Q, K, V and the attention gate as one grid (its estimate 0.03-0.10 ms a token), odds by draft depth, fewer live registers at 3 and 4 columns.

### Theories, two of them tested

Astra (`gpt-6.3-astra`, low effort) was asked for theories with predictions that could fail (`userspace/hip/tests/driver-hunt/REPORT-astra-theories.md` in the Akuma
repository).

**Blending every match beats trusting the longest one.** Its predictor keeps up to four followers with counts for the last 1-6, 9 and 12 tokens, lets all of them
vote, and measures its odds as before. Developed on 7 tasks and scored once on the other 8: 102.4 -> 106.4 tok/s simulated with earlier requests, better on
all 8; 95.4 -> 95.6 from the conversation only. In the server:

| 20 recorded requests, tok/s | before | blended | accepted |
|---|---:|---:|---:|
| LFM3, mode 2 | 92.1, 91.8 | 93.5, 93.6 | 44 -> 51 % |
| LFM3, mode 1 | 90.2 | 91.6 | 43 -> 50 % |
| Ministral, mode 2 | 53.0, 52.8 | 53.7, 53.9 | 54 -> 61 % |
| Ministral, mode 1 | 49.1 | 49.5 | 48 -> 54 % |

It is the default now, for about 6 us a pass. By its count, with hindsight and these pass costs: 183 tok/s if every guess were right, 163 if only tokens already
seen could be guessed, 118 for the best single copy after the last token. Skipping over a changed token, path structure, a second candidate for the same
position and odds by depth did not help.

**Why `ffn_down` reads slower.** `userspace/hip/tests/rows/` times the Q4 kernel by number of waves, on weights it has not read before. GB/s of weights:

| | 256 waves | 1024 | 4096 | loads only | arithmetic only |
|---|---:|---:|---:|---:|---:|
| K = 2048 | 87 | 96 | 104 | 114 | 172 |
| K = 7680 (`ffn_down` is 256 waves) | 84 | 86 | | 114 | 168 |
| K = 7680, activation in thirds | 85 | 93 | | | |

An empty launch in a queue takes 1.1 us, so launching is not the cost; a small product loses to its short run. Memory and arithmetic each cost the same per byte
at either K. At K = 7680 they overlap badly: 82 us of loads and 57 of arithmetic take 105. Fitting more groups fixes that for a matrix four times as large,
but 256 waves are too few to profit. Loading a block ahead made every shape slower except `ffn_down` in thirds, where it made no difference. Even loads-only speed
in `ffn_down` would save 0.3 ms a token.

### Remembering earlier requests across restarts

`LLAMA_NGRAM_LOG=FILE` appends every generated token to a log (about 5 bytes each, mode 0600) and replays it at the next start: 39 000 tokens are 170 KB, and
210 000, the most it replays, take 0.2 s on the workstation. Damaged records are skipped. LFM3, recorded requests of one half of the tasks, tok/s:

| the log holds | first half | second half |
|---|---:|---:|
| nothing | 92.9, 92.6 | 90.8, 90.4, 90.5 |
| only the other half's tasks | 93.6, 93.5 | 91.5, 91.4, 91.4 (and 87.6 once, same guesses) |
| earlier runs of the same tasks too | 111.4, 111.3 | 113.9, 113.9 |

So it is worth 1 % on new work and 20-26 % on repeated work. It is off by default (`LOG=1` in `serve-gpu.sh`): with it, every run changes the speed of all
later ones. Delete the file to forget; it holds what the model wrote.

### A small network beside the tables: not worth it

The idea was Astra's: let the idle CPU guess with a tiny model. Tested offline before building anything. A GRU (256 wide, 4.2 M parameters, about half of them LFM3's own token vectors
reduced to 384 dimensions) was trained on 157 000 and 386 000 tokens LFM3 had written for other tasks; the tables were given the same history. Scored on the first attempt
at each held-out task, with the server's pass costs:

| | tasks 1 | tasks 2 |
|---|---:|---:|
| next token right: tables, network, either | 48 %, 31 %, 55 % | 40 %, 32 %, 49 % |
| tables alone, tok/s | 102.0 | 95.1 |
| network alone, free | 90.8 | 90.7 |
| both, network free | 102.9 | 97.2 |
| both, 0.3 ms of CPU for each guess | 99.3 | 93.7 |

The bar was +10 %. A free network gives 1-2 %, and one that costs 0.3 ms loses 1.5-3 %. Running it while the GPU works would hide the cost but leave it to guess across an unknown
token, so it cannot beat the free row. It knows things the tables do not (6-9 % of tokens), but not when to trust itself. 2.5 times the training text moved it from 30 to 31 %.

**The simulations above flatter mode 2.** The 205 recorded turns hold every task four times. Holding a task out of the starting table did not stop the tables from learning it on the
first attempt and repeating it on the next three. The server measurements stand on their own; compare those.

### Tool responses: the stock opening is short, the thinking is long

Kirill's question: are most guesses not a fairly standard reply to a bash result? In 51 recorded LFM3 turns (the first attempt at each task, 14 855 tokens, 35 of
them after a tool response), the openings are partly stock ("The command returned ...", "We need to print ..."), then it is about the names and numbers in the result. Share of tokens
whose top guess is right, tables warmed on other tasks:

| | tokens | right |
|---|---:|---:|
| after a tool response: tokens 1-4, 5-16, 17-64, later | 140, 420, 1596, 9726 | 57 %, 55 %, 47 %, 48 % |
| in thinking | 13 194 (89 %) | 44 % |
| in tool calls | 1144 (8 %) | 85 % |
| in answers | 517 (3 %) | 46 % |

- **A table for openings**, keyed by the distance from the tool response and by what came back (empty, short, long, its end): no change, 100.7 tok/s simulated. The
  12-token contexts already see that a turn starts, and the first 16 tokens of the turns after a tool are 4 % of the output.
- **More weight for the latest message**, tool response included: 100.7 -> 101.3 at four times the weight of the rest. Below what the server can show; not built.

Nine tokens in ten are thinking, and thinking is the hardest to guess next to answers. Fewer of them would save more time than better guesses.

### Branching on a tool result while the command runs

Kirill's idea: write the reply to a guessed result while the command is still running, keep it if the guess was right. This part is simulation and estimate; the prototype is in the next section.

- **The harness's recorded tasks have nothing to hide.** The time between LFM3's turns is 106 ms, 2.1 % of the run (Ministral 5.7 %), and 100 ms of that is `meow.py` sleeping
  after each successful turn (`stop.wait_ms(ms)`). The commands take about 6 ms; one pass of the model takes 12.7 ms.
- **Guessing the result** (1446 responses, guesses from other tasks only): five short branches get 22.5 % exactly right; twenty get no more. Exit status first raises the matched
  tokens from 3.1 to 7.6 on average; a long shared prefix or sorted lines add 0.1-0.2. Empty output with status 0 is 12 % of the results.
- **It pays when the command is slow**, up to the length of the reply. `experiments/tasks-slow/wait-0` is that case: write a file, wait 5 seconds, check that it exists.
  Five runs of LFM3, all passed, all with one command (`... && sleep 5 && test -f hello.txt && echo "File exists" || echo "File does not exist"`). The model waited 5.11 s each
  time, then took 1.6 s on average to read the result and write the reply (1.2-2.0 s). A right guess would hide all of that: 17 % of the time in these runs.
- **The result was in the command.** "Empty, status 0" would have been wrong five times out of five; the string of the command's own success `echo` is right five times out of five.
  One task, so a lead rather than a rate.
- A command from a branch must not run before the real result has confirmed it.

### The branch prototype, measured

`MEOW_BRANCH=1` in gym's `experiments/tbench/meow.py` (off by default; `TBENCH_BRANCH=1` for `run.py`). 50 ms into a command it writes the reply to "it worked" on the
conversation's slot, and to "it failed" on the other slot 0.45 s later. The guessed text is what the command has printed so far plus its own `&& echo`/`|| echo` or
`then echo`/`else echo` text, else nothing, with status 0 and 1. For `sleep N && cat FILE` it reads the file at once and again when it changes. A reply is used only if the real
result is exactly the guessed text, and no command from it runs before that. `test_branch.py` checks right, wrong and broken branches against a fake server.

LFM3, `experiments/tasks-slow` (a 5 second wait; a 20 second background build that works, and one that fails):

| | guessed | wait for the reply, off | on |
|---|---:|---:|---:|
| `wait-0`, first round (4 runs each) | 4 of 4 | 1.44 s | 0.00 s |
| `wait-0`, last round (3 each; LFM3 wrote `if ... then echo`, not known yet) | 0 of 3 | 1.81 s | 1.93 s |
| `watch-*`, first version | 1 of 12 | | |
| `watch-*`, reading the file, last round | 10 of 14 | 4.4 s (6 results) | 0.9 s |

- `wait-0` took 8.5 s without and 6.8 s with branches when the guess was right. The present rules guess all 19 recorded results of that task, the ones they were written from included.
- **A late right guess can lose.** The other slot had not seen the conversation and read 2372 tokens first. Now it reads them at the start of the wait, and the first branch stops when
  the file changes. With the change 1 second before the end: 0.65 s saved at equal reply length (12 pairs); without the early reading about 1.6 s lost (6 pairs).
- **Total time of the watching tasks says nothing** (32 to 180 s): it depends on the waiting loop LFM3 writes. Five of 38 watching runs ran into the 180 s limit, 3 of 14 without branches
  and 2 of 24 with, all in such loops. meow ignores the timeout the model asks for.
- **meow slept 100 ms after each turn and looked for the end of a session once a second.** Both are gone, so tasks per hour from before 27 December, 22:00 do not compare with later ones.
- **The server ran out of memory during these tests.** llama-server keeps up to 8 GiB of earlier conversations; beside the 6 GiB GPU pool that does not fit in 16 GB.
  `serve-gpu.sh` now passes `-cram 1024`; 4.2 GB stayed free through the runs that followed. The kernel refused the page while 2.3 GB of file pages were cached: not looked into.

### More tasks

`experiments/tasks-more`: 12 more InterCode and 22 more NL2Bash tasks, scored apart from the first 16. LFM3, two passes, no branches: **53 of 68** (InterCode 18 of 24, NL2Bash 35 of 44),
59 of 68 if any output counts rather than the last. 94.5 tok/s with 48 % of the guesses right, on tasks this server had not seen: the first 16, repeated often, gave 92.8-93.6 and 51 %.
Six of the 15 misses had the right output and then ran another command.

## The runtime: draining, parking, and a comparison that was not one

Every runtime comparison before 2026-12-27 tested `/opt/hip/lib`'s library against itself. `libamdhip64.so` had no
soname, so the linker had recorded its absolute path in `libggml-hip.so` and `LD_LIBRARY_PATH` did not apply. "Batched
doorbells: no gain" was therefore never measured. The library now has a soname; a consumer linked before that still
needs the file itself replaced. Measured that way, 4 repetitions each, twice:

| runtime | tg128 tok/s | cores, W | GPU, W | fence reads per 20 000 launches |
|---|---:|---:|---:|---:|
| mode 4 as first written | 66.1, 66.3 | 3.7 | 26.2 | |
| + batched doorbells, no per-launch allocation, drain, spinning | 66.4, 66.1 | 3.3 | 26.5 | 21.8 million |
| the same, parked on the fence | 66.3, 66.5 | 2.55 | 27.0 | 16 thousand (13 thousand waits) |

- **Parking.** `MONITORX`/`MWAITX` on the fence's line, bounded at 100 000 TSC ticks: the GPU's coherent write wakes the
  core, with no kernel or interrupt involved. It is the default; `AKUMA_HIP_WAIT=0` spins. The power goes to the GPU at the
  42 W limit, and decode does not get faster for it: memory is what it waits for.
- **Draining.** A killed process's launches keep running, and the next process fills the same arena. `Runtime::init` now
  queues a bare fence and waits for it first. Four `kill -9`s in the middle of a run, each followed at once by a new
  run: 66.5-67.1 tok/s. A stuck queue fails `init` with what to do, and after one timeout every later call fails at once
  instead of after its own 10 s.
- **The fence read** was a plain copy in a loop, which a compiler may read once. It is volatile now.
- Copies per token are ~10, not ~110, now that no weights are on the CPU, so tracking which need a drain was not done.

## Still open

- `llama-server` hung on SIGTERM once with a GPU build; not investigated.
- Packed weights are a second copy (~870 MB); MMQ would have to read the packed layout to drop it.

Where each part of a token goes, function by function, and what could be cut: `LFM3_DECODE_TOKEN_CATALOGUE.md`.

## The merged build, checked on the yoga7 (28 December 2026)

ebcde68d (merged to `main` as dc2f6392) changes types in the GPU and claimed-RAM paths, not values. Old and new kernel, `gpu` and HIP library ran the same script: 2437 `MUL_MAT` tests pass on
both; 300 tokens of greedy text from LFM3 and from Ministral are the same bytes; decode 81.0 -> 82.4 and 42.4 -> 42.6 tok/s at 2400 MHz; 20 programs in a row lose no memory; the GPU works after five
`kill -9` in the middle of a run. Then 400 Ministral agent runs without an error. An ssh connection was lost for about 90 seconds in the first two minutes after boot; it did not come back in 568 pings,
434 of them during the matrix tests, and has no known cause.
