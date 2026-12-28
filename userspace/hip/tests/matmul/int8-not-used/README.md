# Q4_K by Q8 wave32 WMMA

`q4k_iu8_wmma.cuh` contains the K=2048 product and a small activation
preparation kernel. It uses the types, constants, read helpers, and
native/packed4 row indexing from the supplied `bench-mm_few_v2.hip`.
The product specializes on 2–16 columns, one or two row tiles per
wave, and the weight layout. It consumes positive row counts and
writes `y[column * rows + row]` as F32.

## Build and run on gfx1153

From the workspace root, using the target's ROCm compiler and runtime:

```sh
hipcc -O3 -std=c++17 --offload-arch=gfx1153 draft/bench-q4k-iu8.hip -o /tmp/bench-q4k-iu8
/tmp/bench-q4k-iu8 --check
/tmp/bench-q4k-iu8
```

The wrapper includes the existing bench for its helpers and baseline.
The correctness run checks 2, 3, 4, 8 and 16 columns, row tails, both
weight layouts, and signed, zero and nonzero-sum activation groups.
It verifies the actual prepared Q8 bytes/scales and compares the
kernel to a scalar Q4_K × dequantized-Q8 reference. It prints the
activation-quantization difference against unquantized F32 separately.
The timing run reports best synchronized wall-clock time for Q8
preparation, product, and the two launches together. For at most
eight columns it also times the supplied `mm_few` with the same
weights. Allocation, weight repack, transfers and reference code
run outside timing. Repeat at the same GPU clock floor as the brief.

## Use in the existing benchmark

Include the header after the benchmark's anonymous namespace
containing the helper definitions and before the host launch
functions. For a K=2048 plain Q4_K case, pick a compile-time column
count from the bench. Here is the C=8 / two-row-tiles-per-wave example
with the bench's packed4 bytes:

```cpp
constexpr int cols = 8;
constexpr int tiles = 2;
constexpr int quant_grid = (narrow_groups * cols * 8 + threads - 1) / threads;
constexpr int rows_per_group = threads / 32 * 16 * tiles;

// Allocate q8 before timing.
NarrowQ8<cols> *q8;
ck(hipMalloc(reinterpret_cast<void **>(&q8), sizeof(*q8)));
narrow_q8_prepare<cols><<<quant_grid, threads, 0, stream>>>(x, q8);
narrow_q4k_iu8<cols, tiles, true>
    <<<(rows + rows_per_group - 1) / rows_per_group, threads, 0, stream>>>(
        packed4_weights, q8, y, rows);
```

Use `Packed=false` for native row-major GGUF bytes. Weight storage and
F32 input must be at least 16-byte aligned, as with `hipMalloc`. Input
`x` has shape `[cols][2048]`, with each column contiguous. The two
launches must be stream-ordered. Reuse the prepared buffer for products
that share an unchanged activation and column count. Compare
product-only timing with a preprepared buffer and combined timing
with preparation in the timed interval.

AMD Clang 24 compiled the complete wrapper to a host object with a
gfx1153 HIP code object. The GPU run requires the target machine.
