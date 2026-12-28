#pragma once

#include "matvec.h"

namespace mv {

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
#if defined(__HIP_DEVICE_COMPILE__)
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
#if defined(__HIP_DEVICE_COMPILE__)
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
#if defined(MV_GLOBAL_BARRIER)
    __syncthreads();
#else
    __barrier(__CLK_LOCAL_MEM_FENCE);
#endif
}

#ifndef MV_STAGE_LOADS
#define MV_STAGE_LOADS 5
#endif

// How many of the activation's loads to have in flight at once: a divisor of their number, at most MV_STAGE_LOADS.
constexpr int stage_loads(int total) {
    int n = MV_STAGE_LOADS;
    while (total % n) {
        --n;
    }
    return n;
}

template<int K, bool GroupSums>
__device__ __forceinline__ void stage_x(const float *x, H2 *pairs, float *sums) {
    static_assert(K % (4 * threads) == 0);
    constexpr int loads = stage_loads(K / (4 * threads));
    #pragma unroll 1
    for (int base = 0; base < K / 4; base += loads * threads) {
        F4 fs[loads];
        #pragma unroll
        for (int i = 0; i < loads; ++i) {
            fs[i] = read<F4, 16>(x + 4 * (base + i * threads + int(threadIdx.x)));
        }
        #pragma unroll
        for (int i = 0; i < loads; ++i) {
            const int j = base + i * threads + int(threadIdx.x);
            const F4 f = fs[i];
            const H2 a = { _Float16(f[0]), _Float16(f[1]) };
            const H2 b = { _Float16(f[2]), _Float16(f[3]) };
            pairs[2 * j] = a;
            pairs[2 * j + 1] = b;
            if constexpr (GroupSums) {
                float sum = (float(a[0]) + float(a[1])) + (float(b[0]) + float(b[1]));
                sum += __shfl_xor(sum, 1);
                sum += __shfl_xor(sum, 2);
                sum += __shfl_xor(sum, 4);
                if ((j & 7) == 0) {
                    sums[j / 8] = sum;
                }
            }
        }
    }
    lds_barrier();
}

template<int Lanes>
__device__ __forceinline__ float reduce_row(float sum) {
    #pragma unroll
    for (int step = Lanes / 2; step >= 1; step /= 2) {
        sum += __shfl_xor(sum, step);
    }
    return sum;
}

template<int Lanes>
inline int grid_size(int rows) {
    constexpr int rows_per_group = threads / Lanes;
    return (rows - 1) / rows_per_group + 1;
}

} // namespace mv
