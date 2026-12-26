// Decode mat-vec (one f32 activation column) for ggml's Q4_K and Q6_K weights, for the
// Radeon 840M (gfx1153), with a harness that checks every LFM3-1.7B shape against a CPU
// reference and reports GB/s.
//   kqmv [iterations]
//
// The kernels follow the structure of llama.cpp's Vulkan mat-vec shaders
// (ggml/src/ggml-vulkan/vulkan-shaders/mul_mat_vec_q4_k.comp, mul_mat_vec_q6_k.comp; MIT, the
// ggml authors): 16 lanes share a 256-weight superblock, each lane takes 16 weights, the
// activations stay f32 (no q8_1 pass), nibbles become floats with one conversion each, and R
// rows per workgroup share the activation loads. The reference dequantizers follow ggml's
// dequantize_row_q4_K / dequantize_row_q6_K (ggml-quants.c, MIT).
#include <hip/hip_runtime.h>
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define QK 256
#define Q4K_BYTES 144  // half d, half dmin, scales[12], qs[128]
#define Q6K_BYTES 210  // ql[128], qh[64], scales[16] (int8), half d

static __device__ __forceinline__ float b0(uint32_t v) { return (float)(v & 0xff); }
static __device__ __forceinline__ float b1(uint32_t v) { return (float)((v >> 8) & 0xff); }
static __device__ __forceinline__ float b2(uint32_t v) { return (float)((v >> 16) & 0xff); }
static __device__ __forceinline__ float b3(uint32_t v) { return (float)(v >> 24); }
static __device__ __forceinline__ float dot4(float4 y, uint32_t q) {
    return fmaf(y.x, b0(q), fmaf(y.y, b1(q), fmaf(y.z, b2(q), y.w * b3(q))));
}
static __device__ __forceinline__ float hsum(float4 v) { return (v.x + v.y) + (v.z + v.w); }
static __device__ __forceinline__ float f16(const uint8_t *p) { return (float)*(const _Float16 *)p; }

// Sum over the workgroup; lane 0 of wave 0 ends up with it. W is 32 or 64 (wave32).
template <int W, int R>
static __device__ __forceinline__ void reduce_store(float (&t)[R], float *dst, int first_row, int nrows) {
    __shared__ float part[W / 32][R];
#pragma unroll
    for (int n = 0; n < R; n++) {
#pragma unroll
        for (int o = 16; o > 0; o >>= 1) t[n] += __shfl_xor(t[n], o, 32);
    }
    if (W > 32) {
        if ((threadIdx.x & 31) == 0) {
#pragma unroll
            for (int n = 0; n < R; n++) part[threadIdx.x >> 5][n] = t[n];
        }
        __syncthreads();
        if (threadIdx.x == 0) {
#pragma unroll
            for (int n = 0; n < R; n++) {
                float s = 0;
#pragma unroll
                for (int w = 0; w < W / 32; w++) s += part[w][n];
                t[n] = s;
            }
        }
    }
    if (threadIdx.x == 0) {
#pragma unroll
        for (int n = 0; n < R; n++)
            if (first_row + n < nrows) dst[first_row + n] = t[n];
    }
}

