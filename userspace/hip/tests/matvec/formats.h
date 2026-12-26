#pragma once

#include <cstddef>
#include <cstdint>
#include <cstring>
#include <vector>

namespace mv {

constexpr int block_k = 256;
constexpr int tile_rows = 4;
constexpr int wave_size = 32;
constexpr int threads = 128;

// Native GGUF byte offsets. All multi-byte fields are little-endian.
constexpr int q4_bytes = 144;
constexpr int q4_decoded_bytes = 148;
constexpr int q4_qs = 16;
constexpr int q6_bytes = 210;
constexpr int q6_qh = 128;
constexpr int q6_scales = 192;
constexpr int q6_d = 208;

enum class Variant { native4, packed4, packed2, decoded4, pair_native4, pair_packed4 };

#if defined(__HIP__)
#define MV_HD __host__ __device__
#else
#define MV_HD
#endif

MV_HD inline size_t tiled_block(int row, int block, int blocks) {
    return (size_t(row / tile_rows) * blocks + block) * tile_rows + row % tile_rows;
}

MV_HD inline size_t padded_blocks(int rows, int blocks) {
    return (size_t(rows) + tile_rows - 1) / tile_rows * tile_rows * blocks;
}

MV_HD inline size_t block_index(bool packed, int row, int block, int blocks) {
    return packed ? tiled_block(row, block, blocks) : size_t(row) * blocks + block;
}

MV_HD inline int q4_scale(const uint8_t *s, int g) {
    return g < 4 ? s[g] & 63 : (s[g + 4] & 15) | ((s[g - 4] >> 6) << 4);
}

MV_HD inline int q4_min(const uint8_t *s, int g) {
    return g < 4 ? s[g + 4] & 63 : (s[g + 4] >> 4) | ((s[g] >> 6) << 4);
}

#undef MV_HD

inline size_t packed_bytes(int bytes_per_block, int rows, int blocks) {
    return padded_blocks(rows, blocks) * bytes_per_block;
}

inline std::vector<uint8_t> repack_q4(const uint8_t *src, int rows, int blocks,
                                      bool decoded = false) {
    const size_t count = padded_blocks(rows, blocks);
    std::vector<uint8_t> dst(count * (decoded ? q4_decoded_bytes : q4_bytes));
    for (int row = 0; row < rows; ++row) {
        for (int b = 0; b < blocks; ++b) {
            const uint8_t *in = src + (size_t(row) * blocks + b) * q4_bytes;
            const size_t index = tiled_block(row, b, blocks);
            std::memcpy(dst.data() + 128 * index, in + q4_qs, 128);
            uint8_t *factors = dst.data() + 128 * count + 16 * index;
            if (decoded) {
                for (int pair = 0; pair < 4; ++pair) {
                    const int group = 2 * pair;
                    factors[4 * pair]     = uint8_t(q4_scale(in + 4, group));
                    factors[4 * pair + 1] = uint8_t(q4_scale(in + 4, group + 1));
                    factors[4 * pair + 2] = uint8_t(q4_min(in + 4, group));
                    factors[4 * pair + 3] = uint8_t(q4_min(in + 4, group + 1));
                }
                std::memcpy(dst.data() + 144 * count + 4 * index, in, 4);
            } else {
                std::memcpy(factors, in, 16);
            }
        }
    }
    return dst;
}

inline std::vector<uint8_t> repack_q6(const uint8_t *src, int rows, int blocks) {
    const size_t count = padded_blocks(rows, blocks);
    std::vector<uint8_t> dst(count * q6_bytes);
    for (int row = 0; row < rows; ++row) {
        for (int b = 0; b < blocks; ++b) {
            const uint8_t *in = src + (size_t(row) * blocks + b) * q6_bytes;
            const size_t index = tiled_block(row, b, blocks);
            uint8_t *ql = dst.data() + 128 * index;
            // Each 16-byte segment contains eight bytes from each low plane.
            for (int half = 0; half < 2; ++half) {
                for (int segment = 0; segment < 4; ++segment) {
                    const int j = 64 * half + 8 * segment;
                    std::memcpy(ql + 64 * half + 16 * segment, in + j, 8);
                    std::memcpy(ql + 64 * half + 16 * segment + 8, in + j + 32, 8);
                }
            }
            std::memcpy(dst.data() + 128 * count + 64 * index, in + q6_qh, 64);
            std::memcpy(dst.data() + 192 * count + 16 * index, in + q6_scales, 16);
            std::memcpy(dst.data() + 208 * count + 2 * index, in + q6_d, 2);
        }
    }
    return dst;
}

} // namespace mv
