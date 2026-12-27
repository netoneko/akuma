# Brief: find what is left to win in LLM decode on a Radeon 840M

**Time box 30 minutes.** Write `REPORT.md` early and keep it current; put code in `draft/`. No subagents. The target machine is not
reachable, so you cannot measure: mark every claim measured (cite where) / read / estimate, and give the smallest experiment that decides it.
Work only in this directory; read `../llama-akuma-hip` if you need more, do not change it. **Never open GPL/LGPL source** (no Linux, no
Linux amdgpu/KFD). llama.cpp, LLVM, Mesa (MIT), ROCm (MIT), AMD manuals are fine.

## Machine and state
gfx1153, 2 WGPs / 4 CUs / 8 SIMD32, 2400 MHz ceiling, wave32, our own OS, driver and HIP runtime. Streaming reads peak at 120 GB/s.
2 MiB GPU pages; memory cached in GL2. LFM3-1.7B Q4_K_M (1.02 GiB, 24 layers): 82.5 tok/s in `llama-bench`, 92 in the server with guessing.

A token is 333 launches and 12.2 ms. The same kernels timed one at a time add up to 12.5 ms, so **the GPU has no idle gaps**; host launch
cost and queue depth are not leads. Per token, timed singly (includes a few us of launch and fence each):

| Kernel | launches | ms |
|---|---:|---:|
| `q4_stream_matvec<2048, true>` (fused gate + up) | 24 | 4.3 |
| `q6_stream` (12 of the ffn_down, the output head, a few others) | 18 | 3.4 |
| `q4_stream_matvec<2048, false>` (attention and conv projections) | 76 | 2.3 |
| `q4_stream_matvec<7680, false>` (the other 12 ffn_down) | 12 | 1.4 |
| norms with Q8 conversion, rope, conv steps, attention, copies | ~200 | ~1.1 |

By my estimate gate/up read weights at ~99 GB/s, the others at 74-79. The whole model at 120 GB/s would take ~9 ms.
A pass of 1/2/3/4 tokens costs 12.1 / 13.6 / 17.2 / 21.2 ms.

## Already tried: do not propose again without a new reason
Lazy GL2 write-back (1 % slower), unsnooped pages (no gain, hang), deeper batching of doorbells, merging small launches (~0.1 ms for 48
fewer), splitting gate/up, long guesses, a GPU clock floor. `HISTORY.md` has the rest with numbers; read it first.

## Questions, most valuable first
1. Why does the K = 7680 Q4 kernel read slower than gate/up although both use the same code, and what change closes the gap? The same for
   Q6_K. Look at rows per wave, waves per launch, imbalance between SIMDs, stride and bank patterns, tail effects.
2. The 76 small products take ~30 us each. How much is ramp-up and ramp-down at the barrier? Which launches in LFM3's graph are independent
   (Q, K, V) and could run without `CS_PARTIAL_FLUSH` between them, and what is that worth?
3. Passes of 3 and 4 tokens: where does the step from 13.6 to 17.2 ms come from, and is it avoidable?
4. Correctness: read the kernels, `src/ngram-adapt.h` and the launch path in `src/runtime.rs` + `src/lib.rs` for bugs or races.
5. Anything we have not thought of, including outside the kernels.

## Deliverable
`REPORT.md`: at most 6 ideas ranked by expected gain per effort, each with expected ms per token, how sure you are, and its deciding
experiment. `draft/`: the best one as a patch against `src/mmvq-rdna35.cu` (or whichever file it changes).
