# Two ideas for a faster mat-vec at three tokens a pass (Radeon 840M, 2026-12-28)

The Q4_K kernel for several tokens at once (`q4_stream_cols`, llama.cpp fork, `mmvq-rdna35.cu`) loads each activation for two rows
only, while the Q6_K one gets eight rows from a load. Two ideas from a review of the kernels, both timed on the yoga7 at a
2400 MHz ceiling.

**`half.hip`: four rows a load. Slower; dropped.** A lane holds 16 weights of four rows instead of 32 of two. Checked against a
CPU reference (error under 3e-7). Best of 12 groups of 12 launches, microseconds:

| shape | tokens | today | four rows a load | speed |
|---|---:|---:|---:|---:|
| gate and up, 2048 -> 7680 | 1 | 181 | 192 | -6 % |
| | 3 | 284 | 323 | -12 % |
| | 4 | 373 | 397 | -6 % |
| 2048 -> 2048 | 1 | 28 | 48 | -41 % |
| | 3 | 41 | 53 | -23 % |
| 7680 -> 2048 | 3 | 135 | 136 | -1 % |
| | 4 | 179 | 157 | +14 % |

So local-memory loads are not what holds the kernel back. Twice the scale factors are multiplied for each row, and the registers
leave room for 7 waves a SIMD instead of 9; which of the two costs more was not measured.

**`dot.hip`: the 8-bit dot instruction. Fast enough to be worth a kernel.** Instruction loops with nothing else in them:

| instruction | M wave instructions/s a SIMD | T weights/s, whole GPU |
|---|---:|---:|
| `v_dot2acc_f32_f16`, dual issue (today) | 1740 | 0.89 |
| `v_dot4_i32_iu8` | 1123 | 1.15 |
| `v_dot8_i32_iu4` | 1123 | **2.30** |

2.6 times the weights a second. The limit on the gain: at three tokens the gate-and-up kernel does 0.33 T weights/s, so arithmetic is
at most 37 % of its time, and `v_dot8` could take away about 23 % of the whole (1.3 times faster) if nothing overlaps. The price is
that activations must be rounded to 8 bits (two 4-bit halves, two instructions: half of the 2.6 is gone) or to 4 (all of it, with a
visible loss of accuracy). With 8 bits the arithmetic gain is 1.3 times and the kernel's about 1.1. **Not written.**
