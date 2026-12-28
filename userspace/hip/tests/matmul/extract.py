"""extract.py LLAMA_CPP OUT.hip: ggml-hip's batched mat-mul kernel as a benchmark of its own. Built with -DNO_LOAD
and/or -DNO_WMMA it leaves out the global loads or the matrix instructions, which is how to see what it waits for."""
import sys
s=open(sys.argv[1]+"/ggml/src/ggml-cuda/mmvq-rdna35.cu").read()
a=s.index("constexpr int block_k"); b=s.index("} // namespace\n\n// Packed copies of weights by address.")
k=s[a:b]
# ablations
k=k.replace("    const auto load_x = [&](int k0) {\n","    const auto load_x = [&](int k0) {\n#ifdef NO_LOAD\n        f[0] = f[1] = H8(_Float16(t)); return;\n#endif\n").replace("    const auto load_w = [&](int k0) {\n","    const auto load_w = [&](int k0) {\n#ifdef NO_LOAD\n        __builtin_memset(&raw, t, sizeof(raw)); return;\n#endif\n")
k=k.replace("                    for (int i = 0; i < 2; ++i) {\n                        acc[i][j] = __builtin","                    for (int i = 0; i < 2; ++i) {\n#ifdef NO_WMMA\n                        if (k0 == 0)\n#endif\n                        acc[i][j] = __builtin")
open(sys.argv[2],"w").write('''#include <hip/hip_runtime.h>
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
'''+k+'''}
static void ck(hipError_t e) { if (e) { printf("hip error %d\\n", int(e)); exit(1); } }
int main() {
    for (auto [rows, k] : {std::pair<int,int>{7680, 2048}, {2048, 7680}, {2048, 2048}}) {
        const int cols = 512; uint8_t *w; H8 *x; float *y;
        const size_t wb = size_t(rows) * (k / 256) * 144;
        ck(hipMalloc((void **) &w, wb)); ck(hipMalloc((void **) &x, size_t(k) * cols * 2)); ck(hipMalloc((void **) &y, size_t(rows) * cols * 4));
        ck(hipMemset(w, 0x11, wb)); ck(hipMemset(x, 0x11, size_t(k) * cols * 2));
        double m = 1e30;
        for (int i = 0; i < 20; ++i) {
            auto t = std::chrono::steady_clock::now();
            mm_wmma<false><<<dim3((rows + mm_rows - 1) / mm_rows, (cols + mm_cols - 1) / mm_cols), mm_threads>>>(w, x, y, k, rows, cols);
            ck(hipGetLastError()); ck(hipDeviceSynchronize());
            m = std::min(m, std::chrono::duration<double, std::micro>(std::chrono::steady_clock::now() - t).count());
        }
        printf("%5dx%d x512: %7.0f us %5.2f TMAC/s | ", rows, k, m, double(rows) * k * cols / m / 1e6);
        ck(hipFree(w)); ck(hipFree(x)); ck(hipFree(y));
    }
    printf("\\n");
}
''')
