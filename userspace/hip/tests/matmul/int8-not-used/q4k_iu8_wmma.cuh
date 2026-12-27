#pragma once

// Include after the helper definitions in bench-mm_few_v2.hip.
// Compile the device code for gfx1153 in wave32 mode.
namespace {
constexpr int narrow_k = 2048;
constexpr int narrow_q8_group = 32;
constexpr int narrow_groups = narrow_k / narrow_q8_group;
using NarrowI4 = int32_t __attribute__((ext_vector_type(4)));
using NarrowI8 = int32_t __attribute__((ext_vector_type(8)));
using NarrowF2 = float __attribute__((ext_vector_type(2)));

struct alignas(16) NarrowFragment {
    uint32_t words[4];
};

template<int Cols>
struct NarrowQ8 {
    struct alignas(16) ColumnMeta {
        NarrowF2 ds[(Cols + 1) / 2];
    };

    NarrowFragment q[narrow_groups][2][Cols];
    ColumnMeta meta[narrow_groups][2];
};

// One eight-lane subgroup quantizes 32 consecutive samples of one column.
// The two 16-byte fragments of each token group are laid out for WMMA loads.
template<int Cols>
__global__ __launch_bounds__(threads) void narrow_q8_prepare(
        const float *__restrict__ x, NarrowQ8<Cols> *__restrict__ q8) {
#ifdef __HIP_DEVICE_COMPILE__
    const int t = int(blockIdx.x) * threads + int(threadIdx.x);
    const int tile = t / 8;
    const int lane = t % 8;
    if (tile >= narrow_groups * Cols) {
        return;
    }
    const int g = tile / Cols;
    const int c = tile % Cols;
    const F4 v = read<F4, 16>(x + c * narrow_k + g * narrow_q8_group + lane * 4);

    float amax = 0.0f;
    #pragma unroll
    for (int j = 0; j < 4; ++j) {
        amax = __builtin_fmaxf(amax, __builtin_fabsf(v[j]));
    }
    #pragma unroll
    for (int step = 4; step > 0; step /= 2) {
        amax = __builtin_fmaxf(amax, __shfl_xor(amax, step));
    }

    // Share one reciprocal across the four values in this lane. Raising the
    // scale floor for subnormal groups keeps the reciprocal finite.
    const float den = __builtin_fmaxf(amax, 0x1.0p-126f);
    const float inv = 1.0f / den;
    const float scale = amax > 0.0f ? den * (1.0f / 127.0f) : 0.0f;
    uint32_t packed = 0;
    int sum = 0;
    #pragma unroll
    for (int j = 0; j < 4; ++j) {
        const int q = int(__builtin_rintf((v[j] * inv) * 127.0f));
        packed |= uint32_t(uint8_t(q)) << (8 * j);
        sum += q;
    }
    q8->q[g][lane / 4][c].words[lane % 4] = packed;

    #pragma unroll
    for (int step = 4; step > 0; step /= 2) {
        sum += __shfl_xor(sum, step);
    }
    if (lane == 0) {
        q8->meta[g][c % 2].ds[c / 2] = {scale, scale * float(sum)};
        if constexpr (Cols % 2 != 0) {
            if (c == Cols - 1) {
                q8->meta[g][1].ds[c / 2] = {0.0f, 0.0f};
            }
        }
    }
#endif
}

template<bool High>
__device__ __forceinline__ NarrowI4 narrow_nibbles(U4 packed) {
    constexpr uint32_t mask = 0x0f0f0f0fu;
    #pragma unroll
    for (int i = 0; i < 4; ++i) {
        packed[i] = (packed[i] >> (High ? 4 : 0)) & mask;
    }
    return __builtin_bit_cast(NarrowI4, packed);
}

struct NarrowFactors {
    uint64_t scale;
    uint64_t minimum;
    float d;
    float minus_dmin;
};

__device__ __forceinline__ NarrowFactors narrow_factors(U4 h) {
    // Expand the eight 6-bit factors into byte slots in group order.
    const uint32_t scale_hi = ((h[1] >> 2) & 0x30303030u) | (h[3] & 0x0f0f0f0fu);
    const uint32_t min_hi = ((h[2] >> 2) & 0x30303030u) | ((h[3] >> 4) & 0x0f0f0f0fu);
    return {
        (uint64_t(scale_hi) << 32) | (h[1] & 0x3f3f3f3fu),
        (uint64_t(min_hi) << 32) | (h[2] & 0x3f3f3f3fu),
        fp16_bits(uint16_t(h[0])),
        -fp16_bits(uint16_t(h[0] >> 16))
    };
}

#ifdef __HIP_DEVICE_COMPILE__
template<int Cols, int Tiles, bool High>
__device__ __forceinline__ void narrow_q4k_group(
        const NarrowQ8<Cols> *q8, int g, int a_col, int parity,
        const U4 (&p0)[Tiles], const U4 (&p1)[Tiles], const NarrowFactors (&factors)[Tiles],
        float (&out)[Tiles][(Cols + 1) / 2]) {
    constexpr int outputs = (Cols + 1) / 2;
    const NarrowI4 a0 = read<NarrowI4, 16>(&q8->q[g][0][a_col]);
    const NarrowI4 a1 = read<NarrowI4, 16>(&q8->q[g][1][a_col]);

    NarrowF2 ds[outputs];
    const auto &meta = q8->meta[g][parity];
    // Each lane's output columns have the same parity. Pack two scale/sum
    // pairs per aligned b128 load, plus a b64 tail when needed.
    #pragma unroll
    for (int i = 0; i < outputs / 2; ++i) {
        const F4 p = read<F4, 16>(&meta.ds[2 * i]);
        ds[2 * i] = {p[0], p[1]};
        ds[2 * i + 1] = {p[2], p[3]};
    }
    if constexpr (outputs % 2 != 0) {
        ds[outputs - 1] = meta.ds[outputs - 1];
    }

    // Use independent accumulator chains across weight row tiles. The first
    // operand is signed Q8 activations. The second is unsigned Q4 nibbles.
    NarrowI8 dot[Tiles];
    #pragma unroll
    for (int i = 0; i < Tiles; ++i) {
        dot[i] = __builtin_amdgcn_wmma_i32_16x16x16_iu8_w32(
            true, a0, false, narrow_nibbles<High>(p0[i]), NarrowI8{}, false);
    }
    #pragma unroll
    for (int i = 0; i < Tiles; ++i) {
        dot[i] = __builtin_amdgcn_wmma_i32_16x16x16_iu8_w32(
            true, a1, false, narrow_nibbles<High>(p1[i]), dot[i], false);
    }

    #pragma unroll
    for (int i = 0; i < Tiles; ++i) {
        constexpr int shift = High ? 8 : 0;
        const float s = factors[i].d * float(uint8_t(factors[i].scale >> shift));
        const float m = factors[i].minus_dmin * float(uint8_t(factors[i].minimum >> shift));
        #pragma unroll
        for (int j = 0; j < outputs; ++j) {
            // Dequantize the integer dot and apply the affine Q4 minimum.
            const float v = __builtin_fmaf(s, float(dot[i][j]) * ds[j][0], out[i][j]);
            out[i][j] = __builtin_fmaf(m, ds[j][1], v);
        }
    }
}

#endif

// Plain Q4_K with the bench's native or packed4 layout. Output y is column-major.
template<int Cols, int Tiles = 2, bool Packed = true>
__global__ __launch_bounds__(threads) void narrow_q4k_iu8(
        const uint8_t *__restrict__ w, const NarrowQ8<Cols> *__restrict__ q8,
        float *__restrict__ y, int rows) {
    static_assert(2 <= Cols && Cols <= 16);
    static_assert(Tiles == 1 || Tiles == 2);
    static_assert(threads % 32 == 0);
#ifdef __HIP_DEVICE_COMPILE__
    constexpr int blocks = narrow_k / block_k;
    constexpr int outputs = (Cols + 1) / 2;
    constexpr int rows_per_group = threads / 32 * 16 * Tiles;
    const int t = threadIdx.x;
    const int lane = t % 32;
    const int line = lane % 16;
    const int parity = lane / 16;
    const int first = int(blockIdx.x) * rows_per_group + (t / 32) * 16 * Tiles;
    if (first >= rows) {
        return;
    }
    // Replicate lanes 0-15 in lanes 16-31 for both WMMA inputs. Extra
    // activation rows can repeat inputs because their outputs are discarded.
    const int a_col = line % Cols;
    const size_t count = padded_blocks(rows, blocks);
    // Clamp tail load addresses to a real weight row. Its extra WMMA
    // results are discarded, keeping the K loop uniform across the wave.
    size_t start[Tiles];
    #pragma unroll
    for (int i = 0; i < Tiles; ++i) {
        const int row = first + 16 * i + line;
        start[i] = block_index(Packed, row < rows ? row : rows - 1, 0, blocks);
    }
    float out[Tiles][outputs]{};

    #pragma unroll 1
    for (int b = 0; b < blocks; ++b) {
        const uint8_t *payload[Tiles];
        NarrowFactors factors[Tiles];
        #pragma unroll
        for (int i = 0; i < Tiles; ++i) {
            const size_t index = start[i] + (Packed ? tile_rows : 1) * b;
            const uint8_t *header;
            if constexpr (Packed) {
                payload[i] = w + 128 * index;
                header = w + 128 * count + 16 * index;
            } else {
                header = w + q4_bytes * index;
                payload[i] = header + q4_qs;
            }
            factors[i] = narrow_factors(read<U4, 16>(header));
        }

        #pragma unroll 1
        for (int pair = 0; pair < 4; ++pair) {
            U4 p0[Tiles], p1[Tiles];
            #pragma unroll
            for (int i = 0; i < Tiles; ++i) {
                p0[i] = read<U4, 16>(payload[i] + 32 * pair);
                p1[i] = read<U4, 16>(payload[i] + 32 * pair + 16);
            }
            const int g = 8 * b + 2 * pair;
            narrow_q4k_group<Cols, Tiles, false>(q8, g, a_col, parity, p0, p1, factors, out);
            narrow_q4k_group<Cols, Tiles, true>(q8, g + 1, a_col, parity, p0, p1, factors, out);

            #pragma unroll
            for (int i = 0; i < Tiles; ++i) {
                factors[i].scale >>= 16;
                factors[i].minimum >>= 16;
            }
        }
    }

    #pragma unroll
    for (int i = 0; i < Tiles; ++i) {
        const int row = first + 16 * i + line;
        if (row < rows) {
            #pragma unroll
            for (int j = 0; j < outputs; ++j) {
                const int c = 2 * j + parity;
                if (c < Cols) {
                    y[size_t(c) * rows + row] = out[i][j];
                }
            }
        }
    }
#endif
}
}
