#include "formats.h"
#ifndef MATVEC_HOST_ONLY
#include "matvec.h"
#endif

#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <iterator>
#include <limits>
#include <random>
#include <stdexcept>
#include <string_view>

namespace {

using namespace mv;
using Clock = std::chrono::steady_clock;
using Bytes = std::vector<uint8_t>;

enum class Kind { q4, q6, gate };

struct Shape {
    const char *name;
    Kind kind;
    int k, rows;
};

constexpr Shape shapes[] = {
    {"q4-attn-gate", Kind::q4, 2048, 16},
    {"q4-kv",        Kind::q4, 2048, 512},
    {"q4-square",    Kind::q4, 2048, 2048},
    {"q4-conv-in",   Kind::q4, 2048, 6144},
    {"q4-ffn-up",    Kind::q4, 2048, 7680},
    {"q4-down",      Kind::q4, 7680, 2048},
    {"q6-v",         Kind::q6, 2048, 512},
    {"q6-down",      Kind::q6, 7680, 2048},
    {"q6-head",      Kind::q6, 2048, 128000},
    {"q4-swiglu",    Kind::gate, 2048, 7680},
};

constexpr int block_bytes(Kind kind) {
    return kind == Kind::q6 ? q6_bytes : q4_bytes;
}

[[maybe_unused]] double micros(Clock::time_point start, Clock::time_point stop = Clock::now()) {
    return std::chrono::duration<double, std::micro>(stop - start).count();
}

float from_half(const uint8_t *p) {
    const uint16_t bits = uint16_t(unsigned(p[0]) | (unsigned(p[1]) << 8));
    return float(__builtin_bit_cast(_Float16, bits));
}

void put_half(uint8_t *p, uint16_t bits) {
    p[0] = uint8_t(bits);
    p[1] = uint8_t(bits >> 8);
}

Bytes make_weights(Kind kind, size_t count, std::mt19937 &rng) {
    const int stride = block_bytes(kind);
    Bytes w(count * stride);
    for (size_t b = 0; b < count; ++b) {
        uint8_t *p = w.data() + b * stride;
        for (int i = 0; i < stride; i += 4) {
            const uint32_t bits = rng();
            for (int j = 0; j < 4 && i + j < stride; ++j) {
                p[i + j] = uint8_t(bits >> (j * 8));
            }
        }
        if (kind == Kind::q6) {
            put_half(p + q6_d, uint16_t((b % 4 == 0 ? 0x8000u : 0u) | (0x0500u + (rng() & 255u))));
        } else {
            put_half(p, uint16_t(0x0c00u + (rng() & 255u)));
            put_half(p + 2, uint16_t(0x0c00u + (rng() & 255u)));
        }
    }
    return w;
}

struct Parts {
    const uint8_t *qs;
    const uint8_t *hi;
    const uint8_t *scales;
    float d, dmin;
};

Parts native_parts(const uint8_t *block, Kind kind) {
    if (kind == Kind::q6) {
        return {block, block + q6_qh, block + q6_scales, from_half(block + q6_d), 0};
    }
    return {block + q4_qs, nullptr, block + 4, from_half(block), from_half(block + 2)};
}

Parts packed_parts(const Bytes &w, Kind kind, size_t count, size_t b) {
    if (kind == Kind::q6) {
        return {w.data() + 128 * b, w.data() + 128 * count + 64 * b,
                w.data() + 192 * count + 16 * b, from_half(w.data() + 208 * count + 2 * b), 0};
    }
    const uint8_t *h = w.data() + 128 * count + 16 * b;
    return {w.data() + 128 * b, nullptr, h + 4, from_half(h), from_half(h + 2)};
}

template<bool Packed>
float weight(const Parts &p, Kind kind, int j) {
    if (kind != Kind::q6) {
        const int group = j / 32;
        const int q = (p.qs[32 * (group / 2) + j % 32] >> (4 * (group % 2))) & 15;
        return p.d * float(q4_scale(p.scales, group) * q) - p.dmin * float(q4_min(p.scales, group));
    }

    const int group = j / 32;
    const int half = group / 4;
    const int col = j % 32;
    const int qlo = Packed ? 64 * half + 16 * (col / 8) + 8 * (group % 2) + col % 8
                           : 64 * half + 32 * (group % 2) + col;
    const int lo = (p.qs[qlo] >> (4 * ((group / 2) % 2))) & 15;
    const int hi = (p.hi[32 * half + col] >> (2 * (group % 4))) & 3;
    const int scale = static_cast<int8_t>(p.scales[j / 16]);
    return p.d * float(scale * ((lo | (hi << 4)) - 32));
}

Bytes repack(const Bytes &w, Kind kind, int rows, int blocks) {
    return kind == Kind::q6 ? repack_q6(w.data(), rows, blocks) : repack_q4(w.data(), rows, blocks);
}

void self_test() {
    constexpr int rows = 7;
    constexpr int blocks = 3;
    constexpr size_t count = rows * blocks;
    std::mt19937 rng(417);
    for (Kind kind : {Kind::q4, Kind::q6}) {
        const Bytes src = make_weights(kind, count, rng);
        const Bytes packed = repack(src, kind, rows, blocks);
        for (int row = 0; row < rows; ++row) {
            for (int b = 0; b < blocks; ++b) {
                const auto a = native_parts(src.data() + (row * blocks + b) * block_bytes(kind), kind);
                const auto m = packed_parts(packed, kind, padded_blocks(rows, blocks),
                                            tiled_block(row, b, blocks));
                for (int j = 0; j < block_k; ++j) {
                    if (weight<false>(a, kind, j) != weight<true>(m, kind, j)) {
                        throw std::runtime_error("Repack changed a decoded weight");
                    }
                }
            }
        }
    }
    const Bytes q4_src = make_weights(Kind::q4, count, rng);
    const Bytes decoded = repack_q4(q4_src.data(), rows, blocks, true);
    const size_t padded = padded_blocks(rows, blocks);
    if (decoded.size() != padded * q4_decoded_bytes) {
        throw std::runtime_error("Expanded Q4_K buffer size mismatch");
    }
    for (int row = 0; row < rows; ++row) {
        for (int b = 0; b < blocks; ++b) {
            const uint8_t *in = q4_src.data() + (row * blocks + b) * q4_bytes;
            const size_t idx = tiled_block(row, b, blocks);
            const uint8_t *factors = decoded.data() + 128 * padded + 16 * idx;
            if (std::memcmp(in, decoded.data() + 144 * padded + 4 * idx, 4) ||
                std::memcmp(in + q4_qs, decoded.data() + 128 * idx, 128)) {
                throw std::runtime_error("Expanded Q4_K changed payload or superblock factors");
            }
            for (int g = 0; g < 8; ++g) {
                const uint8_t *pair = factors + 4 * (g / 2);
                if (pair[g % 2] != q4_scale(in + 4, g) || pair[2 + g % 2] != q4_min(in + 4, g)) {
                    throw std::runtime_error("Expanded Q4_K changed a group scale or minimum");
                }
            }
        }
    }

    uint8_t q4[q4_bytes] = {};
    put_half(q4, 0x3c00);                         // d = 1
    put_half(q4 + 2, 0x3800);                     // dmin = 0.5
    q4[4] = 0x85;                                 // scale 0 = 5, scale 4 high bits = 2
    q4[8] = 0xc3;                                 // min 0 = 3, min 4 high bits = 3
    q4[12] = 0x97;                                // scale 4 = 39, min 4 = 57
    q4[q4_qs] = 0x04;
    q4[q4_qs + 64] = 0x02;
    if (weight<false>(native_parts(q4, Kind::q4), Kind::q4, 0) != 18.5f ||
        weight<false>(native_parts(q4, Kind::q4), Kind::q4, 128) != 49.5f) {
        throw std::runtime_error("Q4_K format test failed");
    }

    uint8_t q6[q6_bytes] = {};
    put_half(q6 + q6_d, 0x3800);                  // d = 0.5
    q6[64 + 32 + 19] = 0xa1;
    q6[q6_qh + 32 + 19] = 0xc0;                   // upper bits of group 7 = 3
    q6[q6_scales + 15] = 0xfd;                    // signed scale = -3
    if (weight<false>(native_parts(q6, Kind::q6), Kind::q6, 243) != -39.0f) {
        throw std::runtime_error("Q6_K format test failed");
    }
}

#ifndef MATVEC_HOST_ONLY
struct Results {
    double full = 0;
    double rounded = 0;
    double magnitude = 0;
};

Results reference_row(const uint8_t *w, const float *x, const float *xh, int k, Kind kind) {
    Results result;
    for (int base = 0; base < k; base += block_k, w += block_bytes(kind)) {
        const Parts p = native_parts(w, kind);
        for (int j = 0; j < block_k; ++j) {
            const double q = weight<false>(p, kind, j);
            result.full += q * x[base + j];
            const double product = q * xh[base + j];
            result.rounded += product;
            result.magnitude += std::abs(product);
        }
    }
    return result;
}

std::vector<Results> reference(const Shape &s, const Bytes &w, const Bytes &up,
                               const std::vector<float> &x) {
    const size_t stride = size_t(s.k / block_k) * block_bytes(s.kind);
    std::vector<float> xh(x.size());
    for (int j = 0; j < s.k; ++j) {
        xh[j] = float(_Float16(x[j]));
    }
    std::vector<Results> result(s.rows);
    for (int row = 0; row < s.rows; ++row) {
        const size_t off = size_t(row) * stride;
        Results r = reference_row(w.data() + off, x.data(), xh.data(), s.k, s.kind);
        if (s.kind == Kind::gate) {
            const Results u = reference_row(up.data() + off, x.data(), xh.data(), s.k, s.kind);
            const double silu = r.rounded / (1 + std::exp(-r.rounded));
            const double magnitude = 1.1 * r.magnitude * std::abs(u.rounded)
                                   + u.magnitude * std::abs(silu);
            r = {r.full / (1 + std::exp(-r.full)) * u.full, silu * u.rounded, magnitude};
        }
        result[row] = r;
    }
    return result;
}

void check(hipError_t code, const char *step) {
    if (code != hipSuccess) {
        std::fprintf(stderr, "%s failed (%d)\n", step, int(code));
        throw std::runtime_error("HIP call failed");
    }
}

template<class T>
struct Device {
    T *ptr = nullptr;
    explicit Device(size_t count) {
        if (count) {
            check(hipMalloc(reinterpret_cast<void **>(&ptr), count * sizeof(T)), "hipMalloc");
        }
    }
    Device(const Device &) = delete;
    Device &operator=(const Device &) = delete;
    ~Device() {
        if (ptr) {
            (void) hipFree(ptr);
        }
    }
};

__global__ void empty() {}

struct Choice {
    Variant id;
    const char *name;
};

constexpr Choice choices[] = {
    {Variant::native4, "native4"}, {Variant::packed4, "packed4"}, {Variant::packed2, "packed2"},
    {Variant::decoded4, "decoded4"}, {Variant::pair_native4, "pairn4"}, {Variant::pair_packed4, "pairp4"},
};

bool supports(Kind kind, Variant id) {
    return kind == Kind::q6 ? id != Variant::decoded4 : id != Variant::packed2;
}

Variant storage(Variant id) {
    switch (id) {
        case Variant::packed2:
        case Variant::pair_packed4: return Variant::packed4;
        case Variant::pair_native4: return Variant::native4;
        default: return id;
    }
}

struct Options {
    int iters = 12;
    bool warm = false;
    std::string_view shape, variant;
};

bool time_variant(const Shape &s, const Choice &choice, const Options &opt, const Device<uint8_t> &w,
                  const Device<uint8_t> &up, size_t stride, size_t rotations, size_t useful_bytes,
                  const Device<float> &x, const Device<float> &y, const std::vector<Results> &refs) {
    auto run = [&](size_t rotation) {
        const uint8_t *p = w.ptr + stride * rotation;
        if (s.kind == Kind::gate) {
            check(launch_q4_gate(choice.id, s.k, s.rows, p, up.ptr + stride * rotation, x.ptr, y.ptr),
                  "q4 gate/up launch");
        } else if (s.kind == Kind::q4) {
            check(launch_q4(choice.id, s.k, s.rows, p, x.ptr, y.ptr), "q4 launch");
        } else {
            check(launch_q6(choice.id, s.k, s.rows, p, x.ptr, y.ptr), "q6 launch");
        }
        check(hipDeviceSynchronize(), "kernel synchronize");
    };

    // A missing store must fail even when the previous variant had correct results.
    check(hipMemset(y.ptr, 0xff, size_t(s.rows) * sizeof(float)), "reset output");
    run(0);
    std::vector<float> actual(s.rows);
    check(hipMemcpy(actual.data(), y.ptr, actual.size() * sizeof(float), hipMemcpyDeviceToHost),
          "copy results");

    double max_full = 0;
    double max_rounded = 0;
    int bad_rows = 0;
    for (int row = 0; row < s.rows; ++row) {
        const double got = actual[row];
        const Results &ref = refs[row];
        const double err = std::abs(got - ref.rounded);
        if (!std::isfinite(got)) {
            max_full = max_rounded = std::numeric_limits<double>::infinity();
            ++bad_rows;
            continue;
        }
        max_full = std::max(max_full, std::abs(got - ref.full));
        max_rounded = std::max(max_rounded, err);
        if (err > 3e-6 + 3e-6 * ref.magnitude) {
            if (bad_rows == 0) {
                std::fprintf(stderr, "%s %s row %d: got %.9g, FP16-input reference %.9g\n",
                             s.name, choice.name, row, got, ref.rounded);
            }
            ++bad_rows;
        }
    }

    std::vector<double> timings;
    timings.reserve(opt.iters);
    for (int i = 0; i < opt.iters; ++i) {
        const auto start = Clock::now();
        run((size_t(i) + 1) % rotations);
        timings.push_back(micros(start));
    }
    std::sort(timings.begin(), timings.end());
    const double median =
        (timings[(timings.size() - 1) / 2] + timings[timings.size() / 2]) / 2;
    const size_t physical = stride * (s.kind == Kind::gate ? 2 : 1);
    std::printf("%-13s (%d,%d) %-7s %8.2f us med %8.2f us min %7.2f GB/s "
                "%7.2f layout GB/s max abs FP32 %.6g FP16 %.6g bad %d copies %zu\n",
                s.name, s.k, s.rows, choice.name, median, timings.front(),
                useful_bytes / (median * 1000.0), physical / (median * 1000.0),
                max_full, max_rounded, bad_rows, rotations);
    return bad_rows == 0;
}

bool bench(const Shape &s, const Options &opt) {
    const int blocks = s.k / block_k;
    const size_t count = size_t(s.rows) * blocks;
    const bool fused = s.kind == Kind::gate;
    std::mt19937 rng(412);
    const Bytes w = make_weights(s.kind, count, rng);
    const Bytes u = fused ? make_weights(s.kind, count, rng) : Bytes{};
    std::vector<float> x(s.k);
    for (float &v : x) {
        v = float(int(rng() & 65535u) - 32768) / 49157.0f;
    }
    const auto refs = reference(s, w, u, x);
    const Device<float> dev_x(x.size()), dev_y(s.rows);
    check(hipMemcpy(dev_x.ptr, x.data(), x.size() * sizeof(float), hipMemcpyHostToDevice),
          "copy activation");

    bool ok = true;
    for (Variant layout : {Variant::native4, Variant::packed4, Variant::decoded4}) {
        bool needed = false;
        for (const Choice &choice : choices) {
            needed |= supports(s.kind, choice.id) && storage(choice.id) == layout
                   && (opt.variant.empty() || opt.variant == choice.name);
        }
        if (!needed) {
            continue;
        }
        const auto start = Clock::now();
        const bool packed = layout != Variant::native4;
        const auto pack = [&](const Bytes &src) {
            return layout == Variant::decoded4 ? repack_q4(src.data(), s.rows, blocks, true)
                                              : repack(src, s.kind, s.rows, blocks);
        };
        const Bytes wp = packed ? pack(w) : Bytes{};
        const Bytes up = packed && fused ? pack(u) : Bytes{};
        if (packed) {
            const char *form = layout == Variant::decoded4 ? "decoded4" : "packed4";
            std::printf("%s %s CPU repack %.3f ms, wrote %.3f MB\n", s.name, form,
                        micros(start) / 1e3, (wp.size() + up.size()) / 1e6);
        }
        const Bytes &src = packed ? wp : w;
        const Bytes &src_up = packed ? up : u;
        const size_t total = src.size() + src_up.size();
        constexpr size_t cache_test_bytes = 8 * 1024 * 1024;
        const size_t rotations = opt.warm ? 1 : (cache_test_bytes + total - 1) / total;
        const size_t stride = (src.size() + 15) & ~size_t(15);
        const Device<uint8_t> dev_w(stride * rotations);
        const Device<uint8_t> dev_up(fused ? stride * rotations : 0);
        for (size_t i = 0; i < rotations; ++i) {
            check(hipMemcpy(dev_w.ptr + stride * i, src.data(), src.size(), hipMemcpyHostToDevice),
                  "copy weights");
            if (fused) {
                check(hipMemcpy(dev_up.ptr + stride * i, src_up.data(), src_up.size(), hipMemcpyHostToDevice),
                      "copy up weights");
            }
        }
        for (const Choice &choice : choices) {
            if (supports(s.kind, choice.id) && storage(choice.id) == layout &&
                (opt.variant.empty() || opt.variant == choice.name)) {
                ok &= time_variant(s, choice, opt, dev_w, dev_up, stride, rotations,
                                   w.size() + u.size(), dev_x, dev_y, refs);
            }
        }
    }
    return ok;
}

Options parse(int argc, char **argv) {
    Options opt;
    for (int i = 1; i < argc; ++i) {
        const std::string_view arg = argv[i];
        if (arg == "--warm") {
            opt.warm = true;
        } else if (arg == "--shape" && i + 1 < argc) {
            opt.shape = argv[++i];
        } else if (arg == "--variant" && i + 1 < argc) {
            opt.variant = argv[++i];
        } else if (arg == "--iters" && i + 1 < argc) {
            char *end;
            const long value = std::strtol(argv[++i], &end, 10);
            if (*end || value < 1 || value > 10000) {
                throw std::runtime_error("--iters must be from 1 to 10000");
            }
            opt.iters = int(value);
        } else {
            throw std::runtime_error("Usage: matvec-bench [--shape NAME] [--variant native4|packed4|packed2|decoded4] [--iters N] [--warm]");
        }
    }
    if (!opt.shape.empty() &&
        std::none_of(std::begin(shapes), std::end(shapes), [&](const Shape &s) { return s.name == opt.shape; })) {
        throw std::runtime_error("Unknown shape");
    }
    if (!opt.variant.empty() &&
        std::none_of(std::begin(choices), std::end(choices), [&](const Choice &c) { return c.name == opt.variant; })) {
        throw std::runtime_error("Unknown variant");
    }
    return opt;
}

bool selected(const Shape &s, const Options &opt) {
    if (!opt.shape.empty() && opt.shape != s.name) {
        return false;
    }
    return std::any_of(std::begin(choices), std::end(choices), [&](const Choice &c) {
        return supports(s.kind, c.id) && (opt.variant.empty() || opt.variant == c.name);
    });
}
#endif

} // namespace

