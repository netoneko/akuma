// Launch overhead and decode-shaped bandwidth through libamdhip64.
//   gpubench [launches] [MiB] [diag]
// rows:   the same read shaped like ggml's mat-vec: one workgroup per row of `row` bytes, so a
//         launch is thousands of small workgroups (wave launch rate, not bandwidth).
// launch: an empty kernel, back to back; each hipLaunchKernel returns when its fence lands.
// read:   a streaming read of MiB (uint4 loads, grid-stride, one sum per thread), like decode
//         reading the weights; reported as GB/s over the kernel's whole call.
#include <hip/hip_runtime.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>

__global__ void empty() {}

__global__ void readsum(const uint4 *p, size_t n, unsigned *out) {
    size_t i = blockIdx.x * (size_t)blockDim.x + threadIdx.x, stride = (size_t)gridDim.x * blockDim.x;
    unsigned s = 0;
    for (; i < n; i += stride) { uint4 v = p[i]; s += v.x ^ v.y ^ v.z ^ v.w; }
    if (s == 0x12345678u) out[0] = s;  // keeps the loads; never true for the fill below
}

__global__ void rowsum(const uint4 *p, unsigned row16, unsigned *out) {
    const uint4 *r = p + (size_t)blockIdx.x * row16;
    unsigned s = 0;
    for (unsigned i = threadIdx.x; i < row16; i += blockDim.x) { uint4 v = r[i]; s += v.x ^ v.y ^ v.z ^ v.w; }
    if (s == 0x12345678u) out[0] = s;
}

// rowsum plus a shared vector every workgroup re-reads, as mat-vec re-reads the activations.
__global__ void rowvec(const uint4 *p, unsigned row16, const uint4 *vec, unsigned vec16, unsigned *out) {
    const uint4 *r = p + (size_t)blockIdx.x * row16;
    unsigned s = 0;
    for (unsigned i = threadIdx.x; i < row16; i += blockDim.x) { uint4 v = r[i]; s += v.x ^ v.y ^ v.z ^ v.w; }
    for (unsigned i = threadIdx.x; i < vec16; i += blockDim.x) { uint4 v = vec[i]; s += v.x ^ v.y ^ v.z ^ v.w; }
    if (s == 0x12345678u) out[0] = s;
}

__global__ void echoargs(const uint4 *p, size_t n, unsigned long long *out) {
    if (threadIdx.x == 0 && blockIdx.x == 0) { out[0] = (unsigned long long)p; out[1] = n; out[2] = 0xec40ec40ull; }
}

static double now_us() { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e6 + t.tv_nsec / 1e3; }

#define CHECK(x) do { hipError_t e = (x); if (e != hipSuccess) { printf("FAIL %s: %s\n", #x, hipGetErrorName(e)); return 1; } } while (0)

int main(int argc, char **argv) {
    int launches = argc > 1 ? atoi(argv[1]) : 2000;
    size_t mib = argc > 2 ? (size_t)atoi(argv[2]) : 512;
    empty<<<1, 64>>>();  // loads the module
    CHECK(hipDeviceSynchronize());
    double t0 = now_us();
    for (int i = 0; i < launches; i++) empty<<<1, 64>>>();
    CHECK(hipDeviceSynchronize());
    double t1 = now_us();
    printf("launch: %d empty kernels, %.1f us each\n", launches, (t1 - t0) / launches);

    size_t bytes = mib << 20, n = bytes / 16;
    uint4 *p; unsigned *out;
    CHECK(hipMalloc(&p, bytes)); CHECK(hipMalloc(&out, 64));
    CHECK(hipMemset(p, 0x5a, bytes));
    if (argc > 3) {  // diag: what a kernel launched after the empty ones sees as its arguments
        unsigned long long seen[3] = {0, 0, 0};
        CHECK(hipMemset(out, 0, 64));
        echoargs<<<1, 64>>>(p, n, (unsigned long long *)out);
        CHECK(hipDeviceSynchronize());
        CHECK(hipMemcpy(seen, out, sizeof seen, hipMemcpyDeviceToHost));
        printf("diag: passed p=%p n=%zu; kernel saw p=%#llx n=%llu tag=%#llx\n", (void *)p, n, seen[0], seen[1], seen[2]);
        return 0;
    }
    int grids[] = {64, 256, 1024};
    for (int g = 0; g < 3; g++) {
        readsum<<<grids[g], 256>>>(p, n, out);  // warm
        double best = 1e30;
        for (int r = 0; r < 5; r++) {
            double a = now_us();
            readsum<<<grids[g], 256>>>(p, n, out);
            CHECK(hipDeviceSynchronize());
            double b = now_us();
            if (b - a < best) best = b - a;
        }
        printf("read: %zu MiB, %d x 256 threads, %.0f us, %.1f GB/s\n", mib, grids[g], best, bytes / best / 1e3);
    }
    unsigned rows_b[] = {2304, 8064};  // a Q4_K row of k = 4096 and of k = 14336
    unsigned threads[] = {32, 64, 128, 256};
    for (int rb = 0; rb < 2; rb++) {
        unsigned row16 = rows_b[rb] / 16, rows = (unsigned)(n / row16);
        for (int t = 0; t < 4; t++) {
            rowsum<<<rows, threads[t]>>>(p, row16, out);
            double best = 1e30;
            for (int r = 0; r < 5; r++) {
                double a = now_us();
                rowsum<<<rows, threads[t]>>>(p, row16, out);
                CHECK(hipDeviceSynchronize());
                double b = now_us();
                if (b - a < best) best = b - a;
            }
            printf("rows: %u rows of %u B, %u threads a row, %.0f us, %.1f GB/s, %.0f ns a workgroup\n", rows, rows_b[rb], threads[t], best,
                   (double)rows * rows_b[rb] / best / 1e3, best * 1e3 / rows);
            unsigned vec16 = rows_b[rb] * 2 / 16;  // q8_1 activations: twice the Q4_K row
            uint4 *vec = p;  // the first rows double as the vector
            rowvec<<<rows, threads[t]>>>(p, row16, vec, vec16, out);
            best = 1e30;
            for (int r = 0; r < 5; r++) {
                double a = now_us();
                rowvec<<<rows, threads[t]>>>(p, row16, vec, vec16, out);
                CHECK(hipDeviceSynchronize());
                double b = now_us();
                if (b - a < best) best = b - a;
            }
            printf("  + shared %u B vector: %.0f us, %.1f GB/s of rows, %.0f ns a workgroup\n", vec16 * 16, best,
                   (double)rows * rows_b[rb] / best / 1e3, best * 1e3 / rows);
        }
    }
    return 0;
}
