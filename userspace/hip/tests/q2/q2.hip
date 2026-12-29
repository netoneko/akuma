#include <hip/hip_runtime.h>
#include <algorithm>
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <type_traits>
#ifdef __HIP_DEVICE_COMPILE__
#define MV_HAVE_FDOT2
#endif
#ifndef REST
#define REST nullptr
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

// Q2_0 (ternary weights, one FP16 factor per 64). Everything a wave reads is one run of memory. For each 1024 of K: two steps of
// q2_tiles x 512 bytes of codes, then q2_tiles x 128 bytes of factors. A tile is four rows; byte j of a word holds the codes
// (weight + 1) of those four rows for the same j of K, row r at bits 2r.
//
// The activation is int8 with a factor per 32, as in Q8_1. A dot with the whole byte gives S0 + 4 S1 + 16 S2 + 64 S3, S_r being the sums
// of the four rows, and the same with 6, 4 and 2 bits of it leaves out one row each: three masks a word and no shift. The rows
// come apart by subtraction, once per 32 of K.
constexpr int q2_chunk_k = 1024;
constexpr int q2_tiles   = 2;
constexpr int q2_chunk   = q2_tiles * (1024 + 128);
constexpr int q2_block   = 18;

// The stream of a wave. The packed form is exactly as large as the native one and takes its place, so a gate/up pair is in two parts:
// `rest` (null if there is one part) has the second half of the waves.
static __device__ __forceinline__ const uint8_t *q2_wave(const uint8_t *weights, const uint8_t *rest, int rows, size_t wave, int k) {
    const size_t half  = size_t(rows) / 8; // a pair has four rows to a wave
    const bool   upper = rest && wave >= half;
    return (upper ? rest : weights) + (upper ? wave - half : wave) * (k / q2_chunk_k) * q2_chunk;
}

// bytes of the staged activation: K codes and {factor, -factor * sum} for each 32
static __host__ __device__ constexpr int q2_x_bytes(int k) {
    return k + k / 32 * 8;
}

// Lane 4 n + q of a wave has the 32 of K at 256 (n / 2) + 64 q + 32 (n % 2) of a chunk: 64 consecutive bytes then hold something for each
// of four consecutive 64s of K, which is how mm_wmma reads them.
static __host__ __device__ constexpr int q2_lane(int b32) {
    return 4 * (2 * (b32 / 8) + b32 % 2) + b32 / 2 % 4;
}

// Word i of a lane's eight goes to i * 32 + lane of the chunk, so that the lanes of a wave read consecutive words of LDS.
__global__ __launch_bounds__(threads) void q2_quantize(const float *__restrict__ x, uint32_t *__restrict__ out, int k) {
    const int j = int(blockIdx.x) * threads + int(threadIdx.x);
    if (j >= k / 4) {
        return;
    }
    const F4 f = read<F4, 16>(x + 4 * j);
    float amax = fmaxf(fmaxf(fabsf(f[0]), fabsf(f[1])), fmaxf(fabsf(f[2]), fabsf(f[3])));
    amax = fmaxf(amax, __shfl_xor(amax, 1));
    amax = fmaxf(amax, __shfl_xor(amax, 2));
    amax = fmaxf(amax, __shfl_xor(amax, 4));
    const float d  = amax / 127.0f;
    const float id = d != 0.0f ? 1.0f / d : 0.0f;
    uint32_t word = 0;
    int      sum  = 0;
    #pragma unroll
    for (int i = 0; i < 4; ++i) {
        const int q = int(__builtin_rintf(f[i] * id));
        word |= uint32_t(q & 0xff) << (8 * i);
        sum  += q;
    }
    sum += __shfl_xor(sum, 1);
    sum += __shfl_xor(sum, 2);
    sum += __shfl_xor(sum, 4);
    const int lane = q2_lane(j % 256 / 8);
    out[(j & ~255) + 32 * (j % 8) + lane] = word;
    if (j % 8 == 0) {
        float *factors = reinterpret_cast<float *>(out + k / 4) + 2 * (j / 256 * 32 + lane);
        factors[0] = d;
        factors[1] = -d * float(sum);
    }
}

__device__ __forceinline__ int q2_dot(uint32_t x, uint32_t codes, int acc) {
    return __builtin_amdgcn_sudot4(true, x, false, codes, acc, false);
}

