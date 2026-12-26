#include "device.cuh"
#include <type_traits>

namespace mv {

template<int Lanes>
struct Q6Slice {
    using Words = std::conditional_t<Lanes == 8, U2, uint32_t>;
    Words ql0, ql1, qh;
    U2 scales;
    uint16_t d;
};

template<int Lanes, bool Packed>
__device__ __forceinline__ Q6Slice<Lanes> load_q6(const uint8_t *weights, int row, int block,
                                                 int blocks, size_t count, int lane) {
    constexpr int bytes = 64 / Lanes;
    using Words = typename Q6Slice<Lanes>::Words;
    const size_t index = block_index(Packed, row, block, blocks);
    const int half = lane / (Lanes / 2);
    const int pos = (lane % (Lanes / 2)) * bytes;
    Q6Slice<Lanes> tile;

    if constexpr (Packed) {
        const uint8_t *ql = weights + 128 * index + 64 * half + 16 * (pos / 8);
        if constexpr (Lanes == 8) {
            const U4 low = read<U4, 16>(ql);
            tile.ql0 = {low[0], low[1]};
            tile.ql1 = {low[2], low[3]};
        } else {
            tile.ql0 = read<uint32_t, 4>(ql + pos % 8);
            tile.ql1 = read<uint32_t, 4>(ql + pos % 8 + 8);
        }
        tile.qh = read<Words, bytes>(weights + 128 * count + 64 * index + 32 * half + pos);
        tile.scales = read<U2, 8>(weights + 192 * count + 16 * index + 8 * half);
        tile.d = read<uint16_t, 2>(weights + 208 * count + 2 * index);
    } else {
        const uint8_t *block_ptr = weights + q6_bytes * index;
        tile.ql0 = read<Words, 2>(block_ptr + 64 * half + pos);
        tile.ql1 = read<Words, 2>(block_ptr + 64 * half + pos + 32);
        tile.qh = read<Words, 2>(block_ptr + q6_qh + 32 * half + pos);
        tile.scales = read<U2, 2>(block_ptr + q6_scales + 8 * half);
        tile.d = read<uint16_t, 2>(block_ptr + q6_d);
    }
    return tile;
}

template<int I>
__device__ __forceinline__ uint32_t word(uint32_t x) {
    static_assert(I == 0);
    return x;
}

template<int I>
__device__ __forceinline__ uint32_t word(U2 x) {
    return x[I];
}

template<int I, int Group, int Lanes>
__device__ __forceinline__ float q6_dot(const Q6Slice<Lanes> &tile, const H2 *x, float acc) {
    const uint32_t lo = word<I>(Group % 2 == 0 ? tile.ql0 : tile.ql1);
    const uint32_t hi = word<I>(tile.qh);
    const uint32_t u = ((lo >> (4 * (Group / 2))) & 0x0f0f0f0fu)
                     | (((hi >> (2 * Group)) & 0x03030303u) << 4);
    return dot_word<32>(u, x + 16 * Group + 2 * I, acc);
}

template<int Group, int Lanes>
__device__ __forceinline__ float q6_group(const Q6Slice<Lanes> &tile, const H2 *x, int pos) {
    const uint32_t scales = tile.scales[Group / 2];
    const int shift = 8 * (2 * (Group % 2) + pos / 16);
    const int signed_scale = static_cast<int8_t>(uint8_t(scales >> shift));
    float acc = q6_dot<0, Group>(tile, x, 0);
    if constexpr (Lanes == 8) {
        acc = q6_dot<1, Group>(tile, x, acc);
    }
    return float(signed_scale) * acc;
}

template<int Lanes>
__device__ __forceinline__ float sum_q6(const Q6Slice<Lanes> &tile, const H2 *x, int lane, float acc) {
    const int half = lane / (Lanes / 2);
    const int pos = (lane % (Lanes / 2)) * (64 / Lanes);
    x += 64 * half + pos / 2;
    const float dot01 = q6_group<0>(tile, x, pos) + q6_group<1>(tile, x, pos);
    const float dot23 = q6_group<2>(tile, x, pos) + q6_group<3>(tile, x, pos);
    return __builtin_fmaf(fp16_bits(tile.d), dot01 + dot23, acc);
}

template<int K, int Lanes, bool Packed>
__global__ __launch_bounds__(threads) void q6_matvec(const uint8_t *__restrict__ weights,
                                                     int rows, const float *__restrict__ x,
                                                     float *__restrict__ y) {
    constexpr int blocks = K / block_k;
    __shared__ H2 pairs[K / 2];
    stage_x<K, false>(x, pairs, nullptr);

    const int row = int(blockIdx.x) * (threads / Lanes) + int(threadIdx.x) / Lanes;
    const int lane = int(threadIdx.x) % Lanes;
    if (row >= rows) {
        return;
    }
    const size_t count = padded_blocks(rows, blocks);
    float acc0 = 0;
    float acc1 = 0;
    #pragma unroll 1
    for (int b = 0; b < blocks; b += 2) {
        const auto w0 = load_q6<Lanes, Packed>(weights, row, b, blocks, count, lane);
        const auto w1 = load_q6<Lanes, Packed>(weights, row, b + 1, blocks, count, lane);
        acc0 = sum_q6(w0, pairs + 128 * b, lane, acc0);
        acc1 = sum_q6(w1, pairs + 128 * (b + 1), lane, acc1);
    }
    const float sum = reduce_row<Lanes>(acc0 + acc1);
    if (lane == 0) {
        y[row] = sum;
    }
}

// Two output rows per lane group from one activation (see q4_matvec_pair).
template<int K, int Lanes, bool Packed>
__global__ __launch_bounds__(threads) void q6_matvec_pair(const uint8_t *__restrict__ weights,
                                                          int rows, const float *__restrict__ x,
                                                          float *__restrict__ y) {
    constexpr int blocks = K / block_k;
    constexpr int half = threads / Lanes;
    __shared__ H2 pairs[K / 2];
    stage_x<K, false>(x, pairs, nullptr);

    const int row0 = int(blockIdx.x) * 2 * half + int(threadIdx.x) / Lanes;
    const int row1 = row0 + half;
    const int lane = int(threadIdx.x) % Lanes;
    if (row0 >= rows) {
        return;
    }
    const int src1 = row1 < rows ? row1 : row0;
    const size_t count = padded_blocks(rows, blocks);
    float acc0 = 0;
    float acc1 = 0;
    #pragma unroll 1
    for (int b = 0; b < blocks; ++b) {
        const auto w0 = load_q6<Lanes, Packed>(weights, row0, b, blocks, count, lane);
        const auto w1 = load_q6<Lanes, Packed>(weights, src1, b, blocks, count, lane);
        acc0 = sum_q6(w0, pairs + 128 * b, lane, acc0);
        acc1 = sum_q6(w1, pairs + 128 * b, lane, acc1);
    }
    acc0 = reduce_row<Lanes>(acc0);
    acc1 = reduce_row<Lanes>(acc1);
    if (lane == 0) {
        y[row0] = acc0;
        if (row1 < rows) {
            y[row1] = acc1;
        }
    }
}

template<int K>
static hipError_t launch(Variant variant, int rows, const uint8_t *weights,
                         const float *x, float *y, hipStream_t stream) {
    switch (variant) {
        case Variant::native4:
            q6_matvec<K, 8, false><<<grid_size<8>(rows), threads, 0, stream>>>(weights, rows, x, y);
            break;
        case Variant::packed4:
            q6_matvec<K, 8, true><<<grid_size<8>(rows), threads, 0, stream>>>(weights, rows, x, y);
            break;
        case Variant::packed2:
            q6_matvec<K, 16, true><<<grid_size<16>(rows), threads, 0, stream>>>(weights, rows, x, y);
            break;
        case Variant::pair_native4:
            q6_matvec_pair<K, 8, false><<<(rows + 31) / 32, threads, 0, stream>>>(weights, rows, x, y);
            break;
        case Variant::pair_packed4:
            q6_matvec_pair<K, 8, true><<<(rows + 31) / 32, threads, 0, stream>>>(weights, rows, x, y);
            break;
        default:
            return hipErrorInvalidValue;
    }
    return hipGetLastError();
}

hipError_t launch_q6(Variant variant, int k, int rows, const uint8_t *weights,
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