template <int W, int R>
__global__ __launch_bounds__(W) void mv_q4k(const uint8_t *__restrict__ x, const float *__restrict__ y, float *__restrict__ dst,
                                            int ncols, int nrows) {
    const int nb = ncols / QK;
    const size_t row_bytes = (size_t)nb * Q4K_BYTES;
    const int first_row = blockIdx.x * R;
    const int tid = threadIdx.x, itid = tid & 15, ix = tid >> 4;
    const int il = itid >> 2, ir = itid & 3;
    const int v_im = il >> 1, v_in = il & 1;
    const int l0 = 4 * (2 * ir + v_in);
    const int q_offset = 32 * v_im + l0, y_offset = 64 * v_im + l0;
    float t[R];
#pragma unroll
    for (int n = 0; n < R; n++) t[n] = 0;
    for (int i = ix; i < nb; i += W / 16) {
        const float *yb = y + (size_t)i * QK + y_offset;
        const float4 y10 = *(const float4 *)(yb), y132 = *(const float4 *)(yb + 32);
        const float4 y20 = *(const float4 *)(yb + 128), y232 = *(const float4 *)(yb + 160);
        const float m10 = hsum(y10), m132 = hsum(y132), m20 = hsum(y20), m232 = hsum(y232);
#pragma unroll
        for (int n = 0; n < R; n++) {
            const int row = first_row + n < nrows ? first_row + n : nrows - 1;
            const uint8_t *b = x + row * row_bytes + (size_t)i * Q4K_BYTES;
            const float d = f16(b), dmin = f16(b + 2);
            const uint16_t *sc16 = (const uint16_t *)(b + 4);
            const uint32_t s0 = sc16[v_im], s4 = sc16[v_im + 2], s8 = sc16[v_im + 4];
            const uint32_t *qs = (const uint32_t *)(b + 16);
            const uint32_t qa = qs[q_offset / 4], qb = qs[q_offset / 4 + 16];
            const uint32_t s04 = (s4 << 16) | s0;
            const uint32_t lo = s04 & 0x3f3f3f3f;                                     // sc0 sc1 | min0 min1
            const uint32_t hi = (((s8 << 12) | s8) & 0x0f0f0f0f) | ((s04 & 0xc0c0c0c0) >> 2);  // sc4 sc5 | min4 min5
            const float sx = dot4(y10, qa & 0x0f0f0f0f), sy = dot4(y132, (qa >> 4) & 0x0f0f0f0f);
            const float sz = dot4(y20, qb & 0x0f0f0f0f), sw = dot4(y232, (qb >> 4) & 0x0f0f0f0f);
            const float smin = fmaf(m10, b2(lo), fmaf(m132, b3(lo), fmaf(m20, b2(hi), m232 * b3(hi))));
            const float sum = fmaf(sx, b0(lo), fmaf(sy, b1(lo), fmaf(sz, b0(hi), sw * b1(hi))));
            t[n] = fmaf(d, sum, fmaf(-dmin, smin, t[n]));
        }
    }
    reduce_store<W, R>(t, dst, first_row, nrows);
}

template <int W, int R>
__global__ __launch_bounds__(W) void mv_q6k(const uint8_t *__restrict__ x, const float *__restrict__ y, float *__restrict__ dst,
                                            int ncols, int nrows) {
    const int nb = ncols / QK;
    const size_t row_bytes = (size_t)nb * Q6K_BYTES;
    const int first_row = blockIdx.x * R;
    const int tid = threadIdx.x, itid = tid & 15, ix = tid >> 4;
    const int v_im = itid >> 3, v_in = itid & 7;
    const int l0 = 4 * v_in, is = v_in >> 2;
    const int ql_offset = 64 * v_im + l0, qh_offset = 32 * v_im + l0, s_offset = 8 * v_im + is, y_offset = 128 * v_im + l0;
    float t[R];
#pragma unroll
    for (int n = 0; n < R; n++) t[n] = 0;
    for (int i = ix; i < nb; i += W / 16) {
        const float *yb = y + (size_t)i * QK + y_offset;
        const float4 y0 = *(const float4 *)(yb), y32 = *(const float4 *)(yb + 32);
        const float4 y64 = *(const float4 *)(yb + 64), y96 = *(const float4 *)(yb + 96);
        const float m0 = hsum(y0), m32 = hsum(y32), m64 = hsum(y64), m96 = hsum(y96);
#pragma unroll
        for (int n = 0; n < R; n++) {
            const int row = first_row + n < nrows ? first_row + n : nrows - 1;
            const uint8_t *b = x + row * row_bytes + (size_t)i * Q6K_BYTES;  // only 2-byte aligned
            const uint16_t *ql16 = (const uint16_t *)b, *qh16 = (const uint16_t *)(b + 128);
            const uint32_t ql0 = ql16[ql_offset / 2] | ((uint32_t)ql16[ql_offset / 2 + 1] << 16);
            const uint32_t ql32 = ql16[ql_offset / 2 + 16] | ((uint32_t)ql16[ql_offset / 2 + 17] << 16);
            const uint32_t qh = qh16[qh_offset / 2] | ((uint32_t)qh16[qh_offset / 2 + 1] << 16);
            const int8_t *sc = (const int8_t *)(b + 192);
            const float d = f16(b + 208);
            const uint32_t q0 = (ql0 & 0x0f0f0f0f) | ((qh & 0x03030303) << 4);
            const uint32_t q1 = (ql32 & 0x0f0f0f0f) | ((qh & 0x0c0c0c0c) << 2);
            const uint32_t q2 = ((ql0 >> 4) & 0x0f0f0f0f) | (qh & 0x30303030);
            const uint32_t q3 = ((ql32 >> 4) & 0x0f0f0f0f) | ((qh & 0xc0c0c0c0) >> 2);
            // q - 32 per weight: dot(y, q) - 32 * sum(y)
            const float s0 = fmaf(-32.f, m0, dot4(y0, q0)), s1 = fmaf(-32.f, m32, dot4(y32, q1));
            const float s2 = fmaf(-32.f, m64, dot4(y64, q2)), s3 = fmaf(-32.f, m96, dot4(y96, q3));
            const float sum = fmaf(s0, (float)sc[s_offset], fmaf(s1, (float)sc[s_offset + 2], fmaf(s2, (float)sc[s_offset + 4], s3 * (float)sc[s_offset + 6])));
            t[n] = fmaf(d, sum, t[n]);
        }
    }
    reduce_store<W, R>(t, dst, first_row, nrows);
}

