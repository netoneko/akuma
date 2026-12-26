// The first whole HIP program for libamdhip64 on Akuma: allocate, copy in, launch, copy out,
// check; then two bad pointers that must be refused (and logged), not copied through.
#include <hip/hip_runtime.h>
#include <stdio.h>
#include <stdlib.h>

__global__ void vadd(const float *a, const float *b, float *c, int n) {
    int i = blockIdx.x * blockDim.x + threadIdx.x;
    if (i < n) c[i] = a[i] + b[i];
}

#define CHECK(x) do { hipError_t e = (x); if (e != hipSuccess) { \
    printf("FAIL %s: %s\n", #x, hipGetErrorName(e)); return 1; } } while (0)

int main(int argc, char **argv) {
    int n = argc > 1 ? atoi(argv[1]) : 1 << 20;
    size_t bytes = (size_t)n * sizeof(float);
    float *ha = (float *)malloc(bytes), *hb = (float *)malloc(bytes), *hc = (float *)malloc(bytes);
    for (int i = 0; i < n; i++) { ha[i] = (float)i; hb[i] = 2.0f * i; hc[i] = -1.0f; }

    int count = 0;
    CHECK(hipGetDeviceCount(&count));
    size_t free_b = 0, total_b = 0;
    CHECK(hipMemGetInfo(&free_b, &total_b));
    printf("devices %d, memory %zu MiB free of %zu\n", count, free_b >> 20, total_b >> 20);

    float *a, *b, *c;
    CHECK(hipMalloc(&a, bytes)); CHECK(hipMalloc(&b, bytes)); CHECK(hipMalloc(&c, bytes));
    printf("a %p b %p c %p\n", (void *)a, (void *)b, (void *)c);
    CHECK(hipMemcpy(a, ha, bytes, hipMemcpyHostToDevice));
    CHECK(hipMemcpy(b, hb, bytes, hipMemcpyHostToDevice));
    CHECK(hipMemset(c, 0xa5, bytes));
    int threads = 256, blocks = (n + threads - 1) / threads;
    vadd<<<blocks, threads>>>(a, b, c, n);
    CHECK(hipGetLastError());
    CHECK(hipDeviceSynchronize());
    CHECK(hipMemcpy(hc, c, bytes, hipMemcpyDeviceToHost));
    int bad = 0;
    for (int i = 0; i < n; i++) if (hc[i] != 3.0f * i) { if (bad < 4) printf("c[%d] = %f\n", i, hc[i]); bad++; }
    printf("vadd: %d of %d wrong\n", bad, n);

    // Must be refused: past the end of c, and a freed pointer.
    hipError_t e1 = hipMemcpy(hc, c + n - 4, 64, hipMemcpyDeviceToHost);
    CHECK(hipFree(b));
    hipError_t e2 = hipMemcpy(hb, b, 16, hipMemcpyDeviceToHost);
    printf("refusals: past-end %s, after-free %s\n", hipGetErrorName(e1), hipGetErrorName(e2));
    CHECK(hipFree(a)); CHECK(hipFree(c));
    int ok = bad == 0 && e1 == hipErrorInvalidDevicePointer && e2 == hipErrorInvalidDevicePointer;
    printf("%s\n", ok ? "PASS" : "FAIL");
    return ok ? 0 : 1;
}
