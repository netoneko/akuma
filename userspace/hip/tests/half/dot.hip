// Clock cost of the dot instructions on the 840M: straight-line loops from registers, 64 per iteration.
#include <hip/hip_runtime.h>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <algorithm>
using H2 = _Float16 __attribute__((ext_vector_type(2)));
static void ck(hipError_t e, const char *w) { if (e) { printf("%s failed %d\n", w, int(e)); exit(1); } }
enum { D8SU, D8UU, D4, D2F, DUAL, MIXED };
template<int K> __global__ void loop(unsigned *out, int n) {
    const unsigned t = threadIdx.x + 128 * blockIdx.x;
    unsigned a[8], b[8]; int s[8] = {}; float f[8] = {};
    for (int i = 0; i < 8; ++i) { a[i] = (t + 7) * 0x9e3779b1u + i * 0x1234567u; b[i] = (t + i) * 0x85ebca6bu; }
#if defined(__HIP_DEVICE_COMPILE__)
    #pragma unroll 1
    for (int i = 0; i < n; ++i) {
        #pragma unroll
        for (int r = 0; r < 8; ++r) {
            #pragma unroll
            for (int k = 0; k < 8; ++k) {
                const unsigned x = a[(k + r) & 7], y = b[k];
                if constexpr (K == D8SU) s[k] = __builtin_amdgcn_sudot8(false, x, true, y, s[k], false);
                if constexpr (K == D8UU) s[k] = __builtin_amdgcn_sudot8(false, x, false, y, s[k], false);
                if constexpr (K == D4)   s[k] = __builtin_amdgcn_sudot4(false, x, true, y, s[k], false);
                if constexpr (K == D2F)  f[k] = __builtin_amdgcn_fdot2(__builtin_bit_cast(H2, x & 0x3bff3bffu), __builtin_bit_cast(H2, y & 0x3bff3bffu), f[k], false);
            }
        }
    }
#endif
    unsigned o = 0;
    for (int k = 0; k < 8; ++k) o ^= unsigned(s[k]) ^ __builtin_bit_cast(unsigned, f[k]);
    out[t] = o;
}
// fdot2 with the masks applied once, so that only the dots are in the loop.
__global__ void loop_f(unsigned *out, int n) {
    const unsigned t = threadIdx.x + 128 * blockIdx.x;
    H2 a[8], b[8]; float f[8] = {};
    for (int i = 0; i < 8; ++i) { a[i] = {_Float16((t + i) & 7), _Float16(i)}; b[i] = {_Float16((t * 3 + i) & 7), _Float16(1)}; }
#if defined(__HIP_DEVICE_COMPILE__)
    #pragma unroll 1
    for (int i = 0; i < n; ++i) {
        #pragma unroll
        for (int r = 0; r < 8; ++r) {
            #pragma unroll
            for (int k = 0; k < 8; ++k) f[k] = __builtin_amdgcn_fdot2(a[(k + r) & 7], b[k], f[k], false);
        }
    }
#endif
    float o = 0;
    for (int k = 0; k < 8; ++k) o += f[k];
    out[t] = __builtin_bit_cast(unsigned, o);
}
template<class F> static double best(F f) {
    double m = 1e30;
    for (int i = 0; i < 60; ++i) {
        auto t = std::chrono::steady_clock::now(); f(); ck(hipGetLastError(), "launch"); ck(hipDeviceSynchronize(), "sync");
        m = std::min(m, std::chrono::duration<double, std::micro>(std::chrono::steady_clock::now() - t).count());
    }
    return m;
}
int main() {
    unsigned *o; ck(hipMalloc((void **) &o, 1 << 20), "malloc");
    const int groups = 512, n = 2000;                       // 2048 waves over 8 SIMDs
    auto show = [&](const char *w, int weights, double us) {
        const double per_us = double(groups) * 4 * n * 64 / us / 8; // wave-instructions a microsecond and SIMD = MHz at one a clock
        printf("%-16s %8.1f us  %7.0f M wave-instr/s/SIMD  %6.2f T weights/s\n", w, us, per_us, per_us * 8 * 32 * weights / 1e6);
    };
    for (int pass = 0; pass < 2; ++pass) {
        show("dot8 s x u", 8, best([&] { loop<D8SU><<<groups, 128>>>(o, n); }));
        show("dot8 u x u", 8, best([&] { loop<D8UU><<<groups, 128>>>(o, n); }));
        show("dot4 i8", 4, best([&] { loop<D4><<<groups, 128>>>(o, n); }));
        show("fdot2", 2, best([&] { loop_f<<<groups, 128>>>(o, n); }));
    }
}