// y = W x, or silu(G x) * (U x) with up as the first tile and gate as the second
template<int K, int Threads, bool Gated>
__global__ __launch_bounds__(Threads) void q2_stream(const uint8_t *__restrict__ weights, const uint8_t *__restrict__ rest, int rows, const U4 *__restrict__ x,
                                                     float *__restrict__ y) {
#ifdef MV_HAVE_FDOT2
    __align__(16) __shared__ uint32_t lds[q2_x_bytes(K) / 4];
    constexpr int stage = q2_x_bytes(K) / 16;
    #pragma unroll
    for (int i = int(threadIdx.x); i < stage; i += Threads) {
        reinterpret_cast<U4 *>(lds)[i] = x[i];
    }
    lds_barrier();

    constexpr int rows_per_wave = Gated ? 4 : 8;
    const int wave = int(blockIdx.x) * (Threads / wave_size) + int(threadIdx.x) / wave_size;
    const int lane = int(threadIdx.x) % wave_size;
    if (wave * rows_per_wave >= rows) {
        return;
    }
    const float   *factors = reinterpret_cast<const float *>(lds + K / 4);
#ifdef UNI
    // one choice of the part for the workgroup keeps the base of the loads in scalar registers: 6 % of the kernel
    const uint8_t *stream  = q2_wave(weights, rest, rows, size_t(blockIdx.x) * (Threads / wave_size), K)
                           + size_t(threadIdx.x / wave_size) * (K / q2_chunk_k) * q2_chunk;
#elif defined(UNI2)
    const int      first   = int(blockIdx.x) * (Threads / wave_size);
    const bool     upper   = rest && first >= rows / 8;
    const uint8_t *part    = upper ? rest : weights;
    const uint8_t *stream  = part + size_t(wave - (upper ? rows / 8 : 0)) * (K / q2_chunk_k) * q2_chunk;
#elif defined(OLD)
    const uint8_t *stream  = weights + size_t(wave) * (K / q2_chunk_k) * q2_chunk;
#else
    const uint8_t *stream  = q2_wave(weights, rest, rows, wave, K);
#endif
    float acc[4 * q2_tiles] = {};
    #pragma unroll 1
    for (int c = 0; c < K / q2_chunk_k; ++c) {
        const uint8_t *chunk = stream + c * q2_chunk;
        U4 codes[2][q2_tiles];
        U2 scale[q2_tiles];
        #pragma unroll
        for (int s = 0; s < 2; ++s) {
            #pragma unroll
            for (int t = 0; t < q2_tiles; ++t) {
                codes[s][t] = read<U4, 16>(chunk + 512 * (s * q2_tiles + t) + 16 * lane);
            }
        }
        #pragma unroll
        for (int t = 0; t < q2_tiles; ++t) {
            scale[t] = read<U2, 8>(chunk + 1024 * q2_tiles + 128 * t + 8 * (lane / 8 * 4 + lane % 4));
        }
        int d[q2_tiles][4] = {};
        #pragma unroll
        for (int i = 0; i < 8; ++i) {
            const uint32_t xs = lds[256 * c + 32 * i + lane];
            #pragma unroll
            for (int t = 0; t < q2_tiles; ++t) {
                const uint32_t w = codes[i / 4][t][i % 4];
                d[t][0] = q2_dot(xs, w & 0x03030303u, d[t][0]);
                d[t][1] = q2_dot(xs, w & 0x0f0f0f0fu, d[t][1]);
                d[t][2] = q2_dot(xs, w & 0x3f3f3f3fu, d[t][2]);
                d[t][3] = q2_dot(xs, w,               d[t][3]);
            }
        }
        const float dx  = factors[2 * (32 * c + lane)];
        const float off = factors[2 * (32 * c + lane) + 1];
        const float dxs[4] = { dx, dx * 0.25f, dx * 0.0625f, dx * 0.015625f };
        #pragma unroll
        for (int t = 0; t < q2_tiles; ++t) {
            #pragma unroll
            for (int r = 0; r < 4; ++r) {
                const int   s   = r ? d[t][r] - d[t][r - 1] : d[t][0];
                const float dot = __builtin_fmaf(float(s), dxs[r], off);
                acc[4 * t + r]  = __builtin_fmaf(dot, fp16_bits(uint16_t(scale[t][r / 2] >> (16 * (r % 2)))), acc[4 * t + r]);
            }
        }
    }
    // sums over the lanes; lane % 8 ends up with row lane % 8
    #pragma unroll
    for (int n = 4; n >= 1; n /= 2) {
        const bool upper = lane & n;
        #pragma unroll
        for (int i = 0; i < n; ++i) {
            const float keep = upper ? acc[i + n] : acc[i];
            const float give = upper ? acc[i] : acc[i + n];
            acc[i] = keep + __shfl_xor(give, n);
        }
    }
    float sum = acc[0];
    sum += __shfl_xor(sum, 8);
    sum += __shfl_xor(sum, 16);
    const int row = wave * rows_per_wave + lane;
    if constexpr (Gated) {
        const float gate = __shfl_xor(sum, 4);
        if (lane < 4 && row < rows) {
            y[row] = gate / (1.0f + __builtin_expf(-gate)) * sum;
        }
    } else if (lane < 8 && row < rows) {
        y[row] = sum;
    }
#endif // MV_HAVE_FDOT2
}

// Native blocks to that layout (Pack) or back, one thread for a tile's 64 of K. For a pair `gate` is set and `rest` may be. The packed side
// has whole waves: rows past the end are zero in it.
template<bool Pack>
__global__ void q2_stream_blocks(uint8_t *__restrict__ w, uint8_t *__restrict__ gate, uint8_t *__restrict__ stream, uint8_t *__restrict__ rest,
                                 int rows, int k) {
    const size_t i      = size_t(blockIdx.x) * blockDim.x + threadIdx.x;
    const int    blocks = k / 64;
    const int    b      = i % blocks;
    const size_t tile   = i / blocks;
    const size_t wave   = tile / q2_tiles;
    const int    t      = tile % q2_tiles;
    const size_t first  = gate ? wave * 4 : tile * 4;
    if (first >= size_t(rows)) {
        return;
    }
    uint8_t *native = (gate && t ? gate : w) + (first * blocks + b) * q2_block;
    uint8_t *chunk  = const_cast<uint8_t *>(q2_wave(stream, rest, rows, wave, k)) + b / 16 * q2_chunk;
    const auto factor = [&](int r) { return chunk + 1024 * q2_tiles + 128 * t + 8 * (b % 16) + 2 * r; };
    const auto code   = [&](int n) { // two lanes of two steps of four words
        return chunk + 512 * (n / 4 % 2 * q2_tiles + t) + 16 * q2_lane(b % 16 * 2 + n / 8) + 4 * (n % 4);
    };
    uint32_t codes[16] = {}; // four of K each
    if constexpr (!Pack) {
        for (int n = 0; n < 16; ++n) {
            __builtin_memcpy(&codes[n], code(n), 4);
        }
    }
    for (int r = 0; r < 4 && first + r < size_t(rows); ++r) {
        uint8_t *row = native + size_t(r) * blocks * q2_block;
        if constexpr (Pack) {
            __builtin_memcpy(factor(r), row, 2);
        } else {
            __builtin_memcpy(row, factor(r), 2);
        }
        for (int n = 0; n < 16; ++n) {
            if constexpr (Pack) {
                const uint32_t q = row[2 + n];
                codes[n] |= ((q & 3) | (q >> 2 & 3) << 8 | (q >> 4 & 3) << 16 | (q >> 6 & 3) << 24) << (2 * r);
            } else {
                const uint32_t q = codes[n] >> (2 * r);
                row[2 + n] = uint8_t((q & 3) | (q >> 8 & 3) << 2 | (q >> 16 & 3) << 4 | (q >> 24 & 3) << 6);
            }
        }
    }
    if constexpr (Pack) {
        for (int n = 0; n < 16; ++n) {
            __builtin_memcpy(code(n), &codes[n], 4);
        }
    }
}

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

// The packed Q2_0 weights as mm_wmma wants them. Four threads share a tile of four rows, each with 16 of the 64 of K of a step.
struct MmQ2 {
    static constexpr int tile_rows = 256, tile_cols = 64;
    struct Raw {
        U4 codes[4]; // of a step each
        U4 factors[2];
    };
    const uint8_t *tile;    // where the thread's codes start, in the first chunk
    const uint8_t *factors;
    int            k_bytes;
    bool           live;