// ---- host: reference dequantizers (ggml-quants.c semantics) ----
static float h2f(const uint8_t *p) { _Float16 h; memcpy(&h, p, 2); return (float)h; }
static void scale_min_k4(int j, const uint8_t *q, int *d, int *m) {
    if (j < 4) { *d = q[j] & 63; *m = q[j + 4] & 63; }
    else { *d = (q[j + 4] & 0xF) | ((q[j - 4] >> 6) << 4); *m = (q[j + 4] >> 4) | ((q[j - 0] >> 6) << 4); }
}
static void deq_q4k(const uint8_t *b, float *out) {
    const float d = h2f(b), mn = h2f(b + 2);
    const uint8_t *sc = b + 4, *q = b + 16;
    int is = 0;
    for (int j = 0; j < QK; j += 64) {
        int s, m;
        scale_min_k4(is, sc, &s, &m); const float d1 = d * s, m1 = mn * m;
        scale_min_k4(is + 1, sc, &s, &m); const float d2 = d * s, m2 = mn * m;
        for (int l = 0; l < 32; l++) *out++ = d1 * (q[l] & 0xF) - m1;
        for (int l = 0; l < 32; l++) *out++ = d2 * (q[l] >> 4) - m2;
        q += 32; is += 2;
    }
}
static void deq_q6k(const uint8_t *b, float *y) {
    const float d = h2f(b + 208);
    const uint8_t *ql = b, *qh = b + 128;
    const int8_t *sc = (const int8_t *)(b + 192);
    for (int n = 0; n < QK; n += 128) {
        for (int l = 0; l < 32; l++) {
            const int is = l / 16;
            const int q1 = ((ql[l] & 0xF) | (((qh[l] >> 0) & 3) << 4)) - 32;
            const int q2 = ((ql[l + 32] & 0xF) | (((qh[l] >> 2) & 3) << 4)) - 32;
            const int q3 = ((ql[l] >> 4) | (((qh[l] >> 4) & 3) << 4)) - 32;
            const int q4 = ((ql[l + 32] >> 4) | (((qh[l] >> 6) & 3) << 4)) - 32;
            y[l] = d * sc[is] * q1; y[l + 32] = d * sc[is + 2] * q2;
            y[l + 64] = d * sc[is + 4] * q3; y[l + 96] = d * sc[is + 6] * q4;
        }
        y += 128; ql += 64; qh += 32; sc += 8;
    }
}

static double now_us() { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e6 + t.tv_nsec / 1e3; }
static uint32_t rng = 12345;
static uint32_t rnd() { rng ^= rng << 13; rng ^= rng >> 17; rng ^= rng << 5; return rng; }
static void put_h(uint8_t *p, float f) { _Float16 h = (_Float16)f; memcpy(p, &h, 2); }

#define CHECK(x) do { hipError_t e = (x); if (e != hipSuccess) { printf("FAIL %s: %s\n", #x, hipGetErrorName(e)); exit(1); } } while (0)

typedef void (*kern_t)(const uint8_t *, const float *, float *, int, int);
struct Variant { const char *name; kern_t k; int w, r; };

static int iters = 50;

