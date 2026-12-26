#include "q4_tile.cuh"

namespace mv {

template<Variant Layout>
__global__ __launch_bounds__(threads) void q4_gate_up(const uint8_t *__restrict__ gate,
                                                     const uint8_t *__restrict__ up,
                                                     int rows, const float *__restrict__ x,
                                                     float *__restrict__ y) {
    constexpr int k = 2048;
    constexpr int blocks = k / block_k;
    __shared__ H2 pairs[k / 2];
    __shared__ float sums[k / 32];
    stage_x<k, true>(x, pairs, sums);

    const int row = int(blockIdx.x) * (threads / q4_lanes) + int(threadIdx.x) / q4_lanes;
    const int lane = int(threadIdx.x) % q4_lanes;
    if (row >= rows) {
        return;
    }
    const size_t count = padded_blocks(rows, blocks);
    float gate_sum = 0;
    float up_sum = 0;
    #pragma unroll 1
    for (int b = 0; b < blocks; ++b) {
        const auto g = load_q4<Layout>(gate, row, b, blocks, count, lane);
        const auto u = load_q4<Layout>(up, row, b, blocks, count, lane);
        gate_sum = sum_q4(g, pairs + 128 * b, sums + 8 * b, lane, gate_sum);
        up_sum = sum_q4(u, pairs + 128 * b, sums + 8 * b, lane, up_sum);
    }
    gate_sum = reduce_row<q4_lanes>(gate_sum);
    up_sum = reduce_row<q4_lanes>(up_sum);
    if (lane == 0) {
        const float silu = gate_sum / (1.0f + __builtin_expf(-gate_sum));
        y[row] = silu * up_sum;
    }
}

hipError_t launch_q4_gate(Variant variant, int k, int rows, const uint8_t *gate,
                         const uint8_t *up, const float *x, float *y, hipStream_t stream) {
    if (k != 2048 || rows <= 0) {
        return hipErrorInvalidValue;
    }
    switch (variant) {
        case Variant::native4:
            q4_gate_up<Variant::native4><<<grid_size<q4_lanes>(rows), threads, 0, stream>>>(gate, up, rows, x, y);
            break;
        case Variant::packed4:
            q4_gate_up<Variant::packed4><<<grid_size<q4_lanes>(rows), threads, 0, stream>>>(gate, up, rows, x, y);
            break;
        case Variant::decoded4:
            q4_gate_up<Variant::decoded4><<<grid_size<q4_lanes>(rows), threads, 0, stream>>>(gate, up, rows, x, y);
            break;
        default:
            return hipErrorInvalidValue;
    }
    return hipGetLastError();
}

} // namespace mv
