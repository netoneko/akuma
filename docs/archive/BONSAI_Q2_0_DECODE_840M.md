# Ternary-Bonsai Q2_0 decode on the Radeon 840M: 17.8 to 40.6 tok/s (2026-12-29)

Yoga7, 2400 MHz GPU ceiling, `llama-bench`, llama.cpp fork `akuma-hip`. The weights are 2-bit codes, 64 to a factor.

| tok/s | 9B | 27B | commit |
|---|---:|---:|---|
| ggml's kernel | 17.8 | 5.8 | |
| masks instead of byte shuffles | 21.2 | | `034eb01b6` |
| int8 activation stored in the order of the codes (idea: PrismML's fork, MIT) | 23.0 | | `2654395a6` |
| four rows a lane | 33.5 | 10.5 | `4654334ed` |
| own kernel, packed weights | **40.6** | 11.2 | `50b8d13f2` |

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

**Memory.** The packed copy is as large as the weights and prefill still reads the native ones. With `gpumem=10240` most of the 27B does not
fit twice, and what does not fit runs on ggml's kernel. Prefill from the packed layout would remove the second copy.
