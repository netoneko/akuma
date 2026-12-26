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

// q4_gate_up on two output rows per lane group: four weight streams share one activation.
template<Variant Layout>
__global__ __launch_bounds__(threads) void q4_gate_up_pair(const uint8_t *__restrict__ gate,
                                                          const uint8_t *__restrict__ up,
                                                          int rows, const float *__restrict__ x,
                                                          float *__restrict__ y) {
    constexpr int k = 2048;
    constexpr int blocks = k / block_k;
    constexpr int half = threads / q4_lanes;
    __shared__ H2 pairs[k / 2];
    __shared__ float sums[k / 32];
    stage_x<k, true>(x, pairs, sums);

    const int row0 = int(blockIdx.x) * 2 * half + int(threadIdx.x) / q4_lanes;
    const int row1 = row0 + half;
    const int lane = int(threadIdx.x) % q4_lanes;
    if (row0 >= rows) {
        return;
    }
    const int src1 = row1 < rows ? row1 : row0;
    const size_t count = padded_blocks(rows, blocks);
    float g0 = 0, g1 = 0, u0 = 0, u1 = 0;
    #pragma unroll 1
    for (int b = 0; b < blocks; ++b) {
        const auto wg0 = load_q4<Layout>(gate, row0, b, blocks, count, lane);
        const auto wu0 = load_q4<Layout>(up,   row0, b, blocks, count, lane);
        const auto wg1 = load_q4<Layout>(gate, src1, b, blocks, count, lane);
        const auto wu1 = load_q4<Layout>(up,   src1, b, blocks, count, lane);
        g0 = sum_q4(wg0, pairs + 128 * b, sums + 8 * b, lane, g0);
        u0 = sum_q4(wu0, pairs + 128 * b, sums + 8 * b, lane, u0);
        g1 = sum_q4(wg1, pairs + 128 * b, sums + 8 * b, lane, g1);
        u1 = sum_q4(wu1, pairs + 128 * b, sums + 8 * b, lane, u1);
    }
    g0 = reduce_row<q4_lanes>(g0);
    g1 = reduce_row<q4_lanes>(g1);
    u0 = reduce_row<q4_lanes>(u0);
    u1 = reduce_row<q4_lanes>(u1);
    if (lane == 0) {
        y[row0] = g0 / (1.0f + __builtin_expf(-g0)) * u0;
        if (row1 < rows) {
            y[row1] = g1 / (1.0f + __builtin_expf(-g1)) * u1;
        }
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
        case Variant::pair_native4:
            q4_gate_up_pair<Variant::native4><<<(rows + 31) / 32, threads, 0, stream>>>(gate, up, rows, x, y);
            break;
        case Variant::pair_packed4:
            q4_gate_up_pair<Variant::packed4><<<(rows + 31) / 32, threads, 0, stream>>>(gate, up, rows, x, y);
            break;
        default:
            return hipErrorInvalidValue;
    }
    return hipGetLastError();
}

} // namespace mv