static void run(const char *type, int rows, int cols, const Variant *vs, int nv) {
    const int nb = cols / QK, bb = type[1] == '4' ? Q4K_BYTES : Q6K_BYTES;
    const size_t bytes = (size_t)rows * nb * bb;
    uint8_t *hx = (uint8_t *)malloc(bytes);
    float *hy = (float *)malloc(cols * 4), *ref = (float *)malloc(rows * 4), *out = (float *)malloc(rows * 4), *deq = (float *)malloc(QK * 4);
    for (size_t i = 0; i < bytes; i++) hx[i] = rnd();
    for (size_t b = 0; b < (size_t)rows * nb; b++) {  // sane scales so sums are meaningful
        uint8_t *p = hx + b * bb;
        if (bb == Q4K_BYTES) { put_h(p, 1e-3f * (1 + rnd() % 64)); put_h(p + 2, 1e-3f * (1 + rnd() % 64)); }
        else put_h(p + 208, 1e-4f * (1 + rnd() % 64));
    }
    for (int i = 0; i < cols; i++) hy[i] = ((int)(rnd() % 2001) - 1000) / 1000.f;
    for (int r = 0; r < rows; r++) {
        double s = 0;
        for (int b = 0; b < nb; b++) {
            const uint8_t *p = hx + ((size_t)r * nb + b) * bb;
            if (bb == Q4K_BYTES) deq_q4k(p, deq); else deq_q6k(p, deq);
            for (int l = 0; l < QK; l++) s += (double)deq[l] * hy[b * QK + l];
        }
        ref[r] = (float)s;
    }
    uint8_t *dx; float *dy, *dd;
    CHECK(hipMalloc(&dx, bytes)); CHECK(hipMalloc(&dy, cols * 4)); CHECK(hipMalloc(&dd, rows * 4));
    CHECK(hipMemcpy(dx, hx, bytes, hipMemcpyHostToDevice)); CHECK(hipMemcpy(dy, hy, cols * 4, hipMemcpyHostToDevice));
    for (int v = 0; v < nv; v++) {
        const int grid = (rows + vs[v].r - 1) / vs[v].r;
        CHECK(hipMemset(dd, 0, rows * 4));
        hipLaunchKernelGGL(vs[v].k, dim3(grid), dim3(vs[v].w), 0, 0, dx, dy, dd, cols, rows);
        CHECK(hipDeviceSynchronize());
        CHECK(hipMemcpy(out, dd, rows * 4, hipMemcpyDeviceToHost));
        double maxerr = 0, maxref = 0;
        for (int r = 0; r < rows; r++) { maxerr = fmax(maxerr, fabs((double)out[r] - ref[r])); maxref = fmax(maxref, fabs((double)ref[r])); }
        double best = 1e30;
        for (int it = 0; it < iters; it++) {
            const double a = now_us();
            hipLaunchKernelGGL(vs[v].k, dim3(grid), dim3(vs[v].w), 0, 0, dx, dy, dd, cols, rows);
            CHECK(hipDeviceSynchronize());
            const double t = now_us() - a;
            if (t < best) best = t;
        }
        printf("%s %6d x %5d  %-8s %8.1f us %6.1f GB/s  max err %.2e (rel %.1e) %s\n", type, rows, cols, vs[v].name, best, bytes / best / 1e3, maxerr,
               maxerr / (maxref > 0 ? maxref : 1), maxerr / (maxref > 0 ? maxref : 1) < 1e-4 ? "OK" : "WRONG");
    }
    CHECK(hipFree(dx)); CHECK(hipFree(dy)); CHECK(hipFree(dd));
    free(hx); free(hy); free(ref); free(out); free(deq);
}

#define V(T, W, R) { #W "x" #R, mv_##T<W, R>, W, R }

int main(int argc, char **argv) {
    if (argc > 1) iters = atoi(argv[1]);
    const Variant v4[] = {V(q4k, 32, 1), V(q4k, 32, 2), V(q4k, 32, 4), V(q4k, 64, 1), V(q4k, 64, 2), V(q4k, 64, 4), V(q4k, 128, 2), V(q4k, 128, 4)};
    const Variant v6[] = {V(q6k, 32, 1), V(q6k, 32, 2), V(q6k, 32, 4), V(q6k, 64, 1), V(q6k, 64, 2), V(q6k, 64, 4), V(q6k, 128, 2), V(q6k, 128, 4)};
    const int n4 = sizeof v4 / sizeof v4[0], n6 = sizeof v6 / sizeof v6[0];
    // LFM3-1.7B Q4_K_M: (rows, k)
    const int q4[][2] = {{7680, 2048}, {6144, 2048}, {2048, 2048}, {512, 2048}, {2048, 7680}};
    const int q6[][2] = {{2048, 7680}, {512, 2048}, {128000, 2048}};
    for (auto &s : q4) run("q4_K", s[0], s[1], v4, n4);
    for (auto &s : q6) run("q6_K", s[0], s[1], v6, n6);
    return 0;
}