int main(int argc, char **argv) {
    try {
        self_test();
        std::puts("Native format and repack checks passed.");
#ifdef MATVEC_HOST_ONLY
        (void) argc;
        (void) argv;
        return 0;
#else
        if (argc == 2 && std::string_view(argv[1]) == "--host-check") {
            return 0;
        }
        const Options opt = parse(argc, argv);
        if (std::none_of(std::begin(shapes), std::end(shapes), [&](const Shape &s) { return selected(s, opt); })) {
            throw std::runtime_error("Variant does not support selected shape");
        }
        empty<<<1, threads>>>();
        check(hipGetLastError(), "empty launch");
        check(hipDeviceSynchronize(), "empty synchronize");
        const auto start = Clock::now();
        for (int i = 0; i < 64; ++i) {
            empty<<<1, threads>>>();
            check(hipGetLastError(), "empty launch");
            check(hipDeviceSynchronize(), "empty synchronize");
        }
        std::printf("Mean empty round trip %.2f us\n", micros(start) / 64.0);
        bool ok = true;
        for (const Shape &s : shapes) {
            if (selected(s, opt)) {
                ok &= bench(s, opt);
            }
        }
        return ok ? 0 : 1;
#endif
    } catch (const std::exception &err) {
        std::fprintf(stderr, "%s\n", err.what());
        return 1;
    }
}
