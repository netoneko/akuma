#include "q4_tile.cuh"

namespace mv {

template<int K, Variant Layout>
__global__ __launch_bounds__(threads) void q4_matvec(const uint8_t *__restrict__ weights,
                                                     int rows, const float *__restrict__ x,
                                                     float *__restrict__ y) {
    constexpr int blocks = K / block_k;
    __shared__ H2 pairs[K / 2];
    __shared__ float sums[K / 32];
    stage_x<K, true>(x, pairs, sums);

    const int row = int(blockIdx.x) * (threads / q4_lanes) + int(threadIdx.x) / q4_lanes;
    const int lane = int(threadIdx.x) % q4_lanes;
    if (row >= rows) {
        return;
    }
    const size_t count = padded_blocks(rows, blocks);
    float acc0 = 0;
    float acc1 = 0;
    #pragma unroll 1
    for (int b = 0; b < blocks; b += 2) {
        const auto w0 = load_q4<Layout>(weights, row, b, blocks, count, lane);
        const auto w1 = load_q4<Layout>(weights, row, b + 1, blocks, count, lane);
        acc0 = sum_q4(w0, pairs + 128 * b, sums + 8 * b, lane, acc0);
        acc1 = sum_q4(w1, pairs + 128 * (b + 1), sums + 8 * (b + 1), lane, acc1);
    }
    const float sum = reduce_row<q4_lanes>(acc0 + acc1);
    if (lane == 0) {
        y[row] = sum;
    }
}

template<int K>
static hipError_t launch(Variant variant, int rows, const uint8_t *weights,
                         const float *x, float *y, hipStream_t stream) {
    switch (variant) {
        case Variant::native4:
            q4_matvec<K, Variant::native4><<<grid_size<q4_lanes>(rows), threads, 0, stream>>>(weights, rows, x, y);
            break;
        case Variant::packed4:
            q4_matvec<K, Variant::packed4><<<grid_size<q4_lanes>(rows), threads, 0, stream>>>(weights, rows, x, y);
            break;
        case Variant::decoded4:
            q4_matvec<K, Variant::decoded4><<<grid_size<q4_lanes>(rows), threads, 0, stream>>>(weights, rows, x, y);
            break;
        default:
            return hipErrorInvalidValue;
    }
    return hipGetLastError();
}

hipError_t launch_q4(Variant variant, int k, int rows, const uint8_t *weights,
                    const float *x, float *y, hipStream_t stream) {
    if (rows <= 0) {
        return hipErrorInvalidValue;
    }
    switch (k) {
        case 2048: return launch<2048>(variant, rows, weights, x, y, stream);
        case 7680: return launch<7680>(variant, rows, weights, x, y, stream);
        default: return hipErrorInvalidValue;
    }
}

} // namespace mv
