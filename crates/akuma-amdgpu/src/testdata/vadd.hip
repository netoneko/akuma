#include <hip/hip_runtime.h>
__global__ void vadd(const float * a, const float * b, float * c, int n) {
    int i = blockIdx.x * blockDim.x + threadIdx.x;
    if (i < n) c[i] = a[i] + b[i];
}
int main() {
    float *a, *b, *c; int n = 256;
    hipMalloc(&a, n * 4); hipMalloc(&b, n * 4); hipMalloc(&c, n * 4);
    vadd<<<n / 64, 64>>>(a, b, c, n);
    hipDeviceSynchronize();
    return 0;
}
