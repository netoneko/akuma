# Ternary-Bonsai Q2_0 on the Radeon 840M: decode 17.8 to 40.6 tok/s, prefill 147 to 192 (2026-12-29)

Yoga7, 2400 MHz GPU ceiling, `llama-bench`, llama.cpp fork `akuma-hip`. The weights are 2-bit codes, 64 to a factor.

| tok/s | 9B | 27B | commit |
|---|---:|---:|---|
| ggml's kernel | 17.8 | 5.8 | |
| masks instead of byte shuffles | 21.2 | | `034eb01b6` |
| int8 activation stored in the order of the codes (idea: PrismML's fork, MIT) | 23.0 | | `2654395a6` |
| four rows a lane | 33.5 | 10.5 | `4654334ed` |
| own kernel, packed weights | **40.6** | 11.2 | `50b8d13f2` |
| weights packed in place | 40.3 | **13.3** | `8af832456` |

**The kernel** (`q2_stream` in `mmvq-rdna35.cu`, bench in `userspace/hip/tests/q2`). A wave takes eight rows and reads one run of memory. A byte
holds the codes of four rows for one weight position, so four dots with the whole byte and three masks of it give all four row sums after a
subtraction per 32 weights. The activation is quantized once for all its consumers. GB/s, group of 128 / 256 lanes:

| | kernel | loads alone | arithmetic alone |
|---|---:|---:|---:|
| 9B gate/up (4096 x 12288, two matrices) | 115 / 114 | 120 | 140 |
| 9B down (12288 x 4096) | 103 / 112 | 117 | 164 |
| 9B output (4096 x 248320) | 117 / 116 | 121 | 143 |
| 27B gate/up / down | 118 / 115 | 121 / 120 | 147 / 171 |

**Checks.** `test-backend-ops` q2_0: 393 OK, 0 failed, 28 of them with these row lengths. Perplexity one token at a time, 3 x 512 tokens: 43.581
against 43.586 with ggml's kernel.

**What is left.** The weights take about 20 of a token's 24.6 ms. The rest is about 900 launches a token, among them 130 multiplications and 130
Hadamard transforms before the products, and the state update of the linear attention layers (62 us each, 24 a token).

**Prefill and memory** (`8af832456`). The packed form has the size of the native one, so it replaces it in the weight buffer and is restored before
anything else reads the tensor. A batch kernel (FP16 cooperative matrices, 256 x 64 tiles, codes to FP16 by a byte-permute table) reads it. Up to five
columns go through the decode kernel. 9B pp512 147 -> 192 tok/s, 27B pp256 43 -> 56, and all of the 27B now has the decode kernel.

A gate/up pair's packed waves lie half in each tensor. Choosing the half per lane put the address of every load in vector registers and cost 6 % of the
decode kernel. Choosing it once per workgroup costs nothing.

**Checks of the prefill work.** `test-backend-ops` for Q2_0, Q4_K and Q6_K: 1104 OK, 0 failed, with packing forced and with it off. Perplexity over
6 x 512 tokens 37.551 against 37.545 before. LFM3 Q4_K_M speed unchanged (967 / 82 tok/s).

## Short reads, and 4-bit matrices (2026-12-29)

In the recorded agent runs (9B, 50 tasks, bash) 110 of 165 reads add 32 tokens or fewer, 24 on average, and took half of the reading time. The
prompt cache already works, so these tokens are new. The server read each such prompt in two passes, the last 4 tokens alone, to make a
checkpoint before them. `a5c906e23` reads up to 128 new tokens in one pass and keeps the checkpoint made before them.

- 52 recorded turns replayed, one token each: 9 short reads, median 326 -> 275 ms; all 52 first tokens the same, log-probability within 0.02.
- Repeating a turn, going back to an earlier one and returning: 15 of 15 answers equal a read without the cache.
- Estimate from the measured time per read size, not a rerun: reading in the 50-task run 88 s as recorded (older kernel), 59 s with `q2p`,
  48 s with `q2p` in one pass. With bash+write 121, 81 and 68 s.

A read is almost all matrix products, in blocks of 16 columns: 8 tokens 125 ms, 16 135, 24 190, 32 204, 512 2672.

**Integer matrices.** Instruction peaks at 2400 MHz: FP16 and int8 2.32 TMAC/s, int4 4.37. Ternary codes fit in 4 bits but the int8 activation
needs two int4 passes, so the real limit is 2.18. `m4_wmma` in `userspace/hip/tests/q2/q2.hip` (`-DMM -DM4 -DM4C=16|32|48`) does that, without LDS,
and its results check. Gate/up product of the 9B:

| Columns | FP16 (shipped) | int4, 16 wide | int4, 32 wide | int4, 48 wide |
|---|---|---|---|---|
| 8 | 1472 us | 1340 | 1560 | 1570 |
| 16 | 1514 us | 1352 | 1570 | 1594 |
| 32 | 2267 us | 2679 | 2448 | 2438 |
| 512 | 31.9 ms | 42.5 | 39.0 | 36.4 |

About 10 % faster up to 16 columns, slower above. 64 wide does not fit in the registers and spills (62.6 ms at 512). Not shipped.
