#pragma once

#include "device.cuh"
#include <type_traits>

namespace mv {

constexpr int q4_lanes = 8;

template<Variant Layout>
struct Q4Slice {
    using Header = std::conditional_t<Layout == Variant::decoded4, U2, U4>;
    U4 nibble_words;
    Header header;
};

template<Variant Layout>
__device__ __forceinline__ Q4Slice<Layout> load_q4(const uint8_t *weights, int row, int block,
                                                  int blocks, size_t count, int lane) {
    constexpr bool packed = Layout != Variant::native4;
    const size_t index = block_index(packed, row, block, blocks);
    const uint8_t *header = packed ? weights + 128 * count + 16 * index
                                   : weights + q4_bytes * index;
    const uint8_t *qs = packed ? weights + 128 * index : header + q4_qs;
    if constexpr (Layout == Variant::decoded4) {
        const uint32_t dm = read<uint32_t, 4>(weights + 144 * count + 4 * index);
        const uint32_t pair = read<uint32_t, 4>(header + 4 * (lane / 2));
        return {read<U4, 16>(qs + lane * 16), {dm, pair}};
    } else {
        return {read<U4, 16>(qs + lane * 16), read<U4, 16>(header)};
    }
}

template<Variant Layout>
__device__ __forceinline__ float sum_q4(const Q4Slice<Layout> &tile, const H2 *x,
                                       const float *sums, int lane, float acc) {
    const int group = 2 * (lane / 2);
    const int pos = 16 * (lane % 2);
    const H2 *xlo = x + (32 * group + pos) / 2;
    const H2 *xhi = xlo + 16;
    float lo = 0;
    float hi = 0;
    #pragma unroll
    for (int i = 0; i < 4; ++i) {
        const uint32_t q = tile.nibble_words[i];
        lo = dot_word<0>(q & 0x0f0f0f0fu, xlo + 2 * i, lo);
        hi = dot_word<0>((q >> 4) & 0x0f0f0f0fu, xhi + 2 * i, hi);
    }
    const uint32_t dm = tile.header[0];
    uint32_t scale;
    uint32_t min;
    if constexpr (Layout == Variant::decoded4) {
        scale = tile.header[1];
        min = tile.header[1] >> 16;
    } else {
        const int shift = 8 * (group & 2);
        const uint32_t first_scale = tile.header[1] >> shift;
        const uint32_t first_min = tile.header[2] >> shift;
        const uint32_t last = tile.header[3] >> shift;
        const uint32_t upper = 0u - uint32_t(group >> 2);
        const uint32_t low_mask = ~upper & 0x3f3fu;
        const uint32_t high_mask = upper & 0xc0c0u;
        const uint32_t nibble_mask = upper & 0x0f0fu;
        scale = (first_scale & low_mask) | ((first_scale & high_mask) >> 2)
              | (last & nibble_mask);
        min = (first_min & low_mask) | ((first_min & high_mask) >> 2)
            | ((last >> 4) & nibble_mask);
    }
    // Each of the two lanes per group pair applies half the correction.
    const float min_term = float(uint8_t(min)) * sums[group]
                         + float(uint8_t(min >> 8)) * sums[group + 1];
    const float quant_term = float(uint8_t(scale)) * lo + float(uint8_t(scale >> 8)) * hi;
    const float correction = -0.5f * fp16_bits(uint16_t(dm >> 16));
    return __builtin_fmaf(fp16_bits(uint16_t(dm)), quant_term,
                          __builtin_fmaf(correction, min_term, acc));
}

} // namespace mv
