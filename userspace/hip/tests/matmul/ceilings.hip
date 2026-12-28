// Ceilings on the 840M: WMMA int8 rate from registers and from LDS, and packed Q4_K reads without arithmetic.
#include <hip/hip_runtime.h>
#include <chrono>
#include <cstdio>
#include <cstdlib>
using I4 = int __attribute__((ext_vector_type(4)));
using I8 = int __attribute__((ext_vector_type(8)));
using U4 = unsigned __attribute__((ext_vector_type(4)));
static void ck(hipError_t e, const char *w) { if (e) { printf("%s failed %d\n", w, int(e)); exit(1); } }

// 4 independent accumulators, 4096 MAC an instruction.
__global__ void wmma_regs(int *out, int n) {
    const int t = threadIdx.x + 128 * blockIdx.x;
    I4 a = {t, t + 1, t + 2, t + 3}, b = {t * 3, t * 5, t * 7, t * 9};
    I8 c[4] = {};
#if defined(__HIP_DEVICE_COMPILE__)
    for (int i = 0; i < n; ++i) {
        #pragma unroll
        for (int k = 0; k < 4; ++k) c[k] = __builtin_amdgcn_wmma_i32_16x16x16_iu8_w32(true, a, true, b, c[k], false);
    }
#endif
    int s = 0;
    for (int k = 0; k < 4; ++k) for (int j = 0; j < 8; ++j) s ^= c[k][j];
    out[t] = s;
}

__global__ void wmma_lds(int *out, int n) {
    __shared__ int lds[128 * 32];
    const int t = threadIdx.x;
    for (int i = 0; i < 32; ++i) lds[t + 128 * i] = t * i + n;
    __syncthreads();
    I8 c[4] = {};
#if defined(__HIP_DEVICE_COMPILE__)
    for (int i = 0; i < n; ++i) {
        const I4 a = *reinterpret_cast<const I4 *>(lds + 4 * ((t + 16 * i) & 1023));
        #pragma unroll
        for (int k = 0; k < 4; ++k) {
            const I4 b = *reinterpret_cast<const I4 *>(lds + 4 * ((t + 16 * i + 128 * (k + 1)) & 1023));
            c[k] = __builtin_amdgcn_wmma_i32_16x16x16_iu8_w32(true, a, true, b, c[k], false);
        }
    }
#endif
    int s = 0;
    for (int k = 0; k < 4; ++k) for (int j = 0; j < 8; ++j) s ^= c[k][j];
    out[t + 128 * blockIdx.x] = s;
}

// The pair kernel's reads of one packed Q4_K matrix: 8 lanes a row, two rows a lane group, no arithmetic but an xor.
__global__ void q4_reads(const unsigned char *w, int blocks, size_t count, unsigned *y) {
    const int row0 = blockIdx.x * 32 + threadIdx.x / 8, lane = threadIdx.x % 8;
    unsigned s = 0;
    for (int b = 0; b < blocks; ++b) {
        #pragma unroll
        for (int r = 0; r < 2; ++r) {
            const int row = row0 + 16 * r;
            const size_t i = (size_t(row / 4) * blocks + b) * 4 + row % 4;
            const U4 q = *reinterpret_cast<const U4 *>(w + 128 * i + 16 * lane);
            const U4 h = *reinterpret_cast<const U4 *>(w + 128 * count + 16 * i);
            s ^= q[0] ^ q[1] ^ q[2] ^ q[3] ^ h[0] ^ h[1] ^ h[2] ^ h[3];
        }
    }
    y[row0 * 8 + lane] = s;
}

using H16 = _Float16 __attribute__((ext_vector_type(16)));
using F8 = float __attribute__((ext_vector_type(8)));
using H8 = _Float16 __attribute__((ext_vector_type(8)));

__global__ void wmma_f16_regs(float *out, int n) {
    const int t = threadIdx.x + 128 * blockIdx.x;
    H16 a, b;
    for (int i = 0; i < 16; ++i) { a[i] = _Float16((t + i) & 7); b[i] = _Float16((t * 3 + i) & 7); }
    F8 c[4] = {};
#if defined(__HIP_DEVICE_COMPILE__)
    for (int i = 0; i < n; ++i) {
        #pragma unroll
        for (int k = 0; k < 4; ++k) c[k] = __builtin_amdgcn_wmma_f32_16x16x16_f16_w32(a, b, c[k]);
    }
#endif
    float s = 0;
    for (int k = 0; k < 4; ++k) for (int j = 0; j < 8; ++j) s += c[k][j];
    out[t] = s;
}

// A once, four B tiles against it, 32 bytes a lane each, as a real tile loop would.
__global__ void wmma_f16_lds(float *out, int n) {
    __shared__ H8 lds[2048];
    const int t = threadIdx.x;
    for (int i = 0; i < 16; ++i) { H8 v; for (int j = 0; j < 8; ++j) v[j] = _Float16((t * i + j) & 7); lds[t + 128 * i] = v; }
    __barrier(__CLK_LOCAL_MEM_FENCE);
    F8 c[4] = {};
#if defined(__HIP_DEVICE_COMPILE__)
    for (int i = 0; i < n; ++i) {
        H16 a; const int at = (t + 32 * i) & 1023;
        a.lo = lds[at]; a.hi = lds[at + 1024];
        #pragma unroll
        for (int k = 0; k < 4; ++k) {
            H16 b; const int bt = (t + 32 * i + 128 * (k + 1)) & 1023;
            b.lo = lds[bt]; b.hi = lds[bt + 1024];
            c[k] = __builtin_amdgcn_wmma_f32_16x16x16_f16_w32(a, b, c[k]);
        }
    }
#endif
    float s = 0;
    for (int k = 0; k < 4; ++k) for (int j = 0; j < 8; ++j) s += c[k][j];
    out[t + 128 * blockIdx.x] = s;
}

template<class F> static double best(F f, int n = 40) {
    double m = 1e30;
    for (int i = 0; i < n; ++i) {
        auto t = std::chrono::steady_clock::now(); f(); ck(hipGetLastError(), "launch"); ck(hipDeviceSynchronize(), "sync");
        m = std::min(m, std::chrono::duration<double, std::micro>(std::chrono::steady_clock::now() - t).count());
    }
    return m;
}
int main() {
    int *o; ck(hipMalloc((void **) &o, 64 << 20), "malloc");
    const int groups = 256, n = 2000;
    const double mac = double(groups) * 4 /*waves*/ * n * 4 * 4096;
    double t = best([&] { wmma_regs<<<groups, 128>>>(o, n); });
    printf("wmma i8 from registers: %8.1f us  %6.2f TMAC/s\n", t, mac / t / 1e6);
    t = best([&] { wmma_lds<<<groups, 128>>>(o, n); });
    printf("wmma i8 from LDS:       %8.1f us  %6.2f TMAC/s\n", t, mac / t / 1e6);
    t = best([&] { wmma_f16_regs<<<groups, 128>>>((float *) o, n); });
    printf("wmma f16 from registers:%8.1f us  %6.2f TMAC/s\n", t, mac / t / 1e6);
    t = best([&] { wmma_f16_lds<<<groups, 128>>>((float *) o, n); });
    printf("wmma f16 from LDS:      %8.1f us  %6.2f TMAC/s\n", t, mac / t / 1e6);
}
