// Reuse the benchmark's layout, quantization helpers and FP16 baseline.
#ifndef D_T
#define D_T 2
#endif
#pragma clang diagnostic push
// The original main relies on implicit return 0. Renaming it removes that rule.
#pragma clang diagnostic ignored "-Wreturn-type"
#define main narrow_original_bench_main
#include "../bench-mm_few_v2.hip"
#undef main
#pragma clang diagnostic pop

#include "q4k_iu8_wmma.cuh"

#include <cmath>
#include <cstring>
#include <random>
#include <vector>

namespace {
constexpr int check_blocks = narrow_k / block_k;

struct NarrowCase {
    int rows;
    std::vector<uint8_t> weights;
    std::vector<float> x;
};

NarrowCase make_case(int rows, int cols) {
    std::mt19937 rng(0x3a7dbd19u);
    NarrowCase sample{rows, std::vector<uint8_t>(size_t(rows) * check_blocks * q4_bytes),
                      std::vector<float>(size_t(cols) * narrow_k)};
    for (size_t b = 0; b < size_t(rows) * check_blocks; ++b) {
        auto *block = sample.weights.data() + b * q4_bytes;
        for (int i = 0; i < q4_bytes; ++i) {
            block[i] = uint8_t(rng());
        }
        const uint16_t d = uint16_t(0x1800u | (rng() & 0x07ffu));
        const uint16_t m = uint16_t(0x1600u | (rng() & 0x07ffu));
        block[0] = uint8_t(d);
        block[1] = uint8_t(d >> 8);
        block[2] = uint8_t(m);
        block[3] = uint8_t(m >> 8);
    }
    for (size_t i = 0; i < sample.x.size(); ++i) {
        sample.x[i] = float(int(rng() % 4097) - 2048) / 1024.0f;
    }
    for (int c = 0; c < cols; ++c) {
        float *x = sample.x.data() + c * narrow_k;
        // Exercise zero, signed one-hot and positive affine-min groups.
        std::fill_n(x, 3 * narrow_q8_group, 0.0f);
        x[narrow_q8_group + 16 + c % 16] = -1.5f;
        std::fill_n(x + 2 * narrow_q8_group, narrow_q8_group, 0.75f);
    }
    return sample;
}

template<class T>
T *device_alloc(size_t count) {
    T *p;
    ck(hipMalloc(reinterpret_cast<void **>(&p), count * sizeof(T)));
    return p;
}

template<int Cols>
void prepare(const float *x, NarrowQ8<Cols> *q8) {
    constexpr int groups = (narrow_groups * Cols * 8 + threads - 1) / threads;
    narrow_q8_prepare<Cols><<<groups, threads>>>(x, q8);
}

template<int Cols, int Tiles, bool Packed>
void product(const uint8_t *w, const NarrowQ8<Cols> *q8, float *y, int rows) {
    constexpr int rows_per_group = threads / 32 * 16 * Tiles;
    narrow_q4k_iu8<Cols, Tiles, Packed><<<(rows + rows_per_group - 1) / rows_per_group, threads>>>(
        w, q8, y, rows);
}

template<int Cols>
void check_product(const NarrowCase &sample, const NarrowQ8<Cols> &q8, const float *y) {
    // Validate the packing/quantization first. The matmul oracle then uses the
    // exact prepared bytes, independent of the WMMA fragment mapping.
    std::vector<float> xhat(sample.x.size());
    for (int c = 0; c < Cols; ++c) {
        for (int g = 0; g < narrow_groups; ++g) {
            const int start = c * narrow_k + 32 * g;
            float amax = 0;
            for (int j = 0; j < 32; ++j) {
                amax = std::max(amax, std::fabs(sample.x[start + j]));
            }
            const NarrowF2 ds = q8.meta[g][c % 2].ds[c / 2];
            const float scale = ds[0];
            int sum = 0;
            bool valid = std::fabs(scale - amax / 127.0f) <= 1e-7f;
            for (int j = 0; j < 32; ++j) {
                const uint32_t word = q8.q[g][j / 16][c].words[j / 4 % 4];
                const int raw = (word >> (8 * (j % 4))) & 255u;
                const int q = raw >= 128 ? raw - 256 : raw;
                sum += q;
                xhat[start + j] = float(q) * scale;
                // Either nearest integer is valid if target FP32 math rounds
                // an exact half-integer in the opposite direction.
                const double target = amax > 0 ? 127.0 * sample.x[start + j] / amax : 0.0;
                valid &= std::fabs(double(q) - target) <= 0.50002;
            }
            valid &= std::fabs(ds[1] - float(sum) * scale) <= 1e-6f;
            if (!valid) {
                std::fprintf(stderr, "Q8 check failed at column %d group %d\n", c, g);
                std::exit(1);
            }
        }
    }

    double max_error = 0.0;
    double q8_error2 = 0.0;
    double f32_norm2 = 0.0;
    for (int r = 0; r < sample.rows; ++r) {
        for (int c = 0; c < Cols; ++c) {
            double ref = 0.0, full = 0.0, magnitude = 0.0;
            for (int b = 0; b < check_blocks; ++b) {
                const uint8_t *w = sample.weights.data() + (r * check_blocks + b) * q4_bytes;
                const uint16_t bd = uint16_t(w[0]) | (uint16_t(w[1]) << 8);
                const uint16_t bm = uint16_t(w[2]) | (uint16_t(w[3]) << 8);
                const double d = double(__builtin_bit_cast(_Float16, bd));
                const double m = double(__builtin_bit_cast(_Float16, bm));
                for (int g = 0; g < 8; ++g) {
                    const uint8_t *s = w + 4;
                    const int sg = g < 4 ? s[g] & 63 : (s[g + 4] & 15) | ((s[g - 4] >> 6) << 4);
                    const int mg = g < 4 ? s[g + 4] & 63 : (s[g + 4] >> 4) | ((s[g] >> 6) << 4);
                    for (int j = 0; j < 32; ++j) {
                        const int q = (w[q4_qs + 32 * (g / 2) + j] >> (4 * (g % 2))) & 15;
                        const size_t k = size_t(c) * narrow_k + b * block_k + 32 * g + j;
                        const double a = d * sg * q - m * mg;
                        ref += a * xhat[k];
                        full += a * sample.x[k];
                        magnitude += (std::fabs(d * sg * q) + std::fabs(m * mg)) *
                                     std::fabs(double(xhat[k]));
                    }
                }
            }
            const float actual = y[size_t(c) * sample.rows + r];
            const double error = std::fabs(double(actual) - ref);
            if (!(error <= 1e-5 + 4e-6 * magnitude)) {
                std::fprintf(stderr, "product check failed at row %d column %d: got %g, expected %g\n",
                             r, c, double(actual), ref);
                std::exit(1);
            }
            max_error = std::max(max_error, error);
            q8_error2 += (ref - full) * (ref - full);
            f32_norm2 += full * full;
        }
    }
    std::printf("  max kernel error %.3g, Q8 relative L2 error %.3g\n",
                max_error, std::sqrt(q8_error2 / f32_norm2));
}

template<class F>
double best_wall_us(F run) {
    double best = 1e30;
    for (int i = -2; i < 25; ++i) {
        const auto start = std::chrono::steady_clock::now();
        run();
        ck(hipGetLastError());
        ck(hipDeviceSynchronize());
        if (i >= 0) {
            best = std::min(best, std::chrono::duration<double, std::micro>(
                                  std::chrono::steady_clock::now() - start).count());
        }
    }
    return best;
}

template<int Cols, int Tiles, bool Packed>
void run_case(int rows, bool check_only) {
    const NarrowCase sample = make_case(rows, Cols);
    const size_t x_size = sample.x.size();
    const size_t y_size = size_t(rows) * Cols;
    uint8_t *native = device_alloc<uint8_t>(sample.weights.size());
    uint8_t *packed = nullptr;
    float *x = device_alloc<float>(x_size);
    float *y = device_alloc<float>(y_size);
    auto *q8 = device_alloc<NarrowQ8<Cols>>(1);
    ck(hipMemcpy(native, sample.weights.data(), sample.weights.size(), hipMemcpyHostToDevice));
    ck(hipMemcpy(x, sample.x.data(), x_size * sizeof(float), hipMemcpyHostToDevice));

    if constexpr (Packed) {
        packed = device_alloc<uint8_t>(padded_blocks(rows, check_blocks) * q4_bytes);
        const int blocks = rows * check_blocks;
        repack_blocks<false><<<(blocks + threads - 1) / threads, threads>>>(
            native, packed, rows, check_blocks);
        ck(hipGetLastError());
        ck(hipDeviceSynchronize());
    }
    const uint8_t *w = Packed ? packed : native;
    auto prep = [&] { prepare<Cols>(x, q8); };
    auto mul = [&] { product<Cols, Tiles, Packed>(w, q8, y, rows); };
    const double prep_us = check_only ? 0 : best_wall_us(prep);
    const double mul_us = check_only ? 0 : best_wall_us(mul);
    const double combo_us = check_only ? 0 : best_wall_us([&] { prep(); mul(); });
    std::printf("%d cols, %d rows, T=%d, %s\n", Cols, rows, Tiles, Packed ? "packed4" : "native");
    if (check_only) {
        prep();
        ck(hipGetLastError());
        ck(hipMemset(y, 0xff, y_size * sizeof(float)));
        mul();
        ck(hipGetLastError());
        ck(hipDeviceSynchronize());
        NarrowQ8<Cols> hq;
        std::vector<float> hy(y_size);
        ck(hipMemcpy(&hq, q8, sizeof(hq), hipMemcpyDeviceToHost));
        ck(hipMemcpy(hy.data(), y, y_size * sizeof(float), hipMemcpyDeviceToHost));
        check_product(sample, hq, hy.data());
    } else {
        std::printf("  Q8 prep %.2f us, product %.2f us, prep + product %.2f us",
                    prep_us, mul_us, combo_us);
        if constexpr (Cols <= 8) {
            const double baseline = best_wall_us([&] {
                mm_few<narrow_k, false, Packed, false, Tiles>
                    <<<(rows + 64 * Tiles - 1) / (64 * Tiles), threads>>>(
                        w, nullptr, x, y, rows, Cols);
            });
            std::printf(", mm_few %.2f us", baseline);
        }
        std::printf("\n");
    }

    if (packed) {
        ck(hipFree(packed));
    }
    ck(hipFree(native));
    ck(hipFree(x));
    ck(hipFree(y));
    ck(hipFree(q8));
}

template<int Cols>
void run_columns(bool check_only) {
    if (check_only) {
        run_case<Cols, 1, false>(17, true);
        run_case<Cols, 2, true>(129, true);
        return;
    }
    for (int rows : {16, 512, 2048, 6144}) {
        run_case<Cols, 1, true>(rows, false);
        run_case<Cols, 2, true>(rows, false);
    }
    run_case<Cols, 2, false>(6144, false);
}
}

int main(int argc, char **argv) {
    const bool check_only = argc == 2 && std::strcmp(argv[1], "--check") == 0;
    if (argc > 1 && !check_only) {
        std::fprintf(stderr, "usage: %s [--check]\n", argv[0]);
        return 2;
    }
    run_columns<2>(check_only);
    run_columns<3>(check_only);
    run_columns<4>(check_only);
    run_columns<8>(check_only);
    run_columns<16>(check_only);
}
