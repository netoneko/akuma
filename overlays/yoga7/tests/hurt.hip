// What the driver does with bad kernels: `hurt fault` reads an unmapped page, `hurt hang` never ends, `hurt threads` launches from four threads.
#include <hip/hip_runtime.h>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <thread>
#include <vector>
__global__ void fault(int *out, const int *bad) { out[threadIdx.x] = bad[threadIdx.x]; }
__global__ void hang(volatile int *out) { while (out[0] != 12345) { } out[1] = 1; }
__global__ void fill(int *out, int v) { out[blockIdx.x * blockDim.x + threadIdx.x] = v; }
int main(int argc, char **argv) {
    const std::string what = argc > 1 ? argv[1] : "";
    int *o; if (hipError_t e = hipMalloc((void **) &o, 16 << 20)) { printf("malloc: error %d\n", int(e)); return 1; }
    hipMemset(o, 0, 16 << 20);
    if (what == "fault") {
        fault<<<1, 32>>>(o, reinterpret_cast<const int *>(0x300000000000ull));
        printf("sync: %d\n", int(hipDeviceSynchronize())); fill<<<1, 32>>>(o, 7); printf("sync again: %d\n", int(hipDeviceSynchronize())); return 0;
    }
    if (what == "hang") { hang<<<1, 32>>>(o); printf("sync: %d\n", int(hipDeviceSynchronize())); return 0; }
    // Every thread fills its own array with its own grid, a different size each, then checks that array and the guard after it.
    std::vector<std::thread> ts; int bad[4] = {};
    for (int t = 0; t < 4; ++t) ts.emplace_back([&, t] {
        int *mine = o + t * (1 << 20); const int groups = 3 + 5 * t, n = groups * 64; std::vector<int> h(1 << 14);
        for (int i = 1; i <= 2000; ++i) {
            fill<<<groups, 64>>>(mine, i);
            if (i % 100 == 0) { hipMemcpy(h.data(), mine, h.size() * 4, hipMemcpyDeviceToHost); for (size_t j = 0; j < h.size(); ++j) bad[t] += h[j] != (int(j) < n ? i : 0); }
        }
    });
    for (auto &t : ts) t.join();
    printf("threads: wrong values %d %d %d %d, last error %d\n", bad[0], bad[1], bad[2], bad[3], int(hipGetLastError()));
}
