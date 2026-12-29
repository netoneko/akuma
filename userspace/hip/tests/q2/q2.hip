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

// bytes of the staged activation: K codes and {factor, -factor * sum} for each 32
static __host__ __device__ constexpr int q2_x_bytes(int k) {
    return k + k / 32 * 8;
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
    out[(j & ~255) + 32 * (j % 8) + j % 256 / 8] = word;
    if (j % 8 == 0) {
        float *factors = reinterpret_cast<float *>(out + k / 4) + 2 * (j / 8);
        factors[0] = d;
        factors[1] = -d * float(sum);
    }
}

__device__ __forceinline__ int q2_dot(uint32_t x, uint32_t codes, int acc) {
    return __builtin_amdgcn_sudot4(true, x, false, codes, acc, false);
}

// y = W x, or silu(G x) * (U x) with up as the first tile and gate as the second
template<int K, int Threads, bool Gated>
__global__ __launch_bounds__(Threads) void q2_stream(const uint8_t *__restrict__ weights, int rows, const U4 *__restrict__ x,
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
    const uint8_t *stream  = weights + size_t(wave) * (K / q2_chunk_k) * q2_chunk;
    float acc[4 * q2_tiles] = {};
    #pragma unroll 1
    for (int c = 0; c < K / q2_chunk_k; ++c) {
        const uint8_t *chunk = stream + c * q2_chunk;
        U4 codes[2][q2_tiles];
        U2 scale[q2_tiles];
#ifdef NO_LOAD
        #pragma unroll
        for (int t = 0; t < q2_tiles; ++t) {
            for (int s = 0; s < 2; ++s) { for (int i = 0; i < 4; ++i) { codes[s][t][i] = uint32_t(lane * 77 + c + i + s * 9) * (t + 3u); } }
            scale[t] = U2{uint32_t(c + lane), uint32_t(t + lane)};
            asm volatile("" : "+v"(scale[t]), "+v"(codes[0][t]), "+v"(codes[1][t]));
        }
#else
        #pragma unroll
        for (int s = 0; s < 2; ++s) {
            #pragma unroll
            for (int t = 0; t < q2_tiles; ++t) {
                codes[s][t] = read<U4, 16>(chunk + 512 * (s * q2_tiles + t) + 16 * lane);
            }
        }
        #pragma unroll
        for (int t = 0; t < q2_tiles; ++t) {
            scale[t] = read<U2, 8>(chunk + 1024 * q2_tiles + 128 * t + 8 * (lane / 2));
        }
#endif
#ifdef NO_MATH
        #pragma unroll
        for (int t = 0; t < q2_tiles; ++t) {
            const U4 a = codes[0][t] ^ codes[1][t];
            acc[4 * t] = __builtin_bit_cast(float, __builtin_bit_cast(uint32_t, acc[4 * t]) ^ a[0] ^ a[1] ^ a[2] ^ a[3] ^ scale[t][0] ^ scale[t][1]);
        }
#else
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
#endif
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

// Native blocks to that layout, one thread for a tile's 64 of K. Rows past the end are zero.
__global__ void q2_stream_blocks(const uint8_t *__restrict__ w, const uint8_t *__restrict__ gate, uint8_t *__restrict__ dst, int rows, int k) {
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
    const uint8_t *src   = gate && t ? gate : w;
    uint8_t       *chunk = dst + (wave * (k / q2_chunk_k) + b / 16) * q2_chunk;
    uint32_t codes[16] = {}; // four of K each
    for (int r = 0; r < 4; ++r) {
        if (first + r >= size_t(rows)) {
            break;
        }
        const uint8_t *in = src + ((first + r) * blocks + b) * q2_block;
        __builtin_memcpy(chunk + 1024 * q2_tiles + 128 * t + 8 * (b % 16) + 2 * r, in, 2);
        for (int n = 0; n < 16; ++n) {
            const uint32_t q = in[2 + n];
            codes[n] |= ((q & 3) | (q >> 2 & 3) << 8 | (q >> 4 & 3) << 16 | (q >> 6 & 3) << 24) << (2 * r);
        }
    }
    for (int n = 0; n < 16; ++n) { // two lanes of two steps of four words
        const int lane = b % 16 * 2 + n / 8;
        __builtin_memcpy(chunk + 512 * (n / 4 % 2 * q2_tiles + t) + 16 * lane + 4 * (n % 4), &codes[n], 4);
    }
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
    q2_stream_blocks<<<dim3((nt + 127) / 128), 128>>>((uint8_t *) dw, Gated ? (uint8_t *) dg : nullptr, (uint8_t *) dp, rows, K);
    q2_quantize<<<dim3((K / 4 + 127) / 128), 128>>>((float *) dx, (uint32_t *) dq, K);
    q2_stream<K, GROUP, Gated><<<dim3((waves + GROUP / 32 - 1) / (GROUP / 32)), GROUP>>>((uint8_t *) dp, rows, (U4 *) dq, (float *) dy);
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
        for (int i = 0; i < n; ++i) q2_stream<K, GROUP, Gated><<<dim3((waves + GROUP / 32 - 1) / (GROUP / 32)), GROUP>>>(buf + size_t(i % slots) * pb, rows, (U4 *) q, (float *) y);
        CK(hipDeviceSynchronize()); best = std::min(best, std::chrono::duration<double>(std::chrono::steady_clock::now() - t0).count() / n);
    }
    printf("%-26s waves %6d  %8.1f us  %6.1f GB/s\n", name, waves, best * 1e6, pb / best * 1e-9);
}
int main() {
#if !defined(NO_LOAD) && !defined(NO_MATH)
    check<4096, false>(1024); check<4096, true>(1022); check<12288, false>(509); check<5120, false>(48); check<17408, false>(64); check<6144, false>(77);
#endif
    const size_t size = 330000000; uint8_t *buf; void *x, *q, *y; CK(hipMalloc((void **) &buf, size)); CK(hipMalloc(&x, 4 * 17408)); CK(hipMalloc(&q, q2_x_bytes(17408))); CK(hipMalloc(&y, 1 << 20));
    CK(hipMemset(buf, 0x15, size)); CK(hipMemset(x, 0, 4 * 17408)); CK(hipMemset(q, 0, q2_x_bytes(17408)));
    speed<4096, true>(12288, buf, size, x, q, y, "9B gate/up"); speed<12288, false>(4096, buf, size, x, q, y, "9B down");
    speed<4096, false>(8192, buf, size, x, q, y, "9B qkv"); speed<4096, false>(4096, buf, size, x, q, y, "9B 4096x4096"); speed<4096, false>(1024, buf, size, x, q, y, "9B k, v");
    speed<4096, false>(248320, buf, size, x, q, y, "9B output");
    speed<5120, true>(17408, buf, size, x, q, y, "27B gate/up"); speed<17408, false>(5120, buf, size, x, q, y, "27B down");
    auto t0 = std::chrono::steady_clock::now(); for (int i = 0; i < 1000; ++i) q2_quantize<<<dim3(8), 128>>>((float *) x, (uint32_t *) q, 4096); CK(hipDeviceSynchronize());
    printf("quantize 4096 %.2f us\n", std::chrono::duration<double>(std::chrono::steady_clock::now() - t0).count() * 1e3);
}