    __device__ __forceinline__ MmQ2(const uint8_t *stream, const uint8_t *rest, int k, int rows, int row0, int t, bool gated) {
        const int four  = t / 4;
        const int wave  = gated ? row0 / 4 + four % 32 : row0 / 8 + four / 2;
        const int which = gated ? four < 32 : four % 2;
        const uint8_t *first = q2_wave(stream, rest, rows, wave, k);
        tile    = first + 512 * (t / 2 % 2 * q2_tiles + which) + 64 * (t % 2);
        factors = first + 1024 * q2_tiles + 128 * which;
        live    = (gated ? wave * 4 : wave * 8 + 4 * which) < rows;
    }
    __device__ __forceinline__ void load(int k0, Raw &raw) const {
        if (!live) {
            return;
        }
        const int chunk = k0 / q2_chunk_k * q2_chunk;
        const int part  = k0 % q2_chunk_k / 256;
        #pragma unroll
        for (int q = 0; q < 4; ++q) {
            raw.codes[q] = read<U4, 16>(tile + chunk + 128 * part + 16 * q);
        }
        #pragma unroll
        for (int i = 0; i < 2; ++i) {
            raw.factors[i] = read<U4, 16>(factors + chunk + 32 * part + 16 * i);
        }
    }
    template<int q>
    __device__ __forceinline__ void step(const Raw &raw, int t, H8 *lds) const {
        const U4       codes = raw.codes[q];
        const uint32_t f0 = raw.factors[q / 2][q % 2 * 2], f1 = raw.factors[q / 2][q % 2 * 2 + 1];
        #pragma unroll
        for (int r = 0; r < 4; ++r) {
            // another row first in each of the tile's threads, so that they write to different banks
            const int      row = (r + t) % 4;
            const uint32_t two = (row & 2 ? f1 : f0) >> (16 * (row & 1));
            const _Float16 d   = __builtin_bit_cast(_Float16, uint16_t(two));
            #pragma unroll
            for (int e = 0; e < 2; ++e) {
                const H2 a = pair(codes[2 * e] << 8 >> (2 * row), d), b = pair(codes[2 * e] >> (2 * row), d);
                const H2 c = pair(codes[2 * e + 1] << 8 >> (2 * row), d), g = pair(codes[2 * e + 1] >> (2 * row), d);
                lds[mm_slot(t / 4 * 4 + row, t % 2 * 2 + t / 2 % 2, e)] = H8{a[0], a[1], b[0], b[1], c[0], c[1], g[0], g[1]};
            }
        }
    }
    __device__ __forceinline__ void unpack(const Raw &raw, int q, int t, H8 *lds) const {
        if (!live) {
            return;
        }
        switch (q) {
            case 0:  step<0>(raw, t, lds); break;
            case 1:  step<1>(raw, t, lds); break;
            case 2:  step<2>(raw, t, lds); break;
            default: step<3>(raw, t, lds); break;
        }
    }
    // Weights whose codes are in the low bits of the upper bytes. The FP16 of -1, 0, 1 and 2 end in a zero byte, and the code picks the
    // other one from a table.
    static __device__ __forceinline__ H2 pair(uint32_t q, _Float16 d) {
        const uint32_t bits = __builtin_amdgcn_perm(0u, 0x403c00bcu, (q & 0x03000300u) | 0x000c000cu);
        return __builtin_bit_cast(H2, bits) * H2{d, d};
    }
    static __device__ __forceinline__ H8 order(H8 x) {
        return __builtin_shufflevector(x, x, 0, 2, 1, 3, 4, 6, 5, 7);
    }
};

