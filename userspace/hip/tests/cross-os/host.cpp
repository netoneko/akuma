// The same GPU code object on any HIP runtime: xos FILE.hipfb. Registered by hand, as clang's host half would.
#include <cstdio>
#include <cstdlib>
#include <cstdint>
#include <cmath>
#include <vector>
#include <chrono>
#include <string>
#include <functional>
#include <algorithm>
struct dim3 { uint32_t x, y, z; };
extern "C" { void **__hipRegisterFatBinary(const void *); void __hipRegisterFunction(void **, const void *, char *, const char *, unsigned, void *, void *, void *, void *, int *);
int hipLaunchKernel(const void *, dim3, dim3, void **, size_t, void *); int hipMalloc(void **, size_t); int hipFree(void *); int hipMemcpy(void *, const void *, size_t, int); int hipDeviceSynchronize(); int hipMemset(void *, int, size_t); }
static void ck(int e, const char *w) { if (e) { printf("%s: hip error %d\n", w, e); exit(1); } }
static char slots[16]; static void **H;
static const void *reg(int i, const char *n) { __hipRegisterFunction(H, &slots[i], (char *)n, n, -1, 0, 0, 0, 0, 0); return &slots[i]; }
template<class... A> static void run(const void *f, uint32_t gx, uint32_t gy, uint32_t block, A... a) { void *p[] = {&a...}; ck(hipLaunchKernel(f, {gx, gy, 1}, {block, 1, 1}, p, 0, nullptr), "launch"); }
static double now() { return std::chrono::duration<double, std::micro>(std::chrono::steady_clock::now().time_since_epoch()).count(); }
// best and median of 7 trains of n
static void t(const char *what, int n, double bytes, const std::function<void(int)> &f) {
    std::vector<double> v; f(0); ck(hipDeviceSynchronize(), "sync");
    for (int r = 0; r < 7; ++r) { double a = now(); for (int i = 0; i < n; ++i) f(i); ck(hipDeviceSynchronize(), "sync"); v.push_back((now() - a) / n); }
    std::sort(v.begin(), v.end()); printf("%-34s %9.2f us  median %9.2f", what, v[0], v[3]); if (bytes) printf("  %6.1f GB/s", bytes / v[0] / 1e3); printf("\n"); fflush(stdout);
}
static uint8_t *mem(size_t n) { void *p; ck(hipMalloc(&p, n), "malloc"); return (uint8_t *)p; }
static uint8_t *noise(size_t n, bool small) { std::vector<uint8_t> h(n); uint32_t s = 1; for (auto &b : h) { s = s * 1664525u + 1013904223u; b = s >> 24; } if (small) for (auto &b : h) b &= 0x33; uint8_t *p = mem(n); ck(hipMemcpy(p, h.data(), n, 1), "copy"); return p; }
int main(int c, char **v) {
    FILE *f = fopen(v[1], "rb"); fseek(f, 0, SEEK_END); size_t n = ftell(f); rewind(f); void *img = aligned_alloc(4096, (n + 4095) / 4096 * 4096); if (fread(img, 1, n, f) != n) return 1;
    static struct { uint32_t magic, version; const void *bin; void *x; } w = {0x48495046, 1, img, 0}; H = __hipRegisterFatBinary(&w);
    auto *noop = reg(0, "t_noop"), *rd = reg(1, "t_read"), *chase = reg(2, "t_chase"), *pages = reg(3, "t_pages"), *alu = reg(4, "t_alu"), *wr = reg(5, "t_write");
    auto *q4g = reg(6, N_Q4G), *q4d = reg(7, N_Q4D), *q6 = reg(8, N_Q6), *mm = reg(9, N_MM);
    uint32_t *out = (uint32_t *)mem(4096);
    for (int i = 0; i < 40; ++i) run(alu, 512, 1, 256, out, 5u); hipDeviceSynchronize();
    { double b = 1e9; for (int r = 0; r < 9; ++r) { double a = now(); for (int i = 0; i < 4; ++i) run(alu, 1024, 1, 256, out, 5u); hipDeviceSynchronize(); b = std::min(b, (now() - a) / 4); } printf("alu: %.1f us, GFXCLK about %.0f MHz\n", b, 1024. * 8 * 32000 * 1.03 / 8 / b); }
    t("noop, train of 1000", 1000, 0, [&](int) { run(noop, 1, 1, 256, 1); });
    t("noop, launch and sync", 1, 0, [&](int) { run(noop, 1, 1, 256, 1); });
    mem(4 << 20); // past the 2 MiB that Akuma maps uncached
    const size_t big = 256u << 20; uint8_t *B = mem(big); ck(hipMemset(B, 0x35, big), "memset");
    for (size_t kb : {128, 512, 1024, 1536, 2048, 4096, 16384, 262144}) { char s[64]; sprintf(s, "read %zu KiB, repeated", kb); int rounds = kb < 4096 ? 16 : 1; t(s, kb > 100000 ? 2 : 20, kb * 1024. * rounds, [&](int) { run(rd, kb / 64, 1, 256, (const uint8_t *)B, out, rounds); }); }
    for (size_t kb : {64, 1024}) { char s[64]; sprintf(s, "write then read %zu KiB", kb); t(s, 20, 0, [&](int i) { run(wr, 64, 1, 256, (uint32_t *)B, kb * 256, uint32_t(i)); run(rd, kb / 64, 1, 256, (const uint8_t *)B, out, 1); }); }
    for (size_t mb : {1, 8, 64, 256}) { int np = mb * 256; std::vector<uint32_t> h(mb << 18); std::vector<uint32_t> o(np); for (int i = 0; i < np; ++i) o[i] = i; uint32_t s = 7; for (int i = np - 1; i > 0; --i) { s = s * 1664525u + 1013904223u; std::swap(o[i], o[(s >> 8) % i]); } for (int i = 0; i < np; ++i) h[size_t(i) << 10] = o[i]; ck(hipMemcpy(B, h.data(), mb << 20, 1), "copy");
        char q[64]; sprintf(q, "chase 4 KiB pages of %zu MiB, /step", mb); std::vector<double> z; for (int r = 0; r < 5; ++r) { double a = now(); run(chase, 1, 1, 256, (const uint8_t *)B, out, np, 4096, 2000); hipDeviceSynchronize(); z.push_back((now() - a) / 2000); } printf("%-34s %9.3f us\n", q, *std::min_element(z.begin(), z.end())); }
    for (size_t mb : {8, 256}) { char s[64]; sprintf(s, "random pages of %zu MiB, 2M loads", mb); t(s, 1, 2097152 * 64., [&](int) { run(pages, 256, 1, 256, (const uint8_t *)B, out, int(mb * 256), 4096, 32); }); }
    hipFree(B);
    const int k = 2048, rows = 7680, W = 6; const size_t nb = size_t(rows) * 8 * 144; std::vector<uint8_t *> g(W), nat(2 * W); for (auto &p : g) p = noise(2 * nb, true); for (auto &p : nat) p = noise(nb, true);
    float *x = (float *)mem(7680 * 4 * 512), *y = (float *)mem(size_t(rows) * 4 * 512); std::vector<float> hx(7680); for (int i = 0; i < 7680; ++i) hx[i] = ((i * 7919) % 2001 - 1000) / 9000.f; hipMemcpy(x, hx.data(), 7680 * 4, 1); hipMemset((char *)x + 7680 * 4, 0, 7680 * 4 * 511);
    t("read a gate/up pair, 17.7 MB", 24, 2 * nb, [&](int i) { run(rd, 2 * nb / 65536, 1, 256, (const uint8_t *)g[i % W], out, 1); });
    t("q4 gate/up 2048x7680", 24, 2 * nb, [&](int i) { run(q4g, rows / 16, 1, 128, (const uint8_t *)g[i % W], rows, (const float *)x, y); });
    t("q4 down 7680x2048", 24, 2048. * 30 * 144, [&](int i) { run(q4d, 64, 1, 128, (const uint8_t *)g[i % W], 2048, (const float *)x, y); });
    t("q6 down 7680x2048", 24, 2048. * 30 * 210, [&](int i) { run(q6, 32, 1, 256, (const uint8_t *)g[i % W], (const float *)x, y, 7680, 2048); });
    t("wmma gate/up, 8 columns", 24, 2 * nb, [&](int i) { run(mm, 60, 1, 256, (const uint8_t *)nat[2 * (i % W)], (const uint8_t *)nat[2 * (i % W) + 1], (const void *)x, y, k, rows, 8); });
    t("wmma gate/up, 512 columns", 4, 0, [&](int i) { run(mm, 60, 8, 256, (const uint8_t *)nat[2 * (i % W)], (const uint8_t *)nat[2 * (i % W) + 1], (const void *)x, y, k, rows, 512); });
    double a = now(); int L = 0; for (; L < 3000; ++L) run(q4g, rows / 16, 1, 128, (const uint8_t *)g[L % W], rows, (const float *)x, y); hipDeviceSynchronize(); printf("%-34s %9.2f us\n", "q4 gate/up, train of 3000", (now() - a) / L);
}
