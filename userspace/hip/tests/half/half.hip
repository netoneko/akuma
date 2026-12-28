#include <hip/hip_runtime.h>
#include <type_traits>
#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstdint>
#include <cstddef>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <random>
#include <vector>
#if defined(__gfx1153__)
#define MV_HAVE_FDOT2
#endif
#ifndef __CLK_LOCAL_MEM_FENCE
#define __CLK_LOCAL_MEM_FENCE 1
#endif
namespace {

constexpr int block_k = 256;
constexpr int tile_rows = 4;
constexpr int wave_size = 32;
constexpr int threads = 128;

// Native GGUF byte offsets. All multi-byte fields are little-endian.
constexpr int q4_bytes = 144;
constexpr int q4_qs = 16;
constexpr int q6_bytes = 210;
constexpr int q6_qh = 128;
constexpr int q6_scales = 192;
constexpr int q6_d = 208;

using H2 = _Float16 __attribute__((ext_vector_type(2)));
using F4 = float __attribute__((ext_vector_type(4)));
using U2 = uint32_t __attribute__((ext_vector_type(2)));
using U4 = uint32_t __attribute__((ext_vector_type(4)));

template<class T, int Alignment = 1>
__device__ __forceinline__ T read(const void *src) {
    T value;
    __builtin_memcpy(&value, __builtin_assume_aligned(src, Alignment), sizeof(value));
    return value;
}

__device__ __forceinline__ float fp16_bits(uint16_t bits) {
    return float(__builtin_bit_cast(_Float16, bits));
}

// IEEE binary16 encodes consecutive integers beginning at 1024 in consecutive
// bit patterns. A packed half add removes the bias exactly before the dot.
template<int Offset, int First>
__device__ __forceinline__ H2 unpack_pair(uint32_t four_bytes) {
#ifdef MV_HAVE_FDOT2
    constexpr uint32_t select = 0x04000400u | ((First + 1) << 16) | First;
    const uint32_t bits = __builtin_amdgcn_perm(0x64u, four_bytes, select);
#else
    const uint32_t two_bytes = four_bytes >> (8 * First);
    const uint32_t bits = 0x64006400u | ((two_bytes & 0xff00u) << 8) | (two_bytes & 0xffu);
#endif
    const H2 bias = { _Float16(-1024 - Offset), _Float16(-1024 - Offset) };
    return __builtin_bit_cast(H2, bits) + bias;
}

__device__ __forceinline__ float dot_pair(H2 q, H2 x, float acc) {
#ifdef MV_HAVE_FDOT2
    return __builtin_amdgcn_fdot2(q, x, acc, false);
#else
    return acc + float(q[0]) * float(x[0]) + float(q[1]) * float(x[1]);
#endif
}

template<int Offset>
__device__ __forceinline__ float dot_word(uint32_t four_bytes, const H2 *x, float sum) {
    sum = dot_pair(unpack_pair<Offset, 0>(four_bytes), x[0], sum);
    return dot_pair(unpack_pair<Offset, 2>(four_bytes), x[1], sum);
}

// The barrier only orders LDS. __syncthreads() also fences global memory, which on WGP-mode gfx11 is a
// buffer_gl0_inv: every workgroup would throw away the L0 its neighbours just filled with the same activation.
__device__ __forceinline__ void lds_barrier() {
    __barrier(__CLK_LOCAL_MEM_FENCE);
}

// How many of the activation's loads to have in flight at once: a divisor of their number, at most 5. One at a
// time, a K = 7680 group waited out 15 round trips to memory before its first weight.
constexpr int stage_loads(int total) {
    int n = 5;
    while (total % n) {
        --n;
    }
    return n;
}

// Where q4_stream_matvec keeps pair j of the activation, within its block of 128. Eight lanes read four pairs each at a time,
// 16 or 32 pairs apart in natural order, which puts them on a quarter of the LDS banks. Here they are consecutive.
static __host__ __device__ constexpr int bank_order(int j) {
    return (j & ~0x7c) | ((j & 0x60) >> 2) | ((j & 8) >> 1) | ((j & 4) << 3) | ((j & 16) << 2);
}

static __host__ __device__ constexpr int natural_order(int j) {
    return j;
}

// The activation as FP16 pairs in LDS, pair j of each block at Order(j), and the sums of each 32 weights
template<int K, bool GroupSums, int (*Order)(int) = natural_order>
__device__ __forceinline__ void stage_x(const float *x, H2 *pairs, float *sums) {
    static_assert(K % (4 * threads) == 0);
    constexpr int loads = stage_loads(K / (4 * threads));
    #pragma unroll 1
    for (int base = 0; base < K / 4; base += loads * threads) {
        F4 fs[loads];
        #pragma unroll
        for (int i = 0; i < loads; ++i) {
            fs[i] = read<F4, 16>(x + 4 * (base + i * threads + int(threadIdx.x)));
        }
        #pragma unroll
        for (int i = 0; i < loads; ++i) {
            const int j = base + i * threads + int(threadIdx.x);
            const F4 f = fs[i];
            const H2 a = { _Float16(f[0]), _Float16(f[1]) };
            const H2 b = { _Float16(f[2]), _Float16(f[3]) };
            const int p = Order(2 * j);
            pairs[p] = a;
            pairs[p + 1] = b;
            if constexpr (GroupSums) {
                float sum = (float(a[0]) + float(a[1])) + (float(b[0]) + float(b[1]));
                sum += __shfl_xor(sum, 1);
                sum += __shfl_xor(sum, 2);
                sum += __shfl_xor(sum, 4);
                if (j % 8 == 0) {
                    sums[j / 8] = sum;
                }
            }
        }
    }
    lds_barrier();
}

template<int Lanes>
__device__ __forceinline__ float reduce_row(float sum) {
    #pragma unroll
    for (int step = Lanes / 2; step >= 1; step /= 2) {
        sum += __shfl_xor(sum, step);
    }
    return sum;
}

template<int Lanes>
inline int grid_size(int rows) {
    constexpr int rows_per_group = threads / Lanes;
    return (rows - 1) / rows_per_group + 1;
}

constexpr int q4_lanes = 8;

struct Q4Slice {
    U4 nibble_words;
    U4 header;
};

__device__ __forceinline__ Q4Slice load_q4(const uint8_t *weights, int row, int block, int blocks, int lane) {
    const uint8_t *header = weights + q4_bytes * (size_t(row) * blocks + block);
    return {read<U4, 16>(header + q4_qs + lane * 16), read<U4, 16>(header)};
}

__device__ __forceinline__ float sum_q4(const Q4Slice &tile, const H2 *x,
                                       const float *sums, int lane, float acc) {
    const int group = 2 * (lane / 2);
    const int pos = 16 * (lane % 2);
    const H2 *xlo = x + (32 * group + pos) / 2;
    const H2 *xhi = xlo + 16;
    float lo = 0;
    float hi = 0;
    #pragma unroll
    for (int i = 0; i < 4; ++i) {
        const uint32_t q = tile.nibble_words[i];
        lo = dot_word<0>(q & 0x0f0f0f0fu, xlo + 2 * i, lo);
        hi = dot_word<0>((q >> 4) & 0x0f0f0f0fu, xhi + 2 * i, hi);
    }
    const uint32_t dm = tile.header[0];
    const int shift = 8 * (group & 2);
    const uint32_t first_scale = tile.header[1] >> shift;
    const uint32_t first_min = tile.header[2] >> shift;
    const uint32_t last = tile.header[3] >> shift;
    const uint32_t upper = 0u - uint32_t(group >> 2);
    const uint32_t low_mask = ~upper & 0x3f3fu;
    const uint32_t high_mask = upper & 0xc0c0u;
    const uint32_t nibble_mask = upper & 0x0f0fu;
    const uint32_t scale = (first_scale & low_mask) | ((first_scale & high_mask) >> 2) | (last & nibble_mask);
    const uint32_t min = (first_min & low_mask) | ((first_min & high_mask) >> 2) | ((last >> 4) & nibble_mask);
    // Each of the two lanes per group pair applies half the correction.
    const float min_term = float(uint8_t(min)) * sums[group]
                         + float(uint8_t(min >> 8)) * sums[group + 1];
    const float quant_term = float(uint8_t(scale)) * lo + float(uint8_t(scale >> 8)) * hi;
    const float correction = -0.5f * fp16_bits(uint16_t(dm >> 16));
    return __builtin_fmaf(fp16_bits(uint16_t(dm)), quant_term,
                          __builtin_fmaf(correction, min_term, acc));
}

// The Q4_K kernels for native blocks, for when there is no packed copy: q4_matvec_pair and q4_gate_up. Two output rows per lane group
// share each read of the activation here.
template<int K>
__global__ __launch_bounds__(threads) void q4_matvec_pair(const uint8_t *__restrict__ weights,
                                                          int rows, const float *__restrict__ x,
                                                          float *__restrict__ y) {
#ifdef MV_HAVE_FDOT2
    constexpr int blocks = K / block_k;
    constexpr int half = threads / q4_lanes;
    __shared__ H2 pairs[K / 2];
    __shared__ float sums[K / 32];
    stage_x<K, true>(x, pairs, sums);

    const int row0 = int(blockIdx.x) * 2 * half + int(threadIdx.x) / q4_lanes;
    const int row1 = row0 + half;
    const int lane = int(threadIdx.x) % q4_lanes;
    if (row0 >= rows) {
        return;
    }
    // A short last tile reads its own row twice rather than past the matrix.
    const int src1 = row1 < rows ? row1 : row0;
    float acc0 = 0;
    float acc1 = 0;
    #pragma unroll 1
    for (int b = 0; b < blocks; ++b) {
        const auto w0 = load_q4(weights, row0, b, blocks, lane);
        const auto w1 = load_q4(weights, src1, b, blocks, lane);
        acc0 = sum_q4(w0, pairs + 128 * b, sums + 8 * b, lane, acc0);
        acc1 = sum_q4(w1, pairs + 128 * b, sums + 8 * b, lane, acc1);
    }
    acc0 = reduce_row<q4_lanes>(acc0);
    acc1 = reduce_row<q4_lanes>(acc1);
    if (lane == 0) {
        y[row0] = acc0;
        if (row1 < rows) {
            y[row1] = acc1;
        }
    }
#endif // MV_HAVE_FDOT2
}

// Three output rows per lane group share each read of the activation, which is half of this kernel's time without the memory
// reads. Two or five rows are slower than one.
constexpr int gate_up_rows = 3;

template<int k>
__global__ __launch_bounds__(threads) void q4_gate_up(const uint8_t *__restrict__ gate,
                                                     const uint8_t *__restrict__ up,
                                                     int rows, const float *__restrict__ x,
                                                     float *__restrict__ y) {
#ifdef MV_HAVE_FDOT2
    constexpr int R = gate_up_rows;
    constexpr int blocks = k / block_k;
    constexpr int part = threads / q4_lanes;
    __shared__ H2 pairs[k / 2];
    __shared__ float sums[k / 32];
    stage_x<k, true>(x, pairs, sums);

    const int row = int(blockIdx.x) * R * part + int(threadIdx.x) / q4_lanes;
    const int lane = int(threadIdx.x) % q4_lanes;
    if (row >= rows) {
        return;
    }
    float gate_sum[R] = {};
    float up_sum[R] = {};
    #pragma unroll 1
    for (int b = 0; b < blocks; ++b) {
        Q4Slice g[R];
        Q4Slice u[R];
        #pragma unroll
        for (int r = 0; r < R; ++r) {
            // A short last tile reads its first row again rather than past the matrix.
            const int src = row + r * part < rows ? row + r * part : row;
            u[r] = load_q4(up,   src, b, blocks, lane);
            g[r] = load_q4(gate, src, b, blocks, lane);
        }
        #pragma unroll
        for (int r = 0; r < R; ++r) {
            up_sum[r]   = sum_q4(u[r], pairs + 128 * b, sums + 8 * b, lane, up_sum[r]);
            gate_sum[r] = sum_q4(g[r], pairs + 128 * b, sums + 8 * b, lane, gate_sum[r]);
        }
    }
    #pragma unroll
    for (int r = 0; r < R; ++r) {
        const float g = reduce_row<q4_lanes>(gate_sum[r]);
        const float u = reduce_row<q4_lanes>(up_sum[r]);
        if (lane == 0 && row + r * part < rows) {
            y[row + r * part] = g / (1.0f + __builtin_expf(-g)) * u;
        }
    }
#endif // MV_HAVE_FDOT2
}

// The layout of the packed Q4_K copies: everything a wave reads is one run of memory. For each block of K come two tiles of four
// rows, 4 x 128 bytes of nibbles and then their 4 x 16 bytes of headers. The tiles are two of one matrix, or one of up and the same
// of gate. Reading alone, the weights of a gate/up pair arrive at 113 GB/s this way and at 70-90 from three or one row per lane
// group of separately tiled matrices (Radeon 840M).
constexpr int stream_tile  = tile_rows * q4_bytes;
constexpr int stream_tiles = 2;

static __host__ __device__ constexpr int stream_rows(bool gated) {
    return gated ? tile_rows : stream_tiles * tile_rows; // per wave
}

static inline int64_t stream_waves(int rows, bool gated) {
    return (int64_t(rows) + stream_rows(gated) - 1) / stream_rows(gated);
}

// Nibbles are stored so that a shift and a mask make an operand of the dot: weights 0 2 4 .. of a word in its low half and 1 3 5 ..
// in its high half, first the two pairs of the lower group, then those of the upper.
__device__ __forceinline__ uint32_t pair_planar(uint32_t q) {
    return (q & 0xf000000fu)
         | ((q >> 12) & 0x000000f0u) | ((q <<  4) & 0x00000f00u)
         | ((q >>  8) & 0x0000f000u) | ((q <<  8) & 0x000f0000u)
         | ((q >>  4) & 0x00f00000u) | ((q << 12) & 0x0f000000u);
}

// Two weights as FP16 16 + q: the nibbles go right below an exponent of 4. The 16 is taken off once a group, with the sum of x.
constexpr float pair_bias = 16.0f;

template<int Slot>
__device__ __forceinline__ H2 biased_pair(uint32_t q) {
    constexpr int shift = 6 - 4 * Slot;
    if constexpr (shift >= 0) {
        q <<= shift;
    } else {
        q >>= -shift;
    }
    return __builtin_bit_cast(H2, (q & 0x03c003c0u) | 0x4c004c00u);
}

// Two 6-bit scales (x) and mins (y) in the low bytes: those of groups `group` and group + 1 of a Q4_K header
__device__ __forceinline__ uint2 q4_scale_min(U4 header, int group) {
    const int shift = 8 * (group & 2);
    const uint32_t first_scale = header[1] >> shift;
    const uint32_t first_min   = header[2] >> shift;
    const uint32_t last        = header[3] >> shift;
    const uint32_t upper       = 0u - uint32_t(group >> 2);
    const uint32_t low_mask    = ~upper & 0x3f3fu;
    const uint32_t high_mask   = upper & 0xc0c0u;
    const uint32_t nibble_mask = upper & 0x0f0fu;
    return {(first_scale & low_mask) | ((first_scale & high_mask) >> 2) | (last & nibble_mask),
            (first_min   & low_mask) | ((first_min   & high_mask) >> 2) | ((last >> 4) & nibble_mask)};
}

// sum_q4 on that layout, x being the block's activation in bank_order
__device__ __forceinline__ float sum_q4_stream(U4 nibble_words, U4 header, const H2 *x, const float *sums, int lane, float acc) {
    const int group = lane & 6;
    float lo = 0;
    float hi = 0;
    #pragma unroll
    for (int i = 0; i < 4; ++i) {
        const uint32_t q = nibble_words[i];
        const H2 *xlo = x + 4 * lane + 32 * (i / 2) + 2 * (i % 2);
        const H2 *xhi = xlo + 64;
        lo = dot_pair(biased_pair<0>(q), xlo[0], lo);
        hi = dot_pair(biased_pair<2>(q), xhi[0], hi);
        lo = dot_pair(biased_pair<1>(q), xlo[1], lo);
        hi = dot_pair(biased_pair<3>(q), xhi[1], hi);
    }
    const uint2    sm    = q4_scale_min(header, group);
    const uint32_t scale = sm.x;
    const uint32_t min   = sm.y;

    // Each of the two lanes per group pair applies half the corrections.
    lo = __builtin_fmaf(-0.5f * pair_bias, sums[group],     lo);
    hi = __builtin_fmaf(-0.5f * pair_bias, sums[group + 1], hi);
    const float min_term   = float(uint8_t(min)) * sums[group] + float(uint8_t(min >> 8)) * sums[group + 1];
    const float quant_term = float(uint8_t(scale)) * lo + float(uint8_t(scale >> 8)) * hi;
    const float correction = -0.5f * fp16_bits(uint16_t(header[0] >> 16));
    return __builtin_fmaf(fp16_bits(uint16_t(header[0])), quant_term, __builtin_fmaf(correction, min_term, acc));
}

// y = W x, or silu(G x) * (U x) with both matrices in the one stream
template<int K, bool Gated>
__global__ __launch_bounds__(threads) void q4_stream_matvec(const uint8_t *__restrict__ weights,
                                                            int rows, const float *__restrict__ x,
                                                            float *__restrict__ y) {
#ifdef MV_HAVE_FDOT2
    constexpr int blocks = K / block_k;
    __align__(16) __shared__ H2 pairs[K / 2];
    __shared__ float sums[K / 32];
    stage_x<K, true, bank_order>(x, pairs, sums);

    const int wave = int(blockIdx.x) * (threads / wave_size) + int(threadIdx.x) / wave_size;
    const int in   = int(threadIdx.x) % wave_size / q4_lanes;
    const int lane = int(threadIdx.x) % q4_lanes;
    const int row  = wave * stream_rows(Gated) + in;
    if (row >= rows) {
        return;
    }
    const uint8_t *stream = weights + size_t(wave) * blocks * stream_tiles * stream_tile;
    float acc[stream_tiles] = {};
    #pragma unroll 1
    for (int b = 0; b < blocks; ++b) {
        U4 nibbles[stream_tiles];
        U4 headers[stream_tiles];
        #pragma unroll
        for (int t = 0; t < stream_tiles; ++t) {
            const uint8_t *tile = stream + (b * stream_tiles + t) * stream_tile;
            nibbles[t] = read<U4, 16>(tile + 128 * in + 16 * lane);
            headers[t] = read<U4, 16>(tile + 128 * tile_rows + 16 * in);
        }
        #pragma unroll
        for (int t = 0; t < stream_tiles; ++t) {
            acc[t] = sum_q4_stream(nibbles[t], headers[t], pairs + 128 * b, sums + 8 * b, lane, acc[t]);
        }
    }
    const float sum0 = reduce_row<q4_lanes>(acc[0]);
    const float sum1 = reduce_row<q4_lanes>(acc[1]);
    if (lane == 0) {
        if constexpr (Gated) {
            y[row] = sum1 / (1.0f + __builtin_expf(-sum1)) * sum0;
        } else {
            y[row] = sum0;
            if (row + tile_rows < rows) {
                y[row + tile_rows] = sum1;
            }
        }
    }
#endif // MV_HAVE_FDOT2
}

// Native block order to that layout, one thread per block. gate is null for a single matrix. Rows past the end stay unwritten:
// their sums are computed and dropped.
__global__ void stream_blocks(const uint8_t *__restrict__ w, const uint8_t *__restrict__ gate, uint8_t *__restrict__ dst,
                              int rows, int blocks) {
    const size_t i     = size_t(blockIdx.x) * blockDim.x + threadIdx.x;
    const size_t tile  = i / tile_rows;
    const int    in    = i % tile_rows;
    const int    t     = tile % stream_tiles;
    const int    b     = tile / stream_tiles % blocks;
    const size_t wave  = tile / stream_tiles / blocks;
    const size_t row   = wave * stream_rows(gate != nullptr) + (gate ? 0 : t * tile_rows) + in;
    if (row >= size_t(rows)) {
        return;
    }
    const uint8_t *src = (gate && t ? gate : w) + (row * blocks + b) * q4_bytes;
    uint8_t *out = dst + tile * stream_tile;
    __builtin_memcpy(out + 128 * tile_rows + 16 * in, src, q4_qs);
    for (int j = 0; j < 32; ++j) {
        uint32_t q;
        __builtin_memcpy(&q, src + q4_qs + 4 * j, 4);
        q = pair_planar(q);
        __builtin_memcpy(out + 128 * in + 4 * j, &q, 4);
    }
}

template<int Lanes>
struct Q6Slice {
    using Words = std::conditional_t<Lanes == 8, U2, uint32_t>;
    Words ql0, ql1, qh;
    U2 scales;
    uint16_t d;
};

template<int Lanes>
__device__ __forceinline__ Q6Slice<Lanes> load_q6(const uint8_t *weights, int row, int block,
                                                 int blocks, int lane) {
    constexpr int bytes = 64 / Lanes;
    using Words = typename Q6Slice<Lanes>::Words;
    const int half = lane / (Lanes / 2);
    const int pos = (lane % (Lanes / 2)) * bytes;
    Q6Slice<Lanes> tile;

    const uint8_t *block_ptr = weights + q6_bytes * (size_t(row) * blocks + block);
    tile.ql0 = read<Words, 2>(block_ptr + 64 * half + pos);
    tile.ql1 = read<Words, 2>(block_ptr + 64 * half + pos + 32);
    tile.qh = read<Words, 2>(block_ptr + q6_qh + 32 * half + pos);
    tile.scales = read<U2, 2>(block_ptr + q6_scales + 8 * half);
    tile.d = read<uint16_t, 2>(block_ptr + q6_d);
    return tile;
}

template<int I>
__device__ __forceinline__ uint32_t word(uint32_t x) {
    static_assert(I == 0);
    return x;
}

template<int I>
__device__ __forceinline__ uint32_t word(U2 x) {
    return x[I];
}

template<int I, int Group, int Lanes>
__device__ __forceinline__ float q6_dot(const Q6Slice<Lanes> &tile, const H2 *x, float acc) {
    const uint32_t lo = word<I>(Group % 2 == 0 ? tile.ql0 : tile.ql1);
    const uint32_t hi = word<I>(tile.qh);
    const uint32_t u = ((lo >> (4 * (Group / 2))) & 0x0f0f0f0fu)
                     | (((hi >> (2 * Group)) & 0x03030303u) << 4);
    return dot_word<32>(u, x + 16 * Group + 2 * I, acc);
}

template<int Group, int Lanes>
__device__ __forceinline__ float q6_group(const Q6Slice<Lanes> &tile, const H2 *x, int pos) {
    const uint32_t scales = tile.scales[Group / 2];
    const int shift = 8 * (2 * (Group % 2) + pos / 16);
    const int signed_scale = static_cast<int8_t>(uint8_t(scales >> shift));
    float acc = q6_dot<0, Group>(tile, x, 0);
    if constexpr (Lanes == 8) {
        acc = q6_dot<1, Group>(tile, x, acc);
    }
    return float(signed_scale) * acc;
}

template<int Lanes>
__device__ __forceinline__ float sum_q6(const Q6Slice<Lanes> &tile, const H2 *x, int lane, float acc) {
    const int half = lane / (Lanes / 2);
    const int pos = (lane % (Lanes / 2)) * (64 / Lanes);
    x += 64 * half + pos / 2;
    const float dot01 = q6_group<0>(tile, x, pos) + q6_group<1>(tile, x, pos);
    const float dot23 = q6_group<2>(tile, x, pos) + q6_group<3>(tile, x, pos);
    return __builtin_fmaf(fp16_bits(tile.d), dot01 + dot23, acc);
}

template<int K, int Lanes>
__global__ __launch_bounds__(threads) void q6_matvec(const uint8_t *__restrict__ weights,
                                                     int rows, const float *__restrict__ x,
                                                     float *__restrict__ y) {
#ifdef MV_HAVE_FDOT2
    constexpr int blocks = K / block_k;
    __shared__ H2 pairs[K / 2];
    stage_x<K, false>(x, pairs, nullptr);

    const int row = int(blockIdx.x) * (threads / Lanes) + int(threadIdx.x) / Lanes;
    const int lane = int(threadIdx.x) % Lanes;
    if (row >= rows) {
        return;
    }
    float acc0 = 0;
    float acc1 = 0;
    #pragma unroll 1
    for (int b = 0; b < blocks; b += 2) {
        const auto w0 = load_q6<Lanes>(weights, row, b, blocks, lane);
        const auto w1 = load_q6<Lanes>(weights, row, b + 1, blocks, lane);
        acc0 = sum_q6(w0, pairs + 128 * b, lane, acc0);
        acc1 = sum_q6(w1, pairs + 128 * (b + 1), lane, acc1);
    }
    const float sum = reduce_row<Lanes>(acc0 + acc1);
    if (lane == 0) {
        y[row] = sum;
    }
#endif // MV_HAVE_FDOT2
}

// The packed Q6_K layout, again one run of memory per wave: eight rows, first the factors d of all their blocks, then for each block
// 1536 bytes of weights and 128 of scales.
constexpr int q6_stream_rows  = 8;
constexpr int q6_stream_block = q6_stream_rows * (192 + 16);

static __host__ __device__ constexpr size_t q6_stream_factors(int blocks) {
    return (size_t(blocks) * q6_stream_rows * 2 + 127) / 128 * 128;
}

static __host__ __device__ constexpr size_t q6_stream_bytes(int blocks) { // per wave
    return q6_stream_factors(blocks) + size_t(blocks) * q6_stream_block;
}

// Eight weights of two rows are three words. As FP16 64 + u (u = q + 32) a pair needs its six bits at 4 and at 20. Each word has two pairs, at
// 0 and 6 of its halves; the four bits left at 12 are the upper bits of pair 6 (word 0) and pair 7 (word 1), and the lower bits
// of both (word 2).
constexpr float q6_bias = 96.0f;

template<int Pair>
__device__ __forceinline__ H2 q6_pair(uint32_t w0, uint32_t w1, uint32_t w2) {
    uint32_t bits;
    if constexpr (Pair < 6) {
        const uint32_t w = Pair < 2 ? w0 : Pair < 4 ? w1 : w2;
        bits = (Pair % 2 ? w >> 2 : w << 4) & 0x03f003f0u;
    } else {
        bits = (((Pair == 6 ? w0 : w1) >> 6) & 0x03c003c0u) | ((w2 >> (Pair == 6 ? 8 : 10)) & 0x00300030u);
    }
    return __builtin_bit_cast(H2, bits | 0x54005400u);
}

// Batched mat-mul: weights and activations as FP16 in LDS, V_WMMA_F32_16X16X16_F16 between them.
//
// ggml's MMQ multiplies in int8 and has to convert, scale and offset every 32 weights, which costs as much as the
// matrix instructions. Here the scales go into the weights when a tile is unpacked, and nothing is left but WMMA. A
// tile is 256 rows x 64 columns x 64 of K: every tile reads all of its activations and weights again, and at 512
// columns the activations are most of the traffic, so tiles are tall and the activations FP16 from the start.
using H8  = _Float16 __attribute__((ext_vector_type(8)));
using H16 = _Float16 __attribute__((ext_vector_type(16)));
using F8  = float    __attribute__((ext_vector_type(8)));

constexpr int mm_rows    = 256;
constexpr int mm_cols    = 64;
constexpr int mm_k       = 64;
constexpr int mm_threads = 256;

// A side of the product in LDS: 16 lines (rows or columns) x 16 of K a WMMA operand, in two halves of 8. The 16
// lanes that read a half touch 256 consecutive bytes, so the LDS banks do not collide.
__device__ __forceinline__ int mm_slot(int line, int chunk, int half) {
    return ((line / 16) * (mm_k / 16) + chunk) * 32 + 16 * half + line % 16;
}

__device__ __forceinline__ H8 mm_scaled(uint32_t w0, uint32_t w1, H2 scale, H2 offset, bool q6) {
    const H2 v0 = q6 ? unpack_pair<32, 0>(w0) : unpack_pair<0, 0>(w0);
    const H2 v1 = q6 ? unpack_pair<32, 2>(w0) : unpack_pair<0, 2>(w0);
    const H2 v2 = q6 ? unpack_pair<32, 0>(w1) : unpack_pair<0, 0>(w1);
    const H2 v3 = q6 ? unpack_pair<32, 2>(w1) : unpack_pair<0, 2>(w1);
    const H2 r0 = v0 * scale + offset;
    const H2 r1 = v1 * scale + offset;
    const H2 r2 = v2 * scale + offset;
    const H2 r3 = v3 * scale + offset;
    return {r0[0], r0[1], r1[0], r1[1], r2[0], r2[1], r3[0], r3[1]};
}

// One superblock of one row, held by one thread for the four steps that unpack it. Loading a quarter at a time would
// fetch each of its lines, and the header, from memory again.
template<bool Q6>
struct MmRaw {
    U4       q[8];
    U4       hi[Q6 ? 4 : 1]; // Q6_K: the upper bits, Q4_K: the header
    U4       scales;
    uint16_t d;
};

template<bool Q6>
__device__ __forceinline__ void mm_load(const uint8_t *block, MmRaw<Q6> &raw) {
    constexpr int align = Q6 ? 2 : 16;
    #pragma unroll
    for (int c = 0; c < 8; ++c) {
        raw.q[c] = read<U4, align>(block + (Q6 ? 0 : q4_qs) + 16 * c);
    }
    if constexpr (Q6) {
        #pragma unroll
        for (int c = 0; c < 4; ++c) {
            raw.hi[c] = read<U4, 2>(block + q6_qh + 16 * c);
        }
        raw.scales = read<U4, 2>(block + q6_scales);
        raw.d      = read<uint16_t, 2>(block + q6_d);
    } else {
        raw.hi[0] = read<U4, 16>(block);
    }
}

template<int quarter>
__device__ __forceinline__ void mm_unpack(const MmRaw<false> &raw, int row, H8 *lds) {
    const U4    h    = raw.hi[0];
    const float d    = fp16_bits(uint16_t(h[0]));
    const float dmin = fp16_bits(uint16_t(h[0] >> 16));
    uint32_t sc = h[1] & 0x3f3f3f3fu;
    uint32_t mn = h[2] & 0x3f3f3f3fu;
    if (quarter / 2) {
        sc = ((h[1] >> 2) & 0x30303030u) | (h[3] & 0x0f0f0f0fu);
        mn = ((h[2] >> 2) & 0x30303030u) | ((h[3] >> 4) & 0x0f0f0f0fu);
    }
    sc >>= 16 * (quarter % 2);
    mn >>= 16 * (quarter % 2);
    #pragma unroll
    for (int g = 0; g < 2; ++g) {
        const _Float16 s = _Float16(d * float(uint8_t(sc >> (8 * g))));
        const _Float16 m = _Float16(-dmin * float(uint8_t(mn >> (8 * g))));
        #pragma unroll
        for (int c = 0; c < 2; ++c) {
            #pragma unroll
            for (int e = 0; e < 2; ++e) {
                lds[mm_slot(row, 2 * g + c, e)] = mm_scaled((raw.q[2 * quarter + c][2 * e] >> (4 * g)) & 0x0f0f0f0fu,
                    (raw.q[2 * quarter + c][2 * e + 1] >> (4 * g)) & 0x0f0f0f0fu, H2{s, s}, H2{m, m}, false);
            }
        }
    }
}

template<int quarter>
__device__ __forceinline__ void mm_unpack(const MmRaw<true> &raw, int row, H8 *lds) {
    constexpr int p = quarter % 2, half = quarter / 2;
    const float d = fp16_bits(raw.d);
    #pragma unroll
    for (int e = 0; e < 2; ++e) {
        const int g = 2 * p + e;
        #pragma unroll
        for (int c = 0; c < 2; ++c) {
            const _Float16 s = _Float16(d * float(static_cast<int8_t>(uint8_t(raw.scales[quarter] >> (8 * (2 * e + c))))));
            const auto join = [&](int i) {
                return ((raw.q[4 * half + 2 * e + c][i] >> (4 * p)) & 0x0f0f0f0fu) | (((raw.hi[2 * half + c][i] >> (2 * g)) & 0x03030303u) << 4);
            };
            #pragma unroll
            for (int o = 0; o < 2; ++o) {
                lds[mm_slot(row, 2 * e + c, o)] = mm_scaled(join(2 * o), join(2 * o + 1), H2{s, s}, H2{_Float16(0), _Float16(0)}, true);
            }
        }
    }
}

// v, or as much of it as is left of the column
__device__ __forceinline__ void mm_store(float *dst, F4 v, int left) {
    if (left >= 4) {
        __builtin_memcpy(dst, &v, sizeof(v));
        return;
    }
    #pragma unroll
    for (int e = 0; e < 3; ++e) {
        if (e < left) {
            dst[e] = v[e];
        }
    }
}

__global__ void mm_half(const float *__restrict__ x, H8 *__restrict__ xh, size_t n8) {
#ifdef MV_HAVE_FDOT2
    size_t i = size_t(blockIdx.x) * blockDim.x + threadIdx.x;
    #pragma unroll 1
    for (; i < n8; i += size_t(gridDim.x) * blockDim.x) {
        const F4 u = read<F4, 16>(x + 8 * i), v = read<F4, 16>(x + 8 * i + 4);
        xh[i] = {_Float16(u[0]), _Float16(u[1]), _Float16(u[2]), _Float16(u[3]),
                 _Float16(v[0]), _Float16(v[1]), _Float16(v[2]), _Float16(v[3])};
    }
#endif // MV_HAVE_FDOT2
}

// Gated: lines 0-127 of a tile are rows of the gate, 128-255 the same rows of `weights` (up), and y gets
// SiLU(gate x) * (up x). The two products are never written: at 512 columns they are 31 MB of an LFM3 FFN.
template<bool Q6, bool Gated>
__global__ __launch_bounds__(mm_threads) void mm_wmma(const uint8_t *__restrict__ weights, const uint8_t *__restrict__ gate,
                                                      const H8 *__restrict__ x, float *__restrict__ y, int k, int rows, int cols) {
#ifdef MV_HAVE_FDOT2
    __shared__ H8 a_lds[mm_rows * mm_k / 8];
    __shared__ H8 b_lds[mm_cols * mm_k / 8];

    const int t      = threadIdx.x;
    const int lane   = t % 32;
    constexpr int tile_rows_out = Gated ? mm_rows / 2 : mm_rows;
    const int row0   = int(blockIdx.x) * tile_rows_out;
    const int col0   = int(blockIdx.y) * mm_cols;
    const int row    = row0 + t % tile_rows_out;
    const int wrow0  = 32 * (t / 32); // in lines of the tile
    const uint8_t *w = Gated && t < mm_rows / 2 ? gate : weights;
    const int blocks = k / block_k;
    const int bytes  = Q6 ? q6_bytes : q4_bytes;

    H8        f[2];
    MmRaw<Q6> raw;
    // 128 consecutive bytes a column an instruction
    const int fcol = col0 + t / 8;
    const auto load_x = [&](int k0) {
        #pragma unroll
        for (int i = 0; i < 2; ++i) {
            if (fcol + 32 * i < cols) {
                f[i] = x[size_t(fcol + 32 * i) * (k / 8) + k0 / 8 + t % 8];
            }
        }
    };
    const auto load_w = [&](int k0) {
        if (row < rows) {
            mm_load(w + (size_t(row) * blocks + k0 / block_k) * bytes, raw);
        }
    };

    F8 acc[2][mm_cols / 16] = {};
    load_x(0);
    load_w(0);
    #pragma unroll 1
    for (int k0 = 0; k0 < k; k0 += mm_k) {
        if (row < rows) {
            switch ((k0 / mm_k) % 4) {
                case 0:  mm_unpack<0>(raw, t, a_lds); break;
                case 1:  mm_unpack<1>(raw, t, a_lds); break;
                case 2:  mm_unpack<2>(raw, t, a_lds); break;
                default: mm_unpack<3>(raw, t, a_lds); break;
            }
        }
        #pragma unroll
        for (int i = 0; i < 2; ++i) {
            if (fcol + 32 * i < cols) {
                b_lds[mm_slot(t / 8 + 32 * i, (t % 8) / 2, t % 2)] = f[i];
            }
        }
        // the next step's loads run under this step's matrix instructions
        if (k0 + mm_k < k) {
            load_x(k0 + mm_k);
            if ((k0 + mm_k) % block_k == 0) {
                load_w(k0 + mm_k);
            }
        }
        lds_barrier();

        if (row0 + wrow0 % tile_rows_out < rows) {
            #pragma unroll 1
            for (int c = 0; c < mm_k / 16; ++c) {
                H16 a[2];
                #pragma unroll
                for (int i = 0; i < 2; ++i) {
                    a[i].lo = a_lds[mm_slot(wrow0 + 16 * i + lane % 16, c, 0)];
                    a[i].hi = a_lds[mm_slot(wrow0 + 16 * i + lane % 16, c, 1)];
                }
                #pragma unroll
                for (int j = 0; j < mm_cols / 16; ++j) {
                    if (col0 + 16 * j >= cols) {
                        break;
                    }
                    H16 b;
                    b.lo = b_lds[mm_slot(16 * j + lane % 16, c, 0)];
                    b.hi = b_lds[mm_slot(16 * j + lane % 16, c, 1)];
                    #pragma unroll
                    for (int i = 0; i < 2; ++i) {
                        acc[i][j] = __builtin_amdgcn_wmma_f32_16x16x16_f16_w32(a[i], b, acc[i][j]);
                    }
                }
            }
        }
        lds_barrier();
    }

    // A lane holds every other row of one column. Written like that, each result is its own masked write to memory and
    // the write-back took as long as the product, so 16 columns at a time go through LDS and out as whole lines.
    float *out = reinterpret_cast<float *>(a_lds);
    static_assert(sizeof(a_lds) >= 16 * mm_rows * sizeof(float));
    // unrolled: a run-time index into acc would put all of it in private memory
    #pragma unroll
    for (int j = 0; j < mm_cols / 16; ++j) {
        if (col0 + 16 * j >= cols) {
            break;
        }
        #pragma unroll
        for (int i = 0; i < 2; ++i) {
            #pragma unroll
            for (int l = 0; l < 8; ++l) {
                out[(lane % 16) * mm_rows + wrow0 + 16 * i + 2 * l + lane / 16] = acc[i][j][l];
            }
        }
        lds_barrier();
        if constexpr (Gated) {
            #pragma unroll
            for (int i = 0; i < 2; ++i) {
                const int c = 8 * i + t / 32;
                const int r = 4 * (t % 32);
                if (col0 + 16 * j + c >= cols) {
                    continue;
                }
                const F4 g = *reinterpret_cast<const F4 *>(out + c * mm_rows + r);
                const F4 u = *reinterpret_cast<const F4 *>(out + c * mm_rows + mm_rows / 2 + r);
                F4 v;
                #pragma unroll
                for (int e = 0; e < 4; ++e) {
                    v[e] = g[e] / (1.0f + __builtin_expf(-g[e])) * u[e];
                }
                mm_store(y + size_t(col0 + 16 * j + c) * rows + row0 + r, v, rows - row0 - r);
            }
            lds_barrier();
            continue;
        }
        #pragma unroll
        for (int i = 0; i < 4; ++i) {
            // 1024 consecutive bytes a column an instruction
            const int c = 4 * i + t / 64;
            const int r = 4 * (t % 64);
            if (col0 + 16 * j + c >= cols) {
                continue;
            }
            const F4 v = *reinterpret_cast<const F4 *>(out + c * mm_rows + r);
            mm_store(y + size_t(col0 + 16 * j + c) * rows + row0 + r, v, rows - row0 - r);
        }
        lds_barrier();
    }
#endif // MV_HAVE_FDOT2
}

// A few columns at once, the pass that checks a short guess: the packed weights are read and decoded once and every column has its own
// dots. Two columns cost little more than one, four less than mm_wmma, which multiplies by sixteen whether they are there or not. At
// eight it is the other way round, 750 us to 490 for LFM3's gate/up pair. Activations come in FP16 and stay in LDS for 2048 of K at
// a time.
constexpr int cols_max     = 4;
constexpr int cols_threads = 256;
constexpr int cols_blocks  = 8; // of K in LDS

// By value: __builtin_bit_cast of a vector's element reads element 0 whatever the index (clang 23).
__device__ __forceinline__ H2 pair_bits(uint32_t bits) {
    return __builtin_bit_cast(H2, bits);
}

template<int N>
struct ColStage {
    static constexpr int pairs = cols_blocks * block_k / 2; // a column
    static constexpr int sums  = cols_blocks * block_k / 32;

