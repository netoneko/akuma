# gfx1153 decode GEMV draft

The kernels accept one contiguous F32 activation vector and produce contiguous F32 outputs. Both K sizes are specialized at compile time. The activation is rounded to FP16 in LDS, with FP32 accumulation and no standalone quantization dispatch. See [REPORT.md](REPORT.md) for the format, ISA and timing analysis.

## Build and run

Run from the parent of this directory, with `draft/` below read as `matvec/`, with Clang 23 and the Akuma HIP installation at `/opt/hip`.

```sh
clang++ -std=c++17 -x hip --offload-arch=gfx1153 -O3 --rocm-path=/opt/hip \
  draft/bench.hip draft/q4.hip draft/q6.hip draft/q4_gate.hip -o draft/matvec-bench

./draft/matvec-bench
./draft/matvec-bench --shape q6-head --variant packed4 --iters 20
./draft/matvec-bench --shape q4-swiglu --variant decoded4 --iters 20
./draft/matvec-bench --shape q4-kv --warm --iters 20
```

Available shape names are `q4-attn-gate`, `q4-kv`, `q4-square`, `q4-conv-in`, `q4-ffn-up`, `q4-down`, `q6-v`, `q6-down`, `q6-head` and `q4-swiglu`. The full run benchmarks three variants for each shape. It computes a full scalar reference for the 128,000-row head before timing and may use several hundred MB of RAM.

| Variant | Kernel(s) | Weight layout | Lanes per output row | Rows per wave |
|---|---|---|---:|---:|
| `native4` | All | Original GGUF block order | 8 | 4 |
| `packed4` | All | Four-row tiled planes | 8 | 4 |
| `decoded4` | Q4_K and fused gate/up | Tiled planes with byte-decoded scales and minima | 8 | 4 |
| `packed2` | Q6_K | Same packed allocation as packed4 | 16 | 2 |

Weights are synthetically generated from a fixed seed. Timing uses a monotonic host clock around each launch and synchronization, including the host round trip. The empty launch is printed separately. Reported GB/s uses native weight bytes per operation and counts both tensors for the fused variant. Layout GB/s uses the physical packed size. Small tensors rotate among independent device copies totaling at least 8 MiB by default. `--warm` repeats one copy to expose cache effects. No file I/O, allocation, transfer, CPU reference, or repack time is included in the timing window.

Each variant is checked against a scalar CPU result based on the native GGUF bytes before timing. `max abs FP32` uses the original input. `max abs FP16` uses the same input rounding as the device kernel. Non-finite outputs, missed stores or excess error relative to the FP16 reference make the run exit with a nonzero status. The CPU repack time is reported separately.

## Measured on the 840M (2026-12-26, two runs of `--iters 30`, async launch mode 4)

Every variant matched the CPU reference in both runs (0 bad rows). Raw output: `results-840m.txt`. Median us, best of
the two runs; `kqmv` is the best variant of `../kqmv.hip`, a single best-of time from the same evening.

| shape (k, rows) | native4 | packed4 | third variant | kqmv |
|---|---:|---:|---:|---:|
| q4 2048, 512 | 21 | 22 | decoded4 19 | 19 |
| q4 2048, 2048 | 62 | 60 | decoded4 63 | 54 |
| q4 2048, 6144 | 160 | 160 | decoded4 163 | 153 |
| q4 2048, 7680 | 194 | 194 | decoded4 195 | 227 |
| q4 7680, 2048 | 221 | 217 | decoded4 217 | 226 |
| q6 2048, 512 | 20 | 22 | packed2 20 | 29 |
| q6 7680, 2048 | 198.5 | 178 | packed2 233 | 231 |
| q6 2048, 128000 (head) | 2749.5 | 2795 | packed2 3784.5 | 4213 |
| fused gate/up/SwiGLU 2048, 7680 | 311 | 255 | decoded4 283.5 | 454 (two launches, no SwiGLU) |

Weighted by the LFM3 tensor inventory, the projections alone cost 25.1 ms/token with kqmv, 20.1 ms with native4 plus the
fused gate/up, and 18.0 ms picking the best layout per shape. Those are sums of per-kernel times, not a decode run.
Medians moved by up to ~30% between the runs for some native4 rows. The activation is rounded to FP16; the effect on
real logits has not been checked.

## Host and device code checks

The linked binary can execute the format/self-test without a GPU. The second command compiles just that check on a host with a recent GCC or Clang supporting `_Float16`.

```sh
./draft/matvec-bench --host-check
c++ -std=c++17 -O3 -DMATVEC_HOST_ONLY -x c++ draft/bench.hip -o draft/matvec-host-check
./draft/matvec-host-check
```

To inspect instruction width, wave mode, waits, VGPRs and LDS size, compile each kernel to gfx1153 device assembly.

```sh
for kernel in q4 q6 q4_gate; do
  clang++ -std=c++17 -x hip --offload-arch=gfx1153 -O3 --rocm-path=/opt/hip \
    --cuda-device-only -S -Rpass-analysis=kernel-resource-usage \
    "draft/${kernel}.hip" -o "draft/${kernel}-gfx1153.s"
done
```

To reproduce the prototype comparison in the report, use the same command on `kqmv-prototype.hip`. Count the loop in `mv_q4k<32,4>` or `mv_q6k<32,2>` from the K-loop label through the branch back, counting each VOPD pair as one encoded instruction.

## Integrate

Use the wrappers in `matvec.h`. Allocate weights and activations at 16-byte-aligned addresses. Both single-projection wrappers accept `k=2048` or `k=7680`. The fused wrapper accepts k=2048 with separate gate and up matrices and computes `SiLU(gate × x) * (up × x)` elementwise. All shapes accept a positive row count. The packed addressing supports padding the final tile when the row count is not divisible by four. Keep buffers live through stream completion and keep outputs separate from inputs and weights. The activation values must be finite and representable in range as FP16. The native Q6_K variant uses vector loads on two-byte-aligned GGUF blocks and requires unaligned global access support from the runtime. Packed Q6_K uses naturally aligned planes.

`formats.h` provides `repack_q4` and `repack_q6`. Pass the row count and `k/256`, and use `packed_bytes` with the corresponding bytes-per-block constant for the packed size. Compact Q4_K uses a 128-B payload and a 16-B header. Pass `true` as the last argument to `repack_q4` for `decoded4`. It uses a 128-B payload, 16 B of decoded group metadata and 4 B of superblock factors, in three planes. Packed Q6_K uses four planes (128-B interleaved low, 64-B high, 16-B scales and 2-B delta). Each plane uses the index `(row/4 * blocks + kblock)*4 + row%4`. All layouts preserve the original weights. Dispatch with the variant matching the buffer layout. An existing GGUF consumer such as embedding lookup needs the native layout, or a packed-aware accessor using these offsets.