// Gated: lines 0-127 of a tile are rows of the gate, 128-255 the same rows of `weights` (up), and y gets
// SiLU(gate x) * (up x). The two products are never written: at 512 columns they are 31 MB of an LFM3 FFN.
template<class Weights, bool Gated>
__global__ __launch_bounds__(mm_threads) void mm_wmma(const uint8_t *__restrict__ weights, const uint8_t *__restrict__ gate,
                                                      const H8 *__restrict__ x, float *__restrict__ y, int k, int rows, int cols) {
#ifdef MV_HAVE_FDOT2
    constexpr int tile_rows_in = Weights::tile_rows; // rows x columns of a workgroup
    constexpr int tile_cols    = Weights::tile_cols;
    constexpr int wave_lines   = tile_rows_in / (mm_threads / wave_size); // rows of a wave
    constexpr int n_a = wave_lines / 16, n_b = tile_cols / 16;
    __shared__ H8 a_lds[tile_rows_in * mm_k / 8];
    __shared__ H8 b_lds[tile_cols * mm_k / 8];

    const int t      = threadIdx.x;
    const int lane   = t % 32;
    constexpr int tile_rows_out = Gated ? tile_rows_in / 2 : tile_rows_in;
    const int row0   = int(blockIdx.x) * tile_rows_out;
    const int col0   = int(blockIdx.y) * tile_cols;
    const int wrow0  = wave_lines * (t / 32); // in lines of the tile
    const Weights w(weights, gate, k, rows, row0, t, Gated);

    H8                    f[tile_cols / 32];
    typename Weights::Raw raw;
    // 128 consecutive bytes a column an instruction
    const int fcol = col0 + t / 8;
    const auto load_x = [&](int k0) {
        #pragma unroll
        for (int i = 0; i < tile_cols / 32; ++i) {
            if (fcol + 32 * i < cols) {
                f[i] = x[size_t(fcol + 32 * i) * (k / 8) + k0 / 8 + t % 8];
            }
        }
    };

    F8 acc[n_a][n_b] = {};
    load_x(0);
    w.load(0, raw);
    #pragma unroll 1
    for (int k0 = 0; k0 < k; k0 += mm_k) {
        w.unpack(raw, k0 / mm_k % 4, t, a_lds);
        #pragma unroll
        for (int i = 0; i < tile_cols / 32; ++i) {
            if (fcol + 32 * i < cols) {
                b_lds[mm_slot(t / 8 + 32 * i, (t % 8) / 2, t % 2)] = Weights::order(f[i]);
            }
        }
        // the next step's loads run under this step's matrix instructions
        if (k0 + mm_k < k) {
            load_x(k0 + mm_k);
            if ((k0 + mm_k) % block_k == 0) {
                w.load(k0 + mm_k, raw);
            }
        }
        lds_barrier();

        if (row0 + wrow0 % tile_rows_out < rows) {
            #pragma unroll 1
            for (int c = 0; c < mm_k / 16; ++c) {
                H16 a[n_a];
                #pragma unroll
                for (int i = 0; i < n_a; ++i) {
                    a[i].lo = a_lds[mm_slot(wrow0 + 16 * i + lane % 16, c, 0)];
                    a[i].hi = a_lds[mm_slot(wrow0 + 16 * i + lane % 16, c, 1)];
                }
                #pragma unroll
                for (int j = 0; j < n_b; ++j) {
                    if (col0 + 16 * j >= cols) {
                        break;
                    }
                    H16 b;
                    b.lo = b_lds[mm_slot(16 * j + lane % 16, c, 0)];
                    b.hi = b_lds[mm_slot(16 * j + lane % 16, c, 1)];
                    #pragma unroll
                    for (int i = 0; i < n_a; ++i) {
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
    static_assert(sizeof(a_lds) >= 16 * tile_rows_in * sizeof(float));
    // unrolled: a run-time index into acc would put all of it in private memory
    #pragma unroll
    for (int j = 0; j < n_b; ++j) {
        if (col0 + 16 * j >= cols) {
            break;
        }
        #pragma unroll
        for (int i = 0; i < n_a; ++i) {
            #pragma unroll
            for (int l = 0; l < 8; ++l) {
                out[(lane % 16) * tile_rows_in + wrow0 + 16 * i + 2 * l + lane / 16] = acc[i][j][l];
            }
        }
        lds_barrier();
        // whole lines again, a lane has four rows of a column at a time
        constexpr int per_col = tile_rows_out / 4;
        #pragma unroll
        for (int i = 0; i < 16 * per_col / mm_threads; ++i) {
            const int c = mm_threads / per_col * i + t / per_col;
            const int r = 4 * (t % per_col);
            if (col0 + 16 * j + c >= cols) {
                continue;
            }
            F4 v = *reinterpret_cast<const F4 *>(out + c * tile_rows_in + r);
            if constexpr (Gated) {
                const F4 u = *reinterpret_cast<const F4 *>(out + c * tile_rows_in + tile_rows_in / 2 + r);
                #pragma unroll
                for (int e = 0; e < 4; ++e) {
                    v[e] = v[e] / (1.0f + __builtin_expf(-v[e])) * u[e];
                }
            }
            mm_store(y + size_t(col0 + 16 * j + c) * rows + row0 + r, v, rows - row0 - r);
        }
        lds_barrier();
    }
#endif // MV_HAVE_FDOT2
}

}
#include <vector>
#include <cmath>
#include <cstring>
#ifndef GROUP
#define GROUP 128
#endif
#define CK(x) do { hipError_t e_ = (x); if (e_ != hipSuccess) { printf("%s: %s\n", #x, hipGetErrorString(e_)); exit(1); } } while (0)
static float half(uint16_t h) { _Float16 f; memcpy(&f, &h, 2); return float(f); }
template<int K, bool Gated> static void check(int rows) {
    const int nb = K / 64; const size_t bytes = size_t(rows) * nb * 18;
    std::vector<uint8_t> w[2]; std::vector<float> x(K), y(rows), ref(rows);
    for (int m = 0; m < 2; ++m) { w[m].resize(bytes); for (size_t b = 0; b < bytes / 18; ++b) { _Float16 d = _Float16((rand() % 1000 + 1) * 1e-4f); memcpy(&w[m][18 * b], &d, 2);
        for (int i = 2; i < 18; ++i) { int v = 0; for (int j = 0; j < 4; ++j) v |= rand() % 3 << 2 * j; w[m][18 * b + i] = v; } } }
    for (auto &v : x) v = (rand() % 2001 - 1000) * 1e-3f * (rand() % 50 ? 1 : 8);
    std::vector<float> qx(K);
    for (int i = 0; i < K; i += 32) { float a = 0; for (int j = 0; j < 32; ++j) a = fmaxf(a, fabsf(x[i + j])); float d = a / 127, id = 1 / d; for (int j = 0; j < 32; ++j) qx[i + j] = rintf(x[i + j] * id) * d; }
    auto row = [&](int m, int r) { double s = 0; for (int b = 0; b < nb; ++b) { const uint8_t *p = &w[m][(size_t(r) * nb + b) * 18]; uint16_t h; memcpy(&h, p, 2); double t = 0;
        for (int e = 0; e < 64; ++e) t += ((p[2 + e / 4] >> 2 * (e % 4) & 3) - 1) * double(qx[64 * b + e]); s += t * half(h); } return s; };
    for (int r = 0; r < rows; ++r) { double u = row(0, r); if (Gated) { double g = row(1, r); u *= g / (1 + exp(-g)); } ref[r] = u; }
    void *dw, *dg, *dp, *dx, *dq, *dy; const int waves = (rows + (Gated ? 3 : 7)) / (Gated ? 4 : 8); const size_t pb = size_t(waves) * (K / 1024) * q2_chunk;
    CK(hipMalloc(&dw, bytes)); CK(hipMalloc(&dg, bytes)); CK(hipMalloc(&dp, pb)); CK(hipMalloc(&dx, 4 * K)); CK(hipMalloc(&dq, q2_x_bytes(K))); CK(hipMalloc(&dy, 4 * rows));
    CK(hipMemcpy(dw, w[0].data(), bytes, hipMemcpyHostToDevice)); CK(hipMemcpy(dg, w[1].data(), bytes, hipMemcpyHostToDevice)); CK(hipMemcpy(dx, x.data(), 4 * K, hipMemcpyHostToDevice)); CK(hipMemset(dp, 0, pb));
    const size_t nt = size_t(waves) * 2 * nb;
    q2_stream_blocks<true><<<dim3((nt + 127) / 128), 128>>>((uint8_t *) dw, Gated ? (uint8_t *) dg : nullptr, (uint8_t *) dp, nullptr, rows, K);
    q2_quantize<<<dim3((K / 4 + 127) / 128), 128>>>((float *) dx, (uint32_t *) dq, K);
    q2_stream<K, GROUP, Gated><<<dim3((waves + GROUP / 32 - 1) / (GROUP / 32)), GROUP>>>((uint8_t *) dp, nullptr, rows, (U4 *) dq, (float *) dy);
    CK(hipDeviceSynchronize()); CK(hipMemcpy(y.data(), dy, 4 * rows, hipMemcpyDeviceToHost));
    double e = 0, n = 0; for (int r = 0; r < rows; ++r) { e += (y[r] - ref[r]) * (y[r] - ref[r]); n += double(ref[r]) * ref[r]; }
    printf("check K=%d rows=%d gated=%d nmse %.2e %s\n", K, rows, Gated, e / n, e / n < 1e-9 ? "OK" : "WRONG");
    for (void *p : {dw, dg, dp, dx, dq, dy}) CK(hipFree(p));
}
template<int K, bool Gated> static void speed(int rows, uint8_t *buf, size_t size, void *x, void *q, void *y, const char *name) {
    const int waves = (rows + (Gated ? 3 : 7)) / (Gated ? 4 : 8); const size_t pb = size_t(waves) * (K / 1024) * q2_chunk; const int slots = size / pb; const int n = pb > 100e6 ? 20 : 300;
    double best = 1e9;
    for (int rep = 0; rep < 4; ++rep) {
        CK(hipDeviceSynchronize()); auto t0 = std::chrono::steady_clock::now();
        for (int i = 0; i < n; ++i) q2_stream<K, GROUP, Gated><<<dim3((waves + GROUP / 32 - 1) / (GROUP / 32)), GROUP>>>(buf + size_t(i % slots) * pb, REST, rows, (U4 *) q, (float *) y);
        CK(hipDeviceSynchronize()); best = std::min(best, std::chrono::duration<double>(std::chrono::steady_clock::now() - t0).count() / n);
    }
    printf("%-26s waves %6d  %8.1f us  %6.1f GB/s\n", name, waves, best * 1e6, pb / best * 1e-9);
}
//M4-BEGIN
// Batched Q2_0 in 4 bits. V_WMMA_I32_16X16X16_IU4 does 1.9 times the products of the FP16 one, and a 2-bit code becomes a 4-bit weight with a
// shift and a mask, so a wave takes its weights from memory to the matrix instruction without LDS. The activation is int8 with a factor per
// 64, as high and low nibbles: two products of 4 bits, exact, and 16 times the first is added to the second.
#ifndef M4C
#define M4C 32
#endif
#ifndef M4W
#define M4W 4
#endif
constexpr int m4_cols = M4C;  // of a workgroup, in tiles of 16
constexpr int m4_waves = M4W;  // of a workgroup

using I8 = int32_t __attribute__((ext_vector_type(8)));
using I2 = int32_t __attribute__((ext_vector_type(2)));
using F2 = float   __attribute__((ext_vector_type(2)));

// Activations of 16 columns: for each 64 of K 1024 bytes, four parts (high nibbles of the first and the second 32, then the low ones) of 16
// bytes a column, and after all of them {factor, -factor * sum} for each 64 and column.
static __host__ __device__ constexpr size_t m4_x_bytes(int k, int cols) {
    return size_t(cols + 15) / 16 * (size_t(k) * 16 + size_t(k) / 64 * 128);
}

// a thread has four of K; word n of eight nibbles: K 8n + {0, 4, 1, 5, 2, 6, 3, 7}
__global__ __launch_bounds__(256) void m4_quantize(const float *__restrict__ x, uint8_t *__restrict__ out, int k, int cols) {
    const int t = threadIdx.x, m = t % 16;
    const size_t step = size_t(k) * 16 + size_t(k) / 64 * 128;
    #pragma unroll 1
    for (size_t i = size_t(blockIdx.x) * 16 + t / 16; i < size_t(cols + 15) / 16 * 16 * (k / 64); i += size_t(gridDim.x) * 16) {
        const int col = i / (k / 64), g = i % (k / 64);
        F4 f = {};
        if (col < cols) {
            f = read<F4, 16>(x + size_t(col) * k + 64 * g + 4 * m);
        }
        float amax = fmaxf(fmaxf(fabsf(f[0]), fabsf(f[1])), fmaxf(fabsf(f[2]), fabsf(f[3])));
        amax = fmaxf(amax, __shfl_xor(amax, 1));
        amax = fmaxf(amax, __shfl_xor(amax, 2));
        amax = fmaxf(amax, __shfl_xor(amax, 4));
        amax = fmaxf(amax, __shfl_xor(amax, 8));
        const float d  = amax / 127.0f;
        const float id = d != 0.0f ? 1.0f / d : 0.0f;
        uint32_t word = 0;
        int      sum  = 0;
        #pragma unroll
        for (int e = 0; e < 4; ++e) {
            const int q = int(__builtin_rintf(f[e] * id));
            word |= uint32_t(q & 0xff) << (8 * e);
            sum  += q;
        }
        sum += __shfl_xor(sum, 1);
        sum += __shfl_xor(sum, 2);
        sum += __shfl_xor(sum, 4);
        sum += __shfl_xor(sum, 8);
        const uint32_t next = __shfl_xor(word, 1);
        uint8_t *tile = out + size_t(col / 16) * step;
        if (m % 2 == 0) {
            const uint32_t hi = (word >> 4 & 0x0f0f0f0fu) | (next & 0xf0f0f0f0u);
            const uint32_t lo = (word & 0x0f0f0f0fu) | (next << 4 & 0xf0f0f0f0u);
            uint8_t *p = tile + size_t(g) * 1024 + 256 * (m / 8) + 16 * (col % 16) + 4 * (m / 2 % 4);
            __builtin_memcpy(p, &hi, 4);
            __builtin_memcpy(p + 512, &lo, 4);
        }
        if (m == 0) {
            float *p = reinterpret_cast<float *>(tile + size_t(k) * 16 + size_t(g) * 128 + 8 * (col % 16));
            p[0] = d;
            p[1] = -d * float(sum);
        }
    }
}

// `rows` is a multiple of 32. Gated: tile 0 of 16 rows is up, tile 1 gate, and y gets SiLU(gate x) * (up x). Otherwise the two are 32 rows of one matrix.
template<bool Gated>
__global__ __launch_bounds__(m4_waves * 32) void m4_wmma(const uint8_t *__restrict__ weights, const uint8_t *__restrict__ rest,
                                                         const uint8_t *__restrict__ x, float *__restrict__ y, int k, int rows, int cols) {
    constexpr int tiles = m4_cols / 16;
    const int lane = threadIdx.x % 32, wave = threadIdx.x / 32, line = lane % 16, four = line / 4, r = line % 4, odd = lane / 16;
    const int streams = rows / (Gated ? 4 : 8);
    const int stream0 = int(blockIdx.x) * m4_waves * 4;
    const int col0    = int(blockIdx.y) * m4_cols;
    if (stream0 + wave * 4 >= streams) {
        return;
    }
    const uint8_t *base = q2_wave(weights, rest, rows, stream0, k); // uniform
    const uint32_t stream_bytes = k / q2_chunk_k * q2_chunk;
    const size_t   x_step = size_t(k) * 16 + size_t(k) / 64 * 128;
    const uint8_t *x0 = x + size_t(col0 / 16) * x_step;
    const int      n_tiles = min(tiles, (cols - col0 + 15) / 16);

    // where a line's codes and the factors of four rows are, for tile i
    const auto stream_of = [&](int i, int f) { return wave * 4 + (Gated ? f : 2 * i + f / 2); };
    const auto which     = [&](int i, int f) { return Gated ? i : f % 2; };
    uint32_t codes_at[2], factors_at[2][4];
    #pragma unroll
    for (int i = 0; i < 2; ++i) {
        codes_at[i] = stream_of(i, four) * stream_bytes + 512 * which(i, four);
        #pragma unroll
        for (int f = 0; f < 4; ++f) {
            factors_at[i][f] = stream_of(i, f) * stream_bytes + 1024 * q2_tiles + 128 * which(i, f);
        }
    }
    struct Raw {
        U4 codes[2][4];
        U2 d[2][4];
        U4 x[tiles][4];
        F2 dx[tiles];
    } raw;
    // Each part of the next step is asked for as soon as this step has used it, into the same registers: two steps of everything do not fit.
    const auto load_codes = [&](int g) {
        const int b = g % 16;
        #pragma unroll
        for (int i = 0; i < 2; ++i) {
            #pragma unroll
            for (int s = 0; s < 4; ++s) {
                raw.codes[i][s] = read<U4, 16>(base + (codes_at[i] + g / 16 * q2_chunk + 1024 * (s % 2) + 16 * (4 * (2 * (b / 4) + s / 2) + b % 4)));
            }
        }
    };
    const auto load_factors = [&](int g) {
        #pragma unroll
        for (int i = 0; i < 2; ++i) {
            #pragma unroll
            for (int f = 0; f < 4; ++f) {
                raw.d[i][f] = read<U2, 8>(base + (factors_at[i][f] + g / 16 * q2_chunk + 8 * (g % 16)));
            }
        }
    };
    const auto load_x = [&](int g, int j) {
        const uint8_t *tile = x0 + j * x_step;
        #pragma unroll
        for (int p = 0; p < 4; ++p) {
            raw.x[j][p] = read<U4, 16>(tile + (uint32_t(g) * 1024 + 256 * p + 16 * line));
        }
        raw.dx[j] = read<F2, 8>(tile + (uint32_t(k) * 16 + uint32_t(g) * 128 + 8 * line));
    };

    F8 acc[2][tiles] = {};
    load_codes(0);
    load_factors(0);
    #pragma unroll
    for (int j = 0; j < tiles; ++j) {
        if (j < n_tiles) {
            load_x(0, j);
        }
    }
    #pragma unroll 1
    for (int g = 0; g < k / 64; ++g) {
        const bool more = g + 1 < k / 64;
        I2 a[2][4];
        #pragma unroll
        for (int i = 0; i < 2; ++i) {
            #pragma unroll
            for (int s = 0; s < 4; ++s) {
                #pragma unroll
                for (int e = 0; e < 2; ++e) {
                    const uint32_t u = raw.codes[i][s][2 * e] >> (2 * r) & 0x03030303u, v = raw.codes[i][s][2 * e + 1] >> (2 * r) & 0x03030303u;
                    a[i][s][e] = int32_t(u | v << 4);
                }
            }
        }
        if (more) {
            load_codes(g + 1);
        }
        #pragma unroll
        for (int j = 0; j < tiles; ++j) {
            if (j >= n_tiles) {
                break;
            }
            I8 dot[2] = {};
            #pragma unroll
            for (int half = 0; half < 2; ++half) {
                #pragma unroll
                for (int s = 0; s < 4; ++s) {
                    const U4 w = raw.x[j][2 * half + s / 2];
                    const I2 b = {int32_t(w[s % 2 * 2]), int32_t(w[s % 2 * 2 + 1])};
                    #pragma unroll
                    for (int i = 0; i < 2; ++i) {
                        dot[i] = half == 0 ? __builtin_amdgcn_wmma_i32_16x16x16_iu4_w32(false, a[i][s], true, b, dot[i], false)
                                           : __builtin_amdgcn_wmma_i32_16x16x16_iu4_w32(false, a[i][s], false, b, dot[i], false);
                    }
                }
                if (half == 0) {
                    dot[0] <<= 4;
                    dot[1] <<= 4;
                }
            }
            #pragma unroll
            for (int i = 0; i < 2; ++i) {
                #pragma unroll
                for (int l = 0; l < 8; ++l) {
                    const uint32_t two = raw.d[i][l / 2][l % 2];
                    const _Float16 d   = __builtin_bit_cast(_Float16, uint16_t(odd ? two >> 16 : two));
                    acc[i][j][l] = __builtin_fmaf(__builtin_fmaf(float(dot[i][l]), raw.dx[j][0], raw.dx[j][1]), float(d), acc[i][j][l]);
                }
            }
            if (more) {
                load_x(g + 1, j);
            }
        }
        if (more) {
            load_factors(g + 1);
        }
    }

    // a lane has every other row of a tile; trade with the other half of the wave for eight in a row
    const int row0 = stream0 * (Gated ? 4 : 8) + wave * (Gated ? 16 : 32);
    #pragma unroll
    for (int j = 0; j < tiles; ++j) {
        if (j >= n_tiles) {
            break;
        }
        F8 out[2];
        #pragma unroll
        for (int i = 0; i < 2; ++i) {
            #pragma unroll
            for (int l = 0; l < 4; ++l) {
                const float mine = odd ? acc[i][j][l + 4] : acc[i][j][l], other = __shfl_xor(odd ? acc[i][j][l] : acc[i][j][l + 4], 16);
                out[i][2 * l]     = odd ? other : mine;
                out[i][2 * l + 1] = odd ? mine : other;
            }
        }
        const int col = col0 + 16 * j + line;
        if (col >= cols) {
            continue;
        }
        float *to = y + size_t(col) * rows + row0 + 8 * odd;
        if constexpr (Gated) {
            #pragma unroll
            for (int l = 0; l < 8; ++l) {
                out[0][l] = out[1][l] / (1.0f + __builtin_expf(-out[1][l])) * out[0][l];
            }
        }
        #pragma unroll
        for (int i = 0; i < (Gated ? 1 : 2); ++i) {
            __builtin_memcpy(to + 16 * i, &out[i], 32);
        }
    }
}
//M4-END
template<bool Gated> static void mm_check(int K, int rows, int cols) {
    const int nb = K / 64; const size_t bytes = size_t(rows) * nb * 18;
    std::vector<uint8_t> w[2]; std::vector<float> x(size_t(K) * cols), y(size_t(rows) * cols);
    for (int m = 0; m < 2; ++m) { w[m].resize(bytes); for (size_t b = 0; b < bytes / 18; ++b) { _Float16 d = _Float16((rand() % 1000 + 1) * 1e-4f); memcpy(&w[m][18 * b], &d, 2);
        for (int i = 2; i < 18; ++i) { int v = 0; for (int j = 0; j < 4; ++j) v |= rand() % 3 << 2 * j; w[m][18 * b + i] = v; } } }
    for (auto &v : x) v = float(_Float16((rand() % 2001 - 1000) * 1e-3f));
    void *dw, *dg, *dp, *dx, *dh, *dy; const int waves = (rows + (Gated ? 3 : 7)) / (Gated ? 4 : 8); const size_t pb = size_t(waves) * (K / 1024) * q2_chunk;
    CK(hipMalloc(&dw, bytes)); CK(hipMalloc(&dg, bytes)); CK(hipMalloc(&dp, pb)); CK(hipMalloc(&dx, 4 * x.size())); CK(hipMalloc(&dh, 2 * x.size())); CK(hipMalloc(&dy, 4 * y.size()));
    CK(hipMemcpy(dw, w[0].data(), bytes, hipMemcpyHostToDevice)); CK(hipMemcpy(dg, w[1].data(), bytes, hipMemcpyHostToDevice)); CK(hipMemcpy(dx, x.data(), 4 * x.size(), hipMemcpyHostToDevice)); CK(hipMemset(dp, 0, pb));
    q2_stream_blocks<true><<<dim3((size_t(waves) * 2 * nb + 127) / 128), 128>>>((uint8_t *) dw, Gated ? (uint8_t *) dg : nullptr, (uint8_t *) dp, nullptr, rows, K);
    mm_half<<<dim3(16), 256>>>((float *) dx, (H8 *) dh, x.size() / 8);
    const int tr = MmQ2::tile_rows / (Gated ? 2 : 1);
    mm_wmma<MmQ2, Gated><<<dim3((rows + tr - 1) / tr, (cols + MmQ2::tile_cols - 1) / MmQ2::tile_cols), 256>>>((uint8_t *) dp, nullptr, (H8 *) dh, (float *) dy, K, rows, cols);
    CK(hipDeviceSynchronize()); CK(hipMemcpy(y.data(), dy, 4 * y.size(), hipMemcpyDeviceToHost));
    double e = 0, n = 0; for (int i = 0; i < 1500; ++i) { const int r = i < 8 ? rows - 1 - i : rand() % rows, c = i % cols; double u[2];
        for (int m = 0; m < 2; ++m) { double s = 0; for (int b = 0; b < nb; ++b) { const uint8_t *p = &w[m][(size_t(r) * nb + b) * 18]; uint16_t h; memcpy(&h, p, 2); double t = 0;
            for (int q = 0; q < 64; ++q) t += ((p[2 + q / 4] >> 2 * (q % 4) & 3) - 1) * double(x[size_t(c) * K + 64 * b + q]); s += t * half(h); } u[m] = s; }
        const double ref = Gated ? u[1] / (1 + exp(-u[1])) * u[0] : u[0], v = y[size_t(c) * rows + r]; e += (v - ref) * (v - ref); n += ref * ref; }
    printf("mm check K=%d rows=%d cols=%d gated=%d nmse %.2e %s\n", K, rows, cols, Gated, e / n, e / n < 1e-6 ? "OK" : "WRONG");
    for (void *p : {dw, dg, dp, dx, dh, dy}) CK(hipFree(p));
}
template<bool Gated> static void mm_speed(int K, int rows, int cols, uint8_t *buf, size_t size, void *h, void *y, const char *name) {
    const size_t pb = size_t(rows) * K / 64 * 18 * (Gated ? 2 : 1); const int slots = size / pb, tr = MmQ2::tile_rows / (Gated ? 2 : 1), n = 6; double best = 1e9;
    for (int rep = 0; rep < 3; ++rep) { CK(hipDeviceSynchronize()); auto t0 = std::chrono::steady_clock::now();
        for (int i = 0; i < n; ++i) mm_wmma<MmQ2, Gated><<<dim3((rows + tr - 1) / tr, (cols + MmQ2::tile_cols - 1) / MmQ2::tile_cols), 256>>>(buf + size_t(i % slots) * pb, nullptr, (H8 *) h, (float *) y, K, rows, cols);
        CK(hipDeviceSynchronize()); best = std::min(best, std::chrono::duration<double>(std::chrono::steady_clock::now() - t0).count() / n); }
    printf("%-16s cols %4d %9.1f us  %5.2f TMAC/s\n", name, cols, best * 1e6, double(K) * rows * cols * (Gated ? 2 : 1) / best * 1e-12);
}
template<bool Gated> static dim3 m4_grid(int rows, int cols) { const int r = m4_waves * (Gated ? 16 : 32); return dim3((rows + r - 1) / r, (cols + m4_cols - 1) / m4_cols); }
template<bool Gated> static void m4_check(int K, int rows, int cols) {
    const int nb = K / 64; const size_t bytes = size_t(rows) * nb * 18;
    std::vector<uint8_t> w[2]; std::vector<float> x(size_t(K) * cols), y(size_t(rows) * cols);
    for (int m = 0; m < 2; ++m) { w[m].resize(bytes); for (size_t b = 0; b < bytes / 18; ++b) { _Float16 d = _Float16((rand() % 1000 + 1) * 1e-4f); memcpy(&w[m][18 * b], &d, 2);
        for (int i = 2; i < 18; ++i) { int v = 0; for (int j = 0; j < 4; ++j) v |= rand() % 3 << 2 * j; w[m][18 * b + i] = v; } } }
    for (auto &v : x) v = (rand() % 2001 - 1000) * 1e-3f;
    void *dw, *dg, *dp, *dx, *dh, *dy; const int waves = rows / (Gated ? 4 : 8); const size_t pb = size_t(waves) * (K / 1024) * q2_chunk;
    CK(hipMalloc(&dw, bytes)); CK(hipMalloc(&dg, bytes)); CK(hipMalloc(&dp, pb)); CK(hipMalloc(&dx, 4 * x.size())); CK(hipMalloc(&dh, m4_x_bytes(K, cols))); CK(hipMalloc(&dy, 4 * y.size()));
    CK(hipMemcpy(dw, w[0].data(), bytes, hipMemcpyHostToDevice)); CK(hipMemcpy(dg, w[1].data(), bytes, hipMemcpyHostToDevice)); CK(hipMemcpy(dx, x.data(), 4 * x.size(), hipMemcpyHostToDevice));
    q2_stream_blocks<true><<<dim3((size_t(waves) * 2 * nb + 127) / 128), 128>>>((uint8_t *) dw, Gated ? (uint8_t *) dg : nullptr, (uint8_t *) dp, nullptr, rows, K);
    m4_quantize<<<dim3(16), 256>>>((float *) dx, (uint8_t *) dh, K, cols);
    m4_wmma<Gated><<<m4_grid<Gated>(rows, cols), m4_waves * 32>>>((uint8_t *) dp, nullptr, (uint8_t *) dh, (float *) dy, K, rows, cols);
    CK(hipDeviceSynchronize()); CK(hipMemcpy(y.data(), dy, 4 * y.size(), hipMemcpyDeviceToHost));
    double e = 0, n = 0; for (int i = 0; i < 1500; ++i) { const int r = i < 8 ? rows - 1 - i : rand() % rows, c = i % cols; double u[2];
        for (int m = 0; m < 2; ++m) { double s = 0; for (int b = 0; b < nb; ++b) { const uint8_t *p = &w[m][(size_t(r) * nb + b) * 18]; uint16_t h; memcpy(&h, p, 2); double t = 0;
            for (int q = 0; q < 64; ++q) t += ((p[2 + q / 4] >> 2 * (q % 4) & 3) - 1) * double(x[size_t(c) * K + 64 * b + q]); s += t * half(h); } u[m] = s; }
        const double ref = Gated ? u[1] / (1 + exp(-u[1])) * u[0] : u[0], v = y[size_t(c) * rows + r]; e += (v - ref) * (v - ref); n += ref * ref; }
    printf("m4 check K=%d rows=%d cols=%d gated=%d nmse %.2e %s\n", K, rows, cols, Gated, e / n, e / n < 5e-5 ? "OK" : "WRONG");
    for (void *p : {dw, dg, dp, dx, dh, dy}) CK(hipFree(p));
}
template<bool Gated> static void m4_speed(int K, int rows, int cols, uint8_t *buf, size_t size, void *h, void *y, const char *name) {
    const size_t pb = size_t(rows) * K / 64 * 18 * (Gated ? 2 : 1); const int slots = size / pb, n = 6; double best = 1e9;
    for (int rep = 0; rep < 3; ++rep) { CK(hipDeviceSynchronize()); auto t0 = std::chrono::steady_clock::now();
        for (int i = 0; i < n; ++i) m4_wmma<Gated><<<m4_grid<Gated>(rows, cols), m4_waves * 32>>>(buf + size_t(i % slots) * pb, nullptr, (uint8_t *) h, (float *) y, K, rows, cols);
        CK(hipDeviceSynchronize()); best = std::min(best, std::chrono::duration<double>(std::chrono::steady_clock::now() - t0).count() / n); }
    printf("%-16s cols %4d %9.1f us  %5.2f TMAC/s\n", name, cols, best * 1e6, double(K) * rows * cols * (Gated ? 2 : 1) / best * 1e-12);
}
int main() {
#if !defined(NO_LOAD) && !defined(NO_MATH)
    check<4096, false>(1024); check<4096, true>(1022); check<12288, false>(509); check<5120, false>(48); check<17408, false>(64); check<6144, false>(77);
#endif
#ifdef MM
#ifdef M4
    m4_check<false>(4096, 1024, 64); m4_check<true>(4096, 1024, 70); m4_check<false>(12288, 512, 5); m4_check<false>(17408, 320, 33); m4_check<true>(5120, 256, 16);
    {   const size_t size = 330000000; uint8_t *buf; void *h, *yy; CK(hipMalloc((void **) &buf, size)); CK(hipMemset(buf, 0x15, size)); CK(hipMalloc(&h, m4_x_bytes(17408, 512))); CK(hipMemset(h, 0, m4_x_bytes(17408, 512))); CK(hipMalloc(&yy, size_t(4) * 17408 * 512));
        for (int c : {8, 16, 32, 64, 256, 512}) m4_speed<true>(4096, 12288, c, buf, size, h, yy, "9B gate/up");
        for (int c : {16, 32, 64, 512}) m4_speed<false>(12288, 4096, c, buf, size, h, yy, "9B down");
        for (int c : {16, 512}) m4_speed<false>(4096, 4096, c, buf, size, h, yy, "9B 4096x4096");
        auto t0 = std::chrono::steady_clock::now(); for (int i = 0; i < 100; ++i) m4_quantize<<<dim3(64), 256>>>((float *) yy, (uint8_t *) h, 4096, 512); CK(hipDeviceSynchronize());
        printf("quantize 4096 x 512 %.1f us\n", std::chrono::duration<double>(std::chrono::steady_clock::now() - t0).count() * 1e4); return 0; }
#endif
    mm_check<false>(4096, 1024, 64); mm_check<true>(4096, 1022, 70); mm_check<false>(12288, 509, 5); mm_check<false>(17408, 300, 33);
#endif
    const size_t size = 330000000; uint8_t *buf; void *x, *q, *y; CK(hipMalloc((void **) &buf, size)); CK(hipMalloc(&x, 4 * 17408)); CK(hipMalloc(&q, q2_x_bytes(17408))); CK(hipMalloc(&y, 1 << 20));
    CK(hipMemset(buf, 0x15, size)); CK(hipMemset(x, 0, 4 * 17408)); CK(hipMemset(q, 0, q2_x_bytes(17408)));
#ifdef MM
    void *h, *yy; CK(hipMalloc(&h, size_t(2) * 17408 * 512)); CK(hipMalloc(&yy, size_t(4) * 17408 * 512)); CK(hipMemset(h, 0, size_t(2) * 17408 * 512));
    for (int c : {2, 8, 16, 32, 64, 256, 512}) mm_speed<true>(4096, 12288, c, buf, size, h, yy, "9B gate/up");
    for (int c : {2, 16, 64, 512}) mm_speed<false>(12288, 4096, c, buf, size, h, yy, "9B down");
    for (int c : {16, 512}) mm_speed<false>(4096, 4096, c, buf, size, h, yy, "9B 4096x4096");
    return 0;
#endif
#ifdef OFFS
    for (int off : {0, 32, 64, 128, 256, 512, 1024, 2048, 0}) { printf("offset %d\n", off);
        speed<4096, true>(12288, buf + off, size - 4096, x, q, y, "9B gate/up"); speed<12288, false>(4096, buf + off, size - 4096, x, q, y, "9B down"); }
    return 0;
#endif
    speed<4096, true>(12288, buf, size, x, q, y, "9B gate/up"); speed<12288, false>(4096, buf, size, x, q, y, "9B down");
    speed<4096, false>(8192, buf, size, x, q, y, "9B qkv"); speed<4096, false>(4096, buf, size, x, q, y, "9B 4096x4096"); speed<4096, false>(1024, buf, size, x, q, y, "9B k, v");
    speed<4096, false>(248320, buf, size, x, q, y, "9B output");
    speed<5120, true>(17408, buf, size, x, q, y, "27B gate/up"); speed<17408, false>(5120, buf, size, x, q, y, "27B down");
    auto t0 = std::chrono::steady_clock::now(); for (int i = 0; i < 1000; ++i) q2_quantize<<<dim3(8), 128>>>((float *) x, (uint32_t *) q, 4096); CK(hipDeviceSynchronize());
    printf("quantize 4096 %.2f us\n", std::chrono::duration<double>(std::chrono::steady_clock::now() - t0).count() * 1e3);
}