    U4 next[N];

    // 4096 consecutive bytes a column an instruction
    __device__ __forceinline__ void load(const H8 *x, int k, int b0) {
        const int i = b0 * (block_k / 8) + int(threadIdx.x);
        if (i < k / 8) {
            #pragma unroll
            for (int c = 0; c < N; ++c) {
                next[c] = read<U4, 16>(x + size_t(c) * (k / 8) + i);
            }
        }
    }

    __device__ __forceinline__ void store(H2 *x_lds, float *sums_lds) const {
        const int t = threadIdx.x;
        #pragma unroll
        for (int c = 0; c < N; ++c) {
            *reinterpret_cast<U4 *>(x_lds + c * pairs + bank_order(4 * t)) = next[c];
            const H8 v = __builtin_bit_cast(H8, next[c]);
            float sum = ((float(v[0]) + float(v[1])) + (float(v[2]) + float(v[3]))) + ((float(v[4]) + float(v[5])) + (float(v[6]) + float(v[7])));
            sum += __shfl_xor(sum, 1);
            sum += __shfl_xor(sum, 2);
            if (t % 4 == 0) {
                sums_lds[c * sums + t / 4] = sum;
            }
        }
    }
};

template<int N, bool Gated>
__device__ __forceinline__ void cols_store(float (&acc)[stream_tiles][N], float *y, int row, int rows, int lane) {
    #pragma unroll
    for (int c = 0; c < N; ++c) {
        const float sum0 = reduce_row<8>(acc[0][c]);
        const float sum1 = reduce_row<8>(acc[1][c]);
        if (lane == 0) {
            float *out = y + size_t(c) * rows + row;
            if constexpr (Gated) {
                out[0] = sum1 / (1.0f + __builtin_expf(-sum1)) * sum0;
            } else {
                out[0] = sum0;
                if (row + tile_rows < rows) {
                    out[tile_rows] = sum1;
                }
            }
        }
    }
}

template<int N, bool Gated>
__global__ __launch_bounds__(cols_threads) void q4_stream_cols(const uint8_t *__restrict__ weights, const H8 *__restrict__ x,
                                                               float *__restrict__ y, int k, int rows) {
#ifdef MV_HAVE_FDOT2
    using Stage = ColStage<N>;
    __align__(16) __shared__ H2 pairs[N * Stage::pairs];
    __shared__ float sums[N * Stage::sums];

    const int blocks = k / block_k;
    const int wave   = int(blockIdx.x) * (cols_threads / wave_size) + int(threadIdx.x) / wave_size;
    const int in     = int(threadIdx.x) % wave_size / q4_lanes;
    const int lane   = int(threadIdx.x) % q4_lanes;
    const int group  = lane & 6;
    const int row    = wave * stream_rows(Gated) + in;
    const uint8_t *stream = weights + size_t(wave) * blocks * stream_tiles * stream_tile;

    Stage stage;
    stage.load(x, k, 0);
    float acc[stream_tiles][N] = {};
    #pragma unroll 1
    for (int b0 = 0; b0 < blocks; b0 += cols_blocks) {
        stage.store(pairs, sums);
        stage.load(x, k, b0 + cols_blocks);
        lds_barrier();
        #pragma unroll 1
        for (int b = b0; b < blocks && b < b0 + cols_blocks && row < rows; ++b) {
            U4 nibbles[stream_tiles];
            U4 headers[stream_tiles];
            #pragma unroll
            for (int t = 0; t < stream_tiles; ++t) {
                const uint8_t *tile = stream + (b * stream_tiles + t) * stream_tile;
                nibbles[t] = read<U4, 16>(tile + 128 * in + 16 * lane);
                headers[t] = read<U4, 16>(tile + 128 * tile_rows + 16 * in);
            }
            H2    q[stream_tiles][16];
            float factor[stream_tiles][2]; // of the dots
            float offset[stream_tiles][2]; // of the sums of x; each of the two lanes per group pair applies half
            #pragma unroll
            for (int t = 0; t < stream_tiles; ++t) {
                #pragma unroll
                for (int i = 0; i < 4; ++i) {
                    q[t][2 * i]     = biased_pair<0>(nibbles[t][i]);
                    q[t][2 * i + 1] = biased_pair<1>(nibbles[t][i]);
                    q[t][2 * i + 8] = biased_pair<2>(nibbles[t][i]);
                    q[t][2 * i + 9] = biased_pair<3>(nibbles[t][i]);
                }
                const uint2 sm = q4_scale_min(headers[t], group);
                const float d    = fp16_bits(uint16_t(headers[t][0]));
                const float dmin = fp16_bits(uint16_t(headers[t][0] >> 16));
                #pragma unroll
                for (int g = 0; g < 2; ++g) {
                    factor[t][g] = d * float(uint8_t(sm.x >> (8 * g)));
                    offset[t][g] = -0.5f * (pair_bias * factor[t][g] + dmin * float(uint8_t(sm.y >> (8 * g))));
                }
            }
            #pragma unroll
            for (int c = 0; c < N; ++c) {
                const H2    *xc = pairs + c * Stage::pairs + 128 * (b - b0) + 4 * lane;
                const float *sc = sums + c * Stage::sums + 8 * (b - b0) + group;
                #pragma unroll
                for (int g = 0; g < 2; ++g) {
                    const U4 x0 = read<U4, 16>(xc + 64 * g);
                    const U4 x1 = read<U4, 16>(xc + 64 * g + 32);
                    #pragma unroll
                    for (int t = 0; t < stream_tiles; ++t) {
                        float dot = 0;
                        #pragma unroll
                        for (int i = 0; i < 4; ++i) {
                            dot = dot_pair(q[t][8 * g + i],     pair_bits(x0[i]), dot);
                        }
                        #pragma unroll
                        for (int i = 0; i < 4; ++i) {
                            dot = dot_pair(q[t][8 * g + 4 + i], pair_bits(x1[i]), dot);
                        }
                        acc[t][c] = __builtin_fmaf(offset[t][g], sc[g], __builtin_fmaf(factor[t][g], dot, acc[t][c]));
                    }
                }
            }
        }
        lds_barrier();
    }
    if (row < rows) {
        cols_store<N, Gated>(acc, y, row, rows, lane);
    }
#endif // MV_HAVE_FDOT2
}

// Q6_K in the lane layout: a lane has weights 8 i .. 8 i + 7 of a block for all eight rows of the wave, so that one load of the
// activation, twelve clocks for 16 bytes a lane where a dot takes one, serves eight rows.
//
// The activation in LDS, cols_blocks of K at a time, and the sums of each eight. X: FP16 (H8), or the float the graph has
template<int N, class X>
struct Q6Stage {
    static constexpr int size = cols_blocks * block_k / 8; // of a column: one thread each

