#include <hip/hip_runtime.h>
#include <cstdio>
#include <cstdlib>
#include <chrono>
#include <vector>
#include <type_traits>
#define __launch_bounds__(x)
#ifndef __CLK_LOCAL_MEM_FENCE
#define __CLK_LOCAL_MEM_FENCE 1
#endif
#ifdef X_NOLDS
#endif
#if defined(__gfx1150__) || defined(__gfx1151__) || defined(__gfx1152__) || defined(__gfx1153__)
#    define MV_HAVE_FDOT2
#endif

#ifndef T_
#define T_ 1
#endif
#line 1 "k"


#include <cstdint>

#if defined(__HIP__) || defined(__HIPCC__)
#define Q4_DRAFT_HD __host__ __device__
#else
#define Q4_DRAFT_HD
#endif

namespace q4_draft {

// A group pair owns 32 naturally ordered half2 words in a Q4_K block.
// Put the eight lanes' four-word vectors in consecutive LDS banks.
Q4_DRAFT_HD constexpr unsigned lds_pair(unsigned j) {
    return (j & ~0x7cu) | ((j & 0x60u) >> 2) | ((j & 8u) >> 1)
         | ((j & 4u) << 3) | ((j & 16u) << 2);
}

// Input word bytes are {hi0:lo0, hi1:lo1, hi2:lo2, hi3:lo3}.
// Out slots, low to high in each halfword, are lo01, lo23, hi01, hi23:
// the low halfword carries even weights and the high halfword odd weights.
Q4_DRAFT_HD constexpr uint32_t pair_planar(uint32_t q) {
    return (q & 0xf000000fu)
         | ((q >> 12) & 0x000000f0u) | ((q << 4) & 0x00000f00u)
         | ((q >> 8) & 0x0000f000u) | ((q << 8) & 0x000f0000u)
         | ((q >> 4) & 0x00f00000u) | ((q << 12) & 0x0f000000u);
}

constexpr float pair_bias = 16.0f;

template<unsigned Slot>
Q4_DRAFT_HD constexpr uint32_t biased_pair(uint32_t q) {
    static_assert(Slot < 4);
    constexpr int shift = 6 - 4 * int(Slot);
    uint32_t aligned = 0;
    if constexpr (shift >= 0) {
        aligned = q << shift;
    } else {
        aligned = q >> -shift;
    }
    // binary16(16) has exponent 19 and ULP 1/64.
    return (aligned & 0x03c003c0u) | 0x4c004c00u;
}

} // namespace q4_draft

#undef Q4_DRAFT_HD

