# LFM3 decode on the Radeon 840M: 24 to 54 tok/s (2026-12-26)

LFM3-1.7B Q4_K_M, `llama-bench`, ggml-hip (llama.cpp fork `akuma-hip`) on Akuma's HIP runtime, yoga7 on the charger.

| state | tg128 tok/s | pp512 tok/s |
|---|---:|---:|
| ggml's kernels | 22-25 | ~290 |
| + Q6_K weights on the GPU | ~34 | |
| + RDNA3.5 mat-vec kernels (`userspace/hip/tests/matvec`) | ~40 sustained, 50.7 at best | 505 |
| + packed gate/up and Q6_K down | 42 sustained, 55 for the first ~8 s | |
| + GPU clock floor 2900 -> 2400 MHz | **54.3 +- 0.5** (10 runs back to back) | **718 +- 43** |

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

## Batched doorbells

The runtime commits from the launch-path hunt (no per-launch allocation, a doorbell per four launches) measured within
noise: decode is GPU-bound. As written, the batching never rang the doorbell in the synchronous modes; fixed. Copies per
token are ~10, not ~110, now that no weights are on the CPU, so tracking which copies need a drain was not done.

## Still open

- `powersaved` does not know about the GPU. On battery its fabric ladder opens on *CPU* load: today that works because the
  launch thread spins (one core of twelve is 8.3 %, the threshold is 8 %), and DRAM traffic then widens it to 1200. Waiting
  on an interrupt instead would drop CPU load under 5 % and close the fabric to 400 MHz in the middle of a decode.
- The floor is set by hand after boot. It belongs to `powersaved`.
- `llama-server` hung on SIGTERM once with a GPU build; not investigated.
- Packed weights are a second copy (~580 MB of the 2 GB `gpumem=`); MMQ would have to read the packed layout to drop it.
- Correctness of the FP16 activation: 200 greedy tokens matched ggml's kernels (log-probability within 0.024), on
  repetitive text. No perplexity run yet.