    U4 next[N];

    __device__ __forceinline__ void load(const float *x, int k, int b0) {
        const int i = b0 * (block_k / 8) + int(threadIdx.x);
        if (i < k / 8) {
            #pragma unroll
            for (int c = 0; c < N; ++c) {
                const float *from = x + size_t(c) * k + 8 * i;
                const F4 u = read<F4, 16>(from), v = read<F4, 16>(from + 4);
                next[c] = __builtin_bit_cast(U4, H8{_Float16(u[0]), _Float16(u[1]), _Float16(u[2]), _Float16(u[3]),
                                                    _Float16(v[0]), _Float16(v[1]), _Float16(v[2]), _Float16(v[3])});
            }
        }
    }

    __device__ __forceinline__ void load(const H8 *x, int k, int b0) {
        const int i = b0 * (block_k / 8) + int(threadIdx.x);
        if (i < k / 8) {
            #pragma unroll
            for (int c = 0; c < N; ++c) {
                next[c] = read<U4, 16>(x + size_t(c) * (k / 8) + i);
            }
        }
    }

    __device__ __forceinline__ void store(U4 *x_lds, float *sums) const {
        #pragma unroll
        for (int c = 0; c < N; ++c) {
            const U4 bits = next[c];
            const H8 v    = __builtin_bit_cast(H8, bits);
            x_lds[c * size + threadIdx.x] = bits;
            sums[c * size + threadIdx.x]  = ((float(v[0]) + float(v[1])) + (float(v[2]) + float(v[3]))) +
                                            ((float(v[4]) + float(v[5])) + (float(v[6]) + float(v[7])));
        }
    }
};

// Sums of eight rows over the wave: lane i gets row i % 8
__device__ __forceinline__ float reduce_rows(float (&v)[8], int lane) {
    #pragma unroll
    for (int s = 0; s < 3; ++s) {
        const bool odd = (lane >> s) & 1;
        #pragma unroll
        for (int r = 0; r < (4 >> s); ++r) {
            const float keep = odd ? v[2 * r + 1] : v[2 * r];
            const float send = odd ? v[2 * r] : v[2 * r + 1];
            v[r] = keep + __shfl_xor(send, 1 << s);
        }
    }
    v[0] += __shfl_xor(v[0], 8);
    v[0] += __shfl_xor(v[0], 16);
    return v[0];
}

template<int N, class X>
__global__ __launch_bounds__(cols_threads) void q6_stream(const uint8_t *__restrict__ weights, const X *__restrict__ x,
                                                          float *__restrict__ y, int k, int rows) {
#ifdef MV_HAVE_FDOT2
    using Stage = Q6Stage<N, X>;
    static_assert(Stage::size == cols_threads);
    __shared__ U4 x_lds[N * Stage::size];
    __shared__ float sums[N * Stage::size];

    const int  blocks = k / block_k;
    const int  wave   = int(blockIdx.x) * (cols_threads / wave_size) + int(threadIdx.x) / wave_size;
    const int  lane   = int(threadIdx.x) % wave_size;
    const bool live   = wave * q6_stream_rows < rows;
    const uint8_t *stream = weights + wave * q6_stream_bytes(blocks);

    Stage stage;
    stage.load(x, k, 0);
    float acc[N][8] = {};
    #pragma unroll 1
    for (int b0 = 0; b0 < blocks; b0 += cols_blocks) {
        stage.store(x_lds, sums);
        stage.load(x, k, b0 + cols_blocks);
        lds_barrier();
        #pragma unroll 1
        for (int b = b0; b < blocks && b < b0 + cols_blocks && live; ++b) {
            const uint8_t *block = stream + q6_stream_factors(blocks) + b * q6_stream_block;
            const U4 w0 = read<U4, 16>(block + 16 * lane);
            const U4 w1 = read<U4, 16>(block + 512 + 16 * lane);
            const U4 w2 = read<U4, 16>(block + 1024 + 16 * lane);
            const U2 s  = read<U2, 8>(block + 1536 + 8 * (lane / 2));
            const U4 ds = read<U4, 16>(stream + 16 * b);
            const uint32_t w[4][3]   = { { w0[0], w0[1], w0[2] }, { w0[3], w1[0], w1[1] }, { w1[2], w1[3], w2[0] }, { w2[1], w2[2], w2[3] } };
            const uint32_t d[4]      = { ds[0], ds[1], ds[2], ds[3] };
            const uint32_t scales[2] = { s[0], s[1] };
            U4    xs[N];
            float bias[N];
            #pragma unroll
            for (int c = 0; c < N; ++c) {
                const int at = c * Stage::size + 32 * (b - b0) + lane;
                xs[c]   = x_lds[at];
                bias[c] = -q6_bias * sums[at];
            }
            #pragma unroll
            for (int r = 0; r < 8; ++r) {
                const float factor = fp16_bits(uint16_t(d[r / 2] >> (16 * (r % 2)))) * float(int8_t(scales[r / 4] >> (8 * (r % 4))));
                const auto &p = w[r / 2];
                const H2 q[4] = {
                    r % 2 ? q6_pair<4>(p[0], p[1], p[2]) : q6_pair<0>(p[0], p[1], p[2]),
                    r % 2 ? q6_pair<5>(p[0], p[1], p[2]) : q6_pair<1>(p[0], p[1], p[2]),
                    r % 2 ? q6_pair<6>(p[0], p[1], p[2]) : q6_pair<2>(p[0], p[1], p[2]),
                    r % 2 ? q6_pair<7>(p[0], p[1], p[2]) : q6_pair<3>(p[0], p[1], p[2]),
                };
                #pragma unroll
                for (int c = 0; c < N; ++c) {
                    float dot = bias[c];
                    #pragma unroll
                    for (int i = 0; i < 4; ++i) {
                        dot = dot_pair(q[i], pair_bits(xs[c][i]), dot);
                    }
                    acc[c][r] = __builtin_fmaf(factor, dot, acc[c][r]);
                }
            }
        }
        lds_barrier();
    }
    if (live) {
        const int row = wave * q6_stream_rows + lane;
        #pragma unroll
        for (int c = 0; c < N; ++c) {
            const float sum = reduce_rows(acc[c], lane);
            if (lane < q6_stream_rows && row < rows) {
                y[size_t(c) * rows + row] = sum;
            }
        }
    }
#endif // MV_HAVE_FDOT2
}

// Native Q6_K blocks to that layout, one thread for a block of two rows, which share words. Rows past the end stay unwritten or zero.
__global__ void q6_stream_blocks(const uint8_t *__restrict__ src, uint8_t *__restrict__ dst, int rows, int blocks) {
    const size_t i = size_t(blockIdx.x) * blockDim.x + threadIdx.x;
    if (2 * (i / blocks) >= size_t(rows)) {
        return;
    }
    const int    b    = i % blocks;
    const int    pair = i / blocks % 4;
    uint8_t *stream = dst + i / blocks / 4 * q6_stream_bytes(blocks);
    uint8_t *block  = stream + q6_stream_factors(blocks) + b * q6_stream_block;
    const uint8_t *from[2];
    for (int e = 0; e < 2; ++e) {
        const size_t row = 2 * (i / blocks) + e;
        from[e] = row < size_t(rows) ? src + (row * blocks + b) * q6_bytes : nullptr;
        if (from[e]) {
            __builtin_memcpy(stream + 16 * b + 2 * (2 * pair + e), from[e] + q6_d, 2);
            for (int g = 0; g < 16; ++g) {
                block[1536 + 8 * g + 2 * pair + e] = from[e][q6_scales + g];
            }
        }
    }
    for (int lane = 0; lane < 32; ++lane) {
        uint32_t p[8] = {}; // two weights each, in the low six bits of the halves
        for (int j = 0; j < 16; ++j) {
            const uint8_t *block_in = from[j / 8];
            const int n    = 8 * lane + j % 8;
            const int part = n % 128;
            if (block_in) {
                const uint32_t lo = block_in[64 * (n / 128) + part % 64] >> (4 * (part / 64)) & 15;
                const uint32_t hi = block_in[q6_qh + 32 * (n / 128) + part % 32] >> (2 * (part / 32)) & 3;
                p[j / 2] |= (lo | hi << 4) << (16 * (j % 2));
            }
        }
        const uint32_t w[3] = {
            p[0] | p[1] << 6 | (p[6] >> 2 & 0x000f000fu) << 12,
            p[2] | p[3] << 6 | (p[7] >> 2 & 0x000f000fu) << 12,
            p[4] | p[5] << 6 | (p[6] & 0x00030003u) << 12 | (p[7] & 0x00030003u) << 14,
        };
        for (int j = 0; j < 3; ++j) {
            const int n = 3 * pair + j; // of the lane's twelve words
            __builtin_memcpy(block + 512 * (n / 4) + 16 * lane + 4 * (n % 4), &w[j], 4);
        }
    }
}

// Q4_K in the half layout: a lane holds 16 consecutive weights (half a scale group) of four rows, so one load of the activation serves
// four rows where q4_stream_cols has two. Lanes 0-15 have the wave's first tile of four rows, 16-31 the second (or up and gate).
// A wave's run of memory: for each block 2 x 4 pairs (d, dmin), padded to 128 bytes in all; then for each block 1024 bytes of nibbles
// and 128 of scales and mins.
constexpr int half_block = 1024 + 128;
static __host__ __device__ constexpr int half_factors(int blocks) { return (32 * blocks + 127) & ~127; }
static __host__ __device__ constexpr size_t half_bytes(int blocks) { return half_factors(blocks) + size_t(blocks) * half_block; }

template<int N>
struct HalfStage {
    static constexpr int size = cols_blocks * block_k / 8; // of a column: one thread each
    U4 next[N];
    __device__ __forceinline__ void load(const H8 *x, int k, int b0) {
        const int i = b0 * (block_k / 8) + int(threadIdx.x);
        if (i < k / 8) {
            #pragma unroll
            for (int c = 0; c < N; ++c) next[c] = read<U4, 16>(x + size_t(c) * (k / 8) + i);
        }
    }
    // Eights 2 l and 2 l + 1 of a block, which lane l reads, go to l and l + 16: each load of the wave is then one run of LDS.
    __device__ __forceinline__ void store(U4 *x_lds, float *sums) const {
        const int t = threadIdx.x, at = (t & ~31) | ((t & 30) >> 1) | ((t & 1) << 4);
        #pragma unroll
        for (int c = 0; c < N; ++c) {
            const H8 v = __builtin_bit_cast(H8, next[c]);
            x_lds[c * size + at] = next[c];
            float sum = ((float(v[0]) + float(v[1])) + (float(v[2]) + float(v[3]))) + ((float(v[4]) + float(v[5])) + (float(v[6]) + float(v[7])));
            sum += __shfl_xor(sum, 1);
            if (t % 2 == 0) sums[c * size + at] = sum;
        }
    }
};

template<int N, bool Gated>
__global__ __launch_bounds__(cols_threads) void q4_half(const uint8_t *__restrict__ weights, const H8 *__restrict__ x,
                                                        float *__restrict__ y, int k, int rows) {
#ifdef MV_HAVE_FDOT2
    using Stage = HalfStage<N>;
    __shared__ U4 x_lds[N * Stage::size];
    __shared__ float sums[N * Stage::size];
    const int blocks = k / block_k;
    const int wave   = int(blockIdx.x) * (cols_threads / wave_size) + int(threadIdx.x) / wave_size;
    const int lane   = int(threadIdx.x) % wave_size;
    const int row    = wave * stream_rows(Gated) + (Gated ? 0 : 4 * (lane / 16));
    const bool live  = wave * stream_rows(Gated) < rows;
    const uint8_t *stream = weights + wave * half_bytes(blocks);
    Stage stage;
    stage.load(x, k, 0);
    float acc[N][4] = {};
    #pragma unroll 1
    for (int b0 = 0; b0 < blocks; b0 += cols_blocks) {
        stage.store(x_lds, sums);
        stage.load(x, k, b0 + cols_blocks);
        lds_barrier();
        #pragma unroll 1
        for (int b = b0; b < blocks && b < b0 + cols_blocks && live; ++b) {
            const uint8_t *block = stream + half_factors(blocks) + size_t(b) * half_block;
            const U4 w0 = read<U4, 16>(block + 16 * lane);
            const U4 w1 = read<U4, 16>(block + 512 + 16 * lane);
            const U2 s  = read<U2, 8>(block + 1024 + 8 * (lane / 2));
            const U4 d  = read<U4, 16>(stream + 32 * b + 16 * (lane / 16));
            U4 xs[N][2];
            float sx[N];
            #pragma unroll
            for (int c = 0; c < N; ++c) {
                const int at = c * Stage::size + 32 * (b - b0) + lane % 16;
                xs[c][0] = x_lds[at];
                xs[c][1] = x_lds[at + 16];
                sx[c]    = sums[at];
            }
            #pragma unroll
            for (int r = 0; r < 4; ++r) {
                const uint32_t a = r < 2 ? w0[2 * r] : w1[2 * r - 4], e = r < 2 ? w0[2 * r + 1] : w1[2 * r - 3];
                const H2 q[8] = { biased_pair<0>(a), biased_pair<1>(a), biased_pair<2>(a), biased_pair<3>(a),
                                  biased_pair<0>(e), biased_pair<1>(e), biased_pair<2>(e), biased_pair<3>(e) };
                const uint32_t dd = d[r];
                const float f = fp16_bits(uint16_t(dd)) * float(uint8_t(s[0] >> (8 * r)));
                const float m = fp16_bits(uint16_t(dd >> 16)) * float(uint8_t(s[1] >> (8 * r)));
                #pragma unroll
                for (int c = 0; c < N; ++c) {
                    float dot = -pair_bias * sx[c];
                    #pragma unroll
                    for (int i = 0; i < 8; ++i) dot = dot_pair(q[i], pair_bits(xs[c][i / 4][i % 4]), dot);
                    acc[c][r] = __builtin_fmaf(f, dot, __builtin_fmaf(-m, sx[c], acc[c][r]));
                }
            }
        }
        lds_barrier();
    }
    if (live) {
        #pragma unroll
        for (int c = 0; c < N; ++c) {
            #pragma unroll
            for (int r = 0; r < 4; ++r) {
                const float v = reduce_row<16>(acc[c][r]);
                float *out = y + size_t(c) * rows + row + r;
                if constexpr (Gated) {
                    const float g = __shfl_xor(v, 16);
                    if (lane == 0) *out = g / (1.0f + __builtin_expf(-g)) * v;
                } else if (lane % 16 == 0 && row + r < rows) {
                    *out = v;
                }
            }
        }
    }
#endif
}

}
static void ck(hipError_t e) { if (e) { printf("hip error %d\n", int(e)); exit(1); } }
static float half2f(uint16_t h) { _Float16 f; memcpy(&f, &h, 2); return f; }
static uint16_t f2half(float f) { _Float16 h = f; uint16_t b; memcpy(&b, &h, 2); return b; }
static void unpack(const uint8_t *b, int *q, int *s, int *m, float *d) { // native Q4_K
    d[0] = half2f(b[0] | b[1] << 8); d[1] = half2f(b[2] | b[3] << 8);
    const uint8_t *sc = b + 4;
    for (int i = 0; i < 4; ++i) {
        s[i] = sc[i] & 63; m[i] = sc[4 + i] & 63;
        s[4 + i] = (sc[8 + i] & 15) | (sc[i] >> 6) << 4; m[4 + i] = (sc[8 + i] >> 4) | (sc[4 + i] >> 6) << 4;
    }
    for (int j = 0; j < 4; ++j) for (int i = 0; i < 32; ++i) { q[64 * j + i] = b[16 + 32 * j + i] & 15; q[64 * j + 32 + i] = b[16 + 32 * j + i] >> 4; }
}
static std::vector<uint8_t> pack_half(const std::vector<uint8_t> &w, const std::vector<uint8_t> *gate, int rows, int blocks) {
    const int waves = stream_waves(rows, gate != nullptr); std::vector<uint8_t> out(half_bytes(blocks) * waves);
    for (int wv = 0; wv < waves; ++wv) for (int t = 0; t < 2; ++t) for (int r = 0; r < 4; ++r) {
        const int row = wv * stream_rows(gate != nullptr) + (gate ? 0 : 4 * t) + r; if (row >= rows) continue;
        for (int b = 0; b < blocks; ++b) {
            int q[256], s[8], m[8]; float d[2]; const uint8_t *in = (gate && t ? *gate : w).data() + (size_t(row) * blocks + b) * 144;
            unpack(in, q, s, m, d);
            uint8_t *st = out.data() + wv * half_bytes(blocks), *bl = st + half_factors(blocks) + size_t(b) * half_block;
            memcpy(st + 32 * b + 16 * t + 4 * r, in, 4);
            for (int g = 0; g < 8; ++g) { bl[1024 + 8 * (8 * t + g) + r] = s[g]; bl[1024 + 8 * (8 * t + g) + 4 + r] = m[g]; }
            for (int l = 0; l < 16; ++l) for (int h = 0; h < 2; ++h) {
                uint32_t v = 0; const int *p = q + 16 * l + 8 * h;
                for (int i = 0; i < 4; ++i) v |= uint32_t(p[2 * i]) << 4 * i | uint32_t(p[2 * i + 1]) << (16 + 4 * i);
                memcpy(bl + 512 * (r / 2) + 16 * (16 * t + l) + 8 * (r % 2) + 4 * h, &v, 4);
            }
        }
    }
    return out;
}
template<class F> static double best(F f, int reps, int n = 12) {
    double m = 1e30;
    for (int i = 0; i < n; ++i) {
        ck(hipDeviceSynchronize()); auto t = std::chrono::steady_clock::now(); for (int j = 0; j < reps; ++j) f(); ck(hipGetLastError()); ck(hipDeviceSynchronize());
        m = std::min(m, std::chrono::duration<double, std::micro>(std::chrono::steady_clock::now() - t).count() / reps);
    }
    return m;
}
template<int N, bool G> static void cols(const char *what, const uint8_t *st, const uint8_t *ha, const H8 *x, float *y, int k, int rows, const std::vector<double> &ref) {
    const int waves = stream_waves(rows, G), groups = (waves + 7) / 8;
    double us[2], err[2];
    for (int v = 0; v < 2; ++v) {
        ck(hipMemset(y, 0, size_t(N) * rows * 4));
        auto f = [&] { if (v) q4_half<N, G><<<groups, cols_threads>>>(ha, x, y, k, rows); else q4_stream_cols<N, G><<<groups, cols_threads>>>(st, x, y, k, rows); };
        us[v] = best(f, 12);
        std::vector<float> o(size_t(N) * rows); ck(hipMemcpy(o.data(), y, o.size() * 4, hipMemcpyDeviceToHost));
        double num = 0, den = 0; for (size_t i = 0; i < o.size(); ++i) { num += (o[i] - ref[i]) * (o[i] - ref[i]); den += ref[i] * ref[i]; } err[v] = sqrt(num / den);
    }
    printf("%-22s %d col: today %7.1f us (err %.1e)   half %7.1f us (err %.1e)   %+5.1f %%\n", what, N, us[0], err[0], us[1], err[1], 100 * (us[0] / us[1] - 1)); fflush(stdout);
}
template<bool G> static void shape(const char *what, int k, int rows) {
    std::mt19937 rng(k + rows + G); const int blocks = k / 256; const size_t n = size_t(rows) * blocks;
    std::vector<uint8_t> w(n * 144), g;
    auto fill = [&](std::vector<uint8_t> &v) { v.resize(n * 144); for (auto &b : v) b = rng(); for (size_t i = 0; i < n; ++i) { uint16_t d[2] = { f2half(1e-4f * (1 + rng() % 9)), f2half(8e-4f * (1 + rng() % 9)) }; memcpy(&v[i * 144], d, 4); } };
    fill(w); if (G) fill(g);
    std::vector<_Float16> xh(4 * size_t(k)); std::normal_distribution<float> nd; for (auto &v : xh) v = _Float16(nd(rng));
    std::vector<double> ref(4 * size_t(rows));
    auto row_dot = [&](const std::vector<uint8_t> &m, int r, int c) { double a = 0; for (int b = 0; b < blocks; ++b) { int q[256], s[8], mn[8]; float d[2]; unpack(&m[(size_t(r) * blocks + b) * 144], q, s, mn, d);
        for (int i = 0; i < 256; ++i) a += (double(d[0]) * s[i / 32] * q[i] - double(d[1]) * mn[i / 32]) * double(float(xh[size_t(c) * k + 256 * b + i])); } return a; };
    for (int c = 0; c < 4; ++c) for (int r = 0; r < rows; ++r) { const double u = row_dot(w, r, c); if (G) { const double v = row_dot(g, r, c); ref[size_t(c) * rows + r] = v / (1 + exp(-v)) * u; } else ref[size_t(c) * rows + r] = u; }
    const auto half = pack_half(w, G ? &g : nullptr, rows, blocks);
    const size_t sb = size_t(stream_waves(rows, G)) * blocks * stream_tiles * stream_tile;
    uint8_t *dw, *dg = nullptr, *ds, *dh; H8 *dx; float *y;
    ck(hipMalloc((void **) &dw, w.size())); ck(hipMemcpy(dw, w.data(), w.size(), hipMemcpyHostToDevice));
    if (G) { ck(hipMalloc((void **) &dg, g.size())); ck(hipMemcpy(dg, g.data(), g.size(), hipMemcpyHostToDevice)); }
    ck(hipMalloc((void **) &ds, sb)); ck(hipMemset(ds, 0, sb)); ck(hipMalloc((void **) &dh, half.size())); ck(hipMemcpy(dh, half.data(), half.size(), hipMemcpyHostToDevice));
    ck(hipMalloc((void **) &dx, xh.size() * 2)); ck(hipMemcpy(dx, xh.data(), xh.size() * 2, hipMemcpyHostToDevice)); ck(hipMalloc((void **) &y, 4 * size_t(rows) * 4));
    const size_t nb = sb / 144; stream_blocks<<<int((nb + 255) / 256), 256>>>(dw, dg, ds, rows, blocks); ck(hipGetLastError()); ck(hipDeviceSynchronize());
    if (k == 2048 || k == 7680) {
        std::vector<float> xf(k); for (int i = 0; i < k; ++i) xf[i] = float(xh[i]); float *dxf; ck(hipMalloc((void **) &dxf, k * 4)); ck(hipMemcpy(dxf, xf.data(), k * 4, hipMemcpyHostToDevice));
        const int groups = (stream_waves(rows, G) + 3) / 4;
        const double us = best([&] { if (k == 2048) q4_stream_matvec<2048, G><<<groups, threads>>>(ds, rows, dxf, y); else q4_stream_matvec<7680, G><<<groups, threads>>>(ds, rows, dxf, y); }, 12);
        printf("%-22s 1 col, today's one-token kernel: %7.1f us\n", what, us); ck(hipFree(dxf));
    }
    cols<1, G>(what, ds, dh, dx, y, k, rows, ref); cols<2, G>(what, ds, dh, dx, y, k, rows, ref); cols<3, G>(what, ds, dh, dx, y, k, rows, ref); cols<4, G>(what, ds, dh, dx, y, k, rows, ref);
    for (void *p : { (void *) dw, (void *) dg, (void *) ds, (void *) dh, (void *) dx, (void *) y }) if (p) ck(hipFree(p));
}
int main() {
    shape<true>("gate/up 2048 -> 7680", 2048, 7680);
    shape<false>("2048 -> 2048", 2048, 2048);
    shape<false>("7680 -> 2048", 7680, 2048);
}