namespace {

constexpr int block_k = 256;
constexpr int tile_rows = 4;
constexpr int wave_size = 32;
constexpr int threads = 128;

// Native GGUF byte offsets. All multi-byte fields are little-endian.
constexpr int q4_bytes = 144;
constexpr int q4_decoded_bytes = 148;
constexpr int q4_qs = 16;
constexpr int q6_bytes = 210;
constexpr int q6_qh = 128;
constexpr int q6_scales = 192;
constexpr int q6_d = 208;

enum class Variant { native4, packed4, packed2, decoded4 };


static __host__ __device__ inline size_t tiled_block(int row, int block, int blocks) {
    return (size_t(row / tile_rows) * blocks + block) * tile_rows + row % tile_rows;
}

static __host__ __device__ inline size_t padded_blocks(int rows, int blocks) {
    return (size_t(rows) + tile_rows - 1) / tile_rows * tile_rows * blocks;
}

static __host__ __device__ inline size_t block_index(bool packed, int row, int block, int blocks) {
    return packed ? tiled_block(row, block, blocks) : size_t(row) * blocks + block;
}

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

template<int K, bool GroupSums>
__device__ __forceinline__ void stage_x(const float *x, H2 *pairs, float *sums) {
    static_assert(K % (4 * threads) == 0);
    constexpr int loads = stage_loads(K / (4 * threads));
    #pragma unroll 1
    for (int base = 0; base < K / 4; base += loads * threads) {
        F4 fs[loads];
        #pragma unroll
        for (int i = 0; i < loads; ++i) {
#ifdef X_NOSTAGE
            fs[i] = F4(float(base + i));
#else
            fs[i] = read<F4, 16>(x + 4 * (base + i * threads + int(threadIdx.x)));
#endif
        }
        #pragma unroll
        for (int i = 0; i < loads; ++i) {
            const int j = base + i * threads + int(threadIdx.x);
            const F4 f = fs[i];
            const H2 a = { _Float16(f[0]), _Float16(f[1]) };
            const H2 b = { _Float16(f[2]), _Float16(f[3]) };
            pairs[2 * j] = a;
            pairs[2 * j + 1] = b;
            if constexpr (GroupSums) {
                float sum = (float(a[0]) + float(a[1])) + (float(b[0]) + float(b[1]));
                sum += __shfl_xor(sum, 1);
                sum += __shfl_xor(sum, 2);
                sum += __shfl_xor(sum, 4);
                if ((j & 7) == 0) {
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

template<Variant Layout>
struct Q4Slice {
    using Header = std::conditional_t<Layout == Variant::decoded4, U2, U4>;
    U4 nibble_words;
    Header header;
};

template<Variant Layout>
__device__ __forceinline__ Q4Slice<Layout> load_q4(const uint8_t *weights, int row, int block,
                                                  int blocks, size_t count, int lane) {
    constexpr bool packed = Layout != Variant::native4;
#ifdef X_CACHED
    row &= 127;
#endif
    const size_t index = block_index(packed, row, block, blocks);
    const uint8_t *header = packed ? weights + 128 * count + 16 * index
                                   : weights + q4_bytes * index;
    const uint8_t *qs = packed ? weights + 128 * index : header + q4_qs;
    if constexpr (Layout == Variant::decoded4) {
        const uint32_t dm = read<uint32_t, 4>(weights + 144 * count + 4 * index);
        const uint32_t pair = read<uint32_t, 4>(header + 4 * (lane / 2));
        return {read<U4, 16>(qs + lane * 16), {dm, pair}};
    } else {
        return {read<U4, 16>(qs + lane * 16), read<U4, 16>(header)};
    }
}

template<Variant Layout>
__device__ __forceinline__ float sum_q4(const Q4Slice<Layout> &tile, const H2 *x,
                                       const float *sums, int lane, float acc) {
#ifdef X_READ
    { const uint32_t v = tile.nibble_words[0] ^ tile.nibble_words[1] ^ tile.nibble_words[2] ^ tile.nibble_words[3] ^ tile.header[0] ^ tile.header[1] ^ tile.header[2] ^ tile.header[3];
      return __builtin_bit_cast(float, __builtin_bit_cast(uint32_t, acc) ^ v); }
#endif
    const int group = 2 * (lane / 2);
    const int pos = 16 * (lane % 2);
    const H2 *xlo = x + (32 * group + pos) / 2;
    const H2 *xhi = xlo + 16;
#ifdef X_NOLDS
#define XL(p,i) H2(_Float16(pos + 1))
#else
#define XL(p,i) (p)[i]
#endif
    float lo = 0;
    float hi = 0;
    #pragma unroll
    for (int i = 0; i < 4; ++i) {
        const uint32_t q = tile.nibble_words[i];
        const uint32_t ql = q & 0x0f0f0f0fu, qh = (q >> 4) & 0x0f0f0f0fu;
        lo = dot_pair(unpack_pair<0, 0>(ql), XL(xlo, 2 * i), lo); lo = dot_pair(unpack_pair<0, 2>(ql), XL(xlo, 2 * i + 1), lo);
        hi = dot_pair(unpack_pair<0, 0>(qh), XL(xhi, 2 * i), hi); hi = dot_pair(unpack_pair<0, 2>(qh), XL(xhi, 2 * i + 1), hi);
    }
    const uint32_t dm = tile.header[0];
    uint32_t scale;
    uint32_t min;
    if constexpr (Layout == Variant::decoded4) {
        scale = tile.header[1];
        min = tile.header[1] >> 16;
    } else {
        const int shift = 8 * (group & 2);
        const uint32_t first_scale = tile.header[1] >> shift;
        const uint32_t first_min = tile.header[2] >> shift;
        const uint32_t last = tile.header[3] >> shift;
        const uint32_t upper = 0u - uint32_t(group >> 2);
        const uint32_t low_mask = ~upper & 0x3f3fu;
        const uint32_t high_mask = upper & 0xc0c0u;
        const uint32_t nibble_mask = upper & 0x0f0fu;
        scale = (first_scale & low_mask) | ((first_scale & high_mask) >> 2)
              | (last & nibble_mask);
        min = (first_min & low_mask) | ((first_min & high_mask) >> 2)
            | ((last >> 4) & nibble_mask);
    }
    // Each of the two lanes per group pair applies half the correction.
    const float min_term = float(uint8_t(min)) * sums[group]
                         + float(uint8_t(min >> 8)) * sums[group + 1];
    const float quant_term = float(uint8_t(scale)) * lo + float(uint8_t(scale >> 8)) * hi;
    const float correction = -0.5f * fp16_bits(uint16_t(dm >> 16));
    return __builtin_fmaf(fp16_bits(uint16_t(dm)), quant_term,
                          __builtin_fmaf(correction, min_term, acc));
}

// Two output rows per lane group from one activation: the loop of q4_gate_up on the two halves of a 32-row
// tile. Against one row per lane group it is 28-36% faster on packed weights; Q6_K and the gate/up pair do not gain.
template<int K, Variant Layout>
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
    const size_t count = padded_blocks(rows, blocks);
    float acc0 = 0;
    float acc1 = 0;
    #pragma unroll 1
    for (int b = 0; b < blocks; ++b) {
        const auto w0 = load_q4<Layout>(weights, row0, b, blocks, count, lane);
        const auto w1 = load_q4<Layout>(weights, src1, b, blocks, count, lane);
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

template<int k, Variant Layout>
__global__ __launch_bounds__(threads) void q4_gate_up(const uint8_t *__restrict__ gate,
                                                     const uint8_t *__restrict__ up,
                                                     int rows, const float *__restrict__ x,
                                                     float *__restrict__ y) {
#ifdef MV_HAVE_FDOT2
    constexpr int blocks = k / block_k;
    __shared__ H2 pairs[k / 2];
    __shared__ float sums[k / 32];
    stage_x<k, true>(x, pairs, sums);

    #pragma unroll 1
    for (int tile = 0; tile < T_; ++tile) {
    const int row = (int(blockIdx.x) * T_ + tile) * (threads / q4_lanes) + int(threadIdx.x) / q4_lanes;
    const int lane = int(threadIdx.x) % q4_lanes;
    if (row >= rows) {
        return;
    }
    const size_t count = padded_blocks(rows, blocks);
    float gate_sum = 0;
    float up_sum = 0;
    #pragma unroll 1
    for (int b = 0; b < blocks; ++b) {
        const auto g = load_q4<Layout>(gate, row, b, blocks, count, lane);
        const auto u = load_q4<Layout>(up, row, b, blocks, count, lane);
        gate_sum = sum_q4(g, pairs + 128 * b, sums + 8 * b, lane, gate_sum);
        up_sum = sum_q4(u, pairs + 128 * b, sums + 8 * b, lane, up_sum);
    }
    gate_sum = reduce_row<q4_lanes>(gate_sum);
    up_sum = reduce_row<q4_lanes>(up_sum);
    if (lane == 0) {
        const float silu = gate_sum / (1.0f + __builtin_expf(-gate_sum));
        y[row] = silu * up_sum;
    }
    }
#endif // MV_HAVE_FDOT2
}

template<int Lanes>
struct Q6Slice {
    using Words = std::conditional_t<Lanes == 8, U2, uint32_t>;
    Words ql0, ql1, qh;
    U2 scales;
    uint16_t d;
};

template<int Lanes, bool Packed>
__device__ __forceinline__ Q6Slice<Lanes> load_q6(const uint8_t *weights, int row, int block,
                                                 int blocks, size_t count, int lane) {
    constexpr int bytes = 64 / Lanes;
    using Words = typename Q6Slice<Lanes>::Words;
    const size_t index = block_index(Packed, row, block, blocks);
    const int half = lane / (Lanes / 2);
    const int pos = (lane % (Lanes / 2)) * bytes;
    Q6Slice<Lanes> tile;

    if constexpr (Packed) {
        const uint8_t *ql = weights + 128 * index + 64 * half + 16 * (pos / 8);
        if constexpr (Lanes == 8) {
            const U4 low = read<U4, 16>(ql);
            tile.ql0 = {low[0], low[1]};
            tile.ql1 = {low[2], low[3]};
        } else {
            tile.ql0 = read<uint32_t, 4>(ql + pos % 8);
            tile.ql1 = read<uint32_t, 4>(ql + pos % 8 + 8);
        }
        tile.qh = read<Words, bytes>(weights + 128 * count + 64 * index + 32 * half + pos);
        tile.scales = read<U2, 8>(weights + 192 * count + 16 * index + 8 * half);
        tile.d = read<uint16_t, 2>(weights + 208 * count + 2 * index);
    } else {
        const uint8_t *block_ptr = weights + q6_bytes * index;
        tile.ql0 = read<Words, 2>(block_ptr + 64 * half + pos);
        tile.ql1 = read<Words, 2>(block_ptr + 64 * half + pos + 32);
        tile.qh = read<Words, 2>(block_ptr + q6_qh + 32 * half + pos);
        tile.scales = read<U2, 2>(block_ptr + q6_scales + 8 * half);
        tile.d = read<uint16_t, 2>(block_ptr + q6_d);
    }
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

template<int K, int Lanes, bool Packed>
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
    const size_t count = padded_blocks(rows, blocks);
    float acc0 = 0;
    float acc1 = 0;
    #pragma unroll 1
    for (int b = 0; b < blocks; b += 2) {
        const auto w0 = load_q6<Lanes, Packed>(weights, row, b, blocks, count, lane);
        const auto w1 = load_q6<Lanes, Packed>(weights, row, b + 1, blocks, count, lane);
        acc0 = sum_q6(w0, pairs + 128 * b, lane, acc0);
        acc1 = sum_q6(w1, pairs + 128 * (b + 1), lane, acc1);
    }
    const float sum = reduce_row<Lanes>(acc0 + acc1);
    if (lane == 0) {
        y[row] = sum;
    }
#endif // MV_HAVE_FDOT2
}

// Native block order to the four-row tiled planes of block_index(true, ..), one thread per block.
template<bool Q6>
__global__ void repack_blocks(const uint8_t *__restrict__ src, uint8_t *__restrict__ dst, int rows, int blocks) {
    const size_t i = size_t(blockIdx.x) * blockDim.x + threadIdx.x;
    if (i >= size_t(rows) * blocks) {
        return;
    }
    const size_t count = padded_blocks(rows, blocks);
    const size_t index = tiled_block(int(i / blocks), int(i % blocks), blocks);
    if constexpr (Q6) {
        const uint8_t *in = src + i * q6_bytes;
        // each 16-byte segment holds eight bytes of each low plane
        for (int half = 0; half < 2; ++half) {
            for (int segment = 0; segment < 4; ++segment) {
                uint8_t *out = dst + 128 * index + 64 * half + 16 * segment;
                __builtin_memcpy(out,     in + 64 * half + 8 * segment,      8);
                __builtin_memcpy(out + 8, in + 64 * half + 8 * segment + 32, 8);
            }
        }
        __builtin_memcpy(dst + 128 * count + 64 * index, in + q6_qh,     64);
        __builtin_memcpy(dst + 192 * count + 16 * index, in + q6_scales, 16);
        __builtin_memcpy(dst + 208 * count +  2 * index, in + q6_d,       2);
    } else {
        const uint8_t *in = src + i * q4_bytes;
        __builtin_memcpy(dst + 128 * index,              in + q4_qs, 128);
        __builtin_memcpy(dst + 128 * count + 16 * index, in,          16);
    }
}


// R rows a lane group from one activation, optionally with a gate
template<int K, int R, bool Gated, Variant Layout, bool Ahead = false>
__global__ void q4_multi(const uint8_t *__restrict__ gate, const uint8_t *__restrict__ weights, int rows, const float *__restrict__ x, float *__restrict__ y) {
#ifdef MV_HAVE_FDOT2
    constexpr int blocks = K / block_k, per = threads / q4_lanes, M = Gated ? 2 : 1;
    __shared__ H2 pairs[K / 2];
    __shared__ float sums[K / 32];
    stage_x<K, true>(x, pairs, sums);
    const int row = int(blockIdx.x) * R * per + int(threadIdx.x) / q4_lanes, lane = int(threadIdx.x) % q4_lanes;
    if (row >= rows) return;
    const size_t count = padded_blocks(rows, blocks);
    float acc[R][M] = {};
    using S = Q4Slice<Layout>;
    const auto get = [&](S (&s)[R][M], int b) {
        #pragma unroll
        for (int r = 0; r < R; ++r) { const int rr = row + r * per < rows ? row + r * per : row; s[r][0] = load_q4<Layout>(weights, rr, b, blocks, count, lane); if constexpr (Gated) s[r][1] = load_q4<Layout>(gate, rr, b, blocks, count, lane); }
    };
    S s[R][M];
    if constexpr (Ahead) get(s, 0);
    #pragma unroll 1
    for (int b = 0; b < blocks; ++b) {
        S next[R][M];
        if constexpr (Ahead) get(next, b + 1 < blocks ? b + 1 : b); else get(s, b);
        #pragma unroll
        for (int r = 0; r < R; ++r) {
            #pragma unroll
            for (int m = 0; m < M; ++m) acc[r][m] = sum_q4(s[r][m], pairs + 128 * b, sums + 8 * b, lane, acc[r][m]);
        }
        if constexpr (Ahead) {
            #pragma unroll
            for (int r = 0; r < R; ++r) for (int m = 0; m < M; ++m) s[r][m] = next[r][m];
        }
    }
    #pragma unroll
    for (int r = 0; r < R; ++r) {
        float v = reduce_row<q4_lanes>(acc[r][0]);
        if constexpr (Gated) { const float g = reduce_row<q4_lanes>(acc[r][1]); v *= g / (1.0f + __builtin_expf(-g)); }
        if (lane == 0 && row + r * per < rows) y[row + r * per] = v;
    }
#endif
}
// Include inside bench.hip's anonymous namespace after q4_multi.
// Include draft/layout.hpp before opening the namespace.

#ifdef MV_HAVE_FDOT2
template<int K>
__device__ __forceinline__ void q4_draft_stage(const float *x, H2 *pairs, float *sums) {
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
            const H2 a = {_Float16(f[0]), _Float16(f[1])};
            const H2 b = {_Float16(f[2]), _Float16(f[3])};
            const unsigned p = q4_draft::lds_pair(2 * j);
            pairs[p] = a;
            pairs[p + 1] = b;

            float sum = (float(a[0]) + float(a[1])) + (float(b[0]) + float(b[1]));
            sum += __shfl_xor(sum, 1);
            sum += __shfl_xor(sum, 2);
            sum += __shfl_xor(sum, 4);
            if ((j & 7) == 0) {
                sums[j / 8] = sum;
            }
        }
    }
    lds_barrier();
}

template<bool Planar>
__device__ __forceinline__ float q4_draft_sum(const Q4Slice<Variant::packed4> &tile,
                                             const H2 *x, const float *sums,
                                             int lane, float acc) {
    const H2 *base = x + 4 * lane;
    const int group = lane & 6;
    float lo = 0;
    float hi = 0;
    #pragma unroll
    for (int i = 0; i < 4; ++i) {
        const uint32_t q = tile.nibble_words[i];
        const H2 *xlo = base + 32 * (i / 2) + 2 * (i % 2);
        const H2 *xhi = xlo + 64;
        if constexpr (Planar) {
            lo = dot_pair(__builtin_bit_cast(H2, q4_draft::biased_pair<0>(q)), xlo[0], lo);
            hi = dot_pair(__builtin_bit_cast(H2, q4_draft::biased_pair<2>(q)), xhi[0], hi);
            lo = dot_pair(__builtin_bit_cast(H2, q4_draft::biased_pair<1>(q)), xlo[1], lo);
            hi = dot_pair(__builtin_bit_cast(H2, q4_draft::biased_pair<3>(q)), xhi[1], hi);
        } else {
            lo = dot_word<0>(q & 0x0f0f0f0fu, xlo, lo);
            hi = dot_word<0>((q >> 4) & 0x0f0f0f0fu, xhi, hi);
        }
    }

    const int shift = 8 * (group & 2);
    const uint32_t first_scale = tile.header[1] >> shift;
    const uint32_t first_min = tile.header[2] >> shift;
    const uint32_t last = tile.header[3] >> shift;
    const uint32_t upper = 0u - uint32_t(group >> 2);
    const uint32_t low_mask = ~upper & 0x3f3fu;
    const uint32_t high_mask = upper & 0xc0c0u;
    const uint32_t nibble_mask = upper & 0x0f0fu;
    const uint32_t scale = (first_scale & low_mask) | ((first_scale & high_mask) >> 2)
                         | (last & nibble_mask);
    const uint32_t min = (first_min & low_mask) | ((first_min & high_mask) >> 2)
                       | ((last >> 4) & nibble_mask);

    const float slo = sums[group];
    const float shi = sums[group + 1];
    if constexpr (Planar) {
        // Both lanes see the same full group sum. Each removes half the bias.
        lo = __builtin_fmaf(-0.5f * q4_draft::pair_bias, slo, lo);
        hi = __builtin_fmaf(-0.5f * q4_draft::pair_bias, shi, hi);
    }
    const float min_term = float(uint8_t(min)) * slo + float(uint8_t(min >> 8)) * shi;
    const float quant_term = float(uint8_t(scale)) * lo + float(uint8_t(scale >> 8)) * hi;
    const uint32_t dm = tile.header[0];
    const float correction = -0.5f * fp16_bits(uint16_t(dm >> 16));
    return __builtin_fmaf(fp16_bits(uint16_t(dm)), quant_term,
                          __builtin_fmaf(correction, min_term, acc));
}
#endif


// Every wave reads one run of memory: for each block, for each of its R tiles of 4 rows, (up, gate) x (4 x 128 nibbles, 4 x 16 headers).
// Joint: up and gate in that one run. Otherwise a run in each buffer.
template<int K, int R, bool Gated, bool Joint, int Math>
__global__ void q4_run(const uint8_t *__restrict__ gate, const uint8_t *__restrict__ weights, int rows, const float *__restrict__ x, float *__restrict__ y) {
#ifdef MV_HAVE_FDOT2
    constexpr int blocks = K / block_k, M = Gated ? 2 : 1, S = Joint ? M : 1, tile = 576;
    __align__(16) __shared__ H2 pairs[K / 2];
    __shared__ float sums[K / 32];
    if constexpr (Math) q4_draft_stage<K>(x, pairs, sums); else stage_x<K, true>(x, pairs, sums);
    const int lane = int(threadIdx.x) % q4_lanes, in = int(threadIdx.x) % 32 / q4_lanes;
    const int wave = int(blockIdx.x) * (threads / 32) + int(threadIdx.x) / 32;
    const int row = wave * 4 * R + in;
    if (row >= rows) return;
#ifdef X_CACHED
    const uint8_t *base = weights + size_t(wave & 7) * blocks * R * S * tile, *gbase = gate + size_t(wave & 7) * blocks * R * tile;
#else
    const uint8_t *base = weights + size_t(wave) * blocks * R * S * tile, *gbase = gate + size_t(wave) * blocks * R * tile;
#endif
    const auto one = [&](const Q4Slice<Variant::packed4> &w, int b, float a) {
#ifndef X_READ
        if constexpr (Math) return q4_draft_sum<Math == 2>(w, pairs + 128 * b, sums + 8 * b, lane, a); else
#endif
        return sum_q4(w, pairs + 128 * b, sums + 8 * b, lane, a);
    };
    float acc[R][M] = {};
    #pragma unroll 1
    for (int b = 0; b < blocks; ++b) {
        Q4Slice<Variant::packed4> s[R][M];
        #pragma unroll
        for (int r = 0; r < R; ++r) {
            #pragma unroll
            for (int m = 0; m < M; ++m) {
                const uint8_t *p = Joint || m == 0 ? base + ((b * R + r) * S + (Joint ? m : 0)) * tile : gbase + (b * R + r) * tile;
                s[r][m] = {read<U4, 16>(p + 128 * in + 16 * lane), read<U4, 16>(p + 512 + 16 * in)};
            }
        }
        #pragma unroll
        for (int r = 0; r < R; ++r) {
            #pragma unroll
            for (int m = 0; m < M; ++m) acc[r][m] = one(s[r][m], b, acc[r][m]);
        }
    }
    #pragma unroll
    for (int r = 0; r < R; ++r) {
        float v = reduce_row<q4_lanes>(acc[r][0]);
        if constexpr (Gated) { const float g = reduce_row<q4_lanes>(acc[r][1]); v *= g / (1.0f + __builtin_expf(-g)); }
        if (lane == 0 && row + 4 * r < rows) y[row + 4 * r] = v;
    }
#endif
}
}
static void ck(hipError_t e){ if(e){ printf("hip error %d\n",(int)e); exit(1);} }
template<class F> static double t(F f){ ck(hipDeviceSynchronize()); double best=1e9; for(int r=0;r<6;++r){ auto a=std::chrono::steady_clock::now(); for(int i=0;i<20;++i) f(i); ck(hipDeviceSynchronize()); double us=std::chrono::duration<double,std::micro>(std::chrono::steady_clock::now()-a).count()/20; if(us<best)best=us;} return best; }
int main(){
  const int rows=7680, k=2048, n=20; const size_t blocks=rows*(k/256); std::vector<uint8_t*> w(2*n), jw(n);
  for(auto&p:w){ ck(hipMalloc((void**)&p,blocks*144)); ck(hipMemset(p,0x35,blocks*144)); }
  for(auto&p:jw){ ck(hipMalloc((void**)&p,2*blocks*144+65536)); ck(hipMemset(p,0x35,2*blocks*144)); }
  float*x,*y; ck(hipMalloc((void**)&x,7680*4)); ck(hipMalloc((void**)&y,rows*4)); ck(hipMemset(x,0,7680*4));
  const double mb=2*blocks*144/1e6;
  double g=t([&](int i){ q4_gate_up<2048,Variant::packed4><<<rows/16/T_,128>>>(w[2*i%(2*n)],w[(2*i+1)%(2*n)],rows,x,y); });
  double p=t([&](int i){ q4_matvec_pair<2048,Variant::packed4><<<rows/32,128>>>(w[i],rows,x,y); });
  printf("gate/up %6.1f | pair %6.1f |",g,p);
  auto run=[&](auto R, auto MA){ constexpr int r=decltype(R)::value, a=decltype(MA)::value; const dim3 g((rows+16*r-1)/16/r), g7((2048+16*r-1)/16/r);
   double c=t([&](int i){ q4_run<2048,r,true,false,a><<<g,128>>>(w[2*i%(2*n)],w[(2*i+1)%(2*n)],rows,x,y); });
   double d=t([&](int i){ q4_run<2048,r,true,true,a><<<g,128>>>(nullptr,jw[i%n],rows,x,y); });
   double f=t([&](int i){ q4_run<2048,r,false,false,a><<<g,128>>>(nullptr,w[i],rows,x,y); });
   double k=t([&](int i){ q4_run<7680,r,false,false,a><<<g7,128>>>(nullptr,w[i],2048,x,y); });
   printf("  x%d %-8s gate/up runs %.0f joint %.0f | 7680x2048 %.0f | 2048x7680 %.0f\n",r,a==2?"planar":a?"swizzle":"plain",c,d,f,k); };
  #define I(n) std::integral_constant<int,n>{}
  printf("\n"); run(I(1),I(0)); run(I(1),I(1)); run(I(1),I(2)); run(I(2),I(0)); run(I(2),I(1)); run(I(2),I(2)); run(I(3),I(0)); run(I(3),I(1)); run(I(3),I(2)); run(I(4),I(2));
}
