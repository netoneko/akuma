// avx512probe: does AVX-512 state work, and survive switches and signals?
//
// Not built by build.rs. Build it static with musl and run it on the machine:
//
//   gcc -static -O2 -mavx512f -pthread -o avx512probe avx512probe.c
//   ./avx512probe [THREADS] [ROUNDS]
//
// Checks, in order (docs/archive/AMD64_AVX512_STATE.md):
//   1. cpuid leaf 7 advertises AVX-512F and XCR0 (xgetbv) enables opmask,
//      ZMM_Hi256 and Hi16_ZMM. Before the fix XCR0 was 0x7 and step 2 died
//      with #UD.
//   2. One AVX-512 instruction runs.
//   3. THREADS threads (default 2 per online CPU) each load their own pattern
//      into zmm0-31 and k0-7, then alternate sched_yield calls with GPR-only
//      spin loops (preempted by the tick), ROUNDS times, then store and compare.
//      A kernel that saves less than the full image hands one thread's upper
//      zmm halves, zmm16-31 or opmasks to another, or zeroes them.
//   4. The same with a signal: the handler overwrites every zmm and k register
//      and returns; rt_sigreturn must bring the pattern back.
//
// Exit 0 when all pass; otherwise the number of the first failing check.
// Runs the same on Linux, which is the reference.

#include <cpuid.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>

#define NZ 32
#define NK 8

struct regs {
    uint64_t z[NZ][8] __attribute__((aligned(64)));
    uint64_t k[NK];
};

// Every zmm and k register as one clobber list.
#define ZMM_CLOBBERS                                                                         \
    "xmm0", "xmm1", "xmm2", "xmm3", "xmm4", "xmm5", "xmm6", "xmm7", "xmm8", "xmm9", "xmm10", \
        "xmm11", "xmm12", "xmm13", "xmm14", "xmm15", "xmm16", "xmm17", "xmm18", "xmm19",     \
        "xmm20", "xmm21", "xmm22", "xmm23", "xmm24", "xmm25", "xmm26", "xmm27", "xmm28",     \
        "xmm29", "xmm30", "xmm31", "k0", "k1", "k2", "k3", "k4", "k5", "k6", "k7"

#define LOAD_Z(n) "vmovdqu64 " #n "*64(%[in]), %%zmm" #n "\n\t"
#define STORE_Z(n) "vmovdqu64 %%zmm" #n ", " #n "*64(%[out])\n\t"
#define LOAD_K(n) "kmovq " #n "*8+2048(%[in]), %%k" #n "\n\t"
#define STORE_K(n) "kmovq %%k" #n ", " #n "*8+2048(%[out])\n\t"
#define ALL_Z(M)                                                                             \
    M(0) M(1) M(2) M(3) M(4) M(5) M(6) M(7) M(8) M(9) M(10) M(11) M(12) M(13) M(14) M(15)    \
        M(16) M(17) M(18) M(19) M(20) M(21) M(22) M(23) M(24) M(25) M(26) M(27) M(28) M(29)  \
            M(30) M(31)
#define ALL_K(M) M(0) M(1) M(2) M(3) M(4) M(5) M(6) M(7)

_Static_assert(sizeof(((struct regs *)0)->z) == 2048, "k follows the 32 zmm at 2048");

// Load `in`, then `rounds` times: a sched_yield syscall and a GPR-only spin of
// `spin` iterations. Then store into `out`. Nothing between load and store
// touches a vector register, so any difference is the kernel's.
static void hold(const struct regs *in, struct regs *out, long rounds, long spin) {
    __asm__ volatile(
        ALL_Z(LOAD_Z) ALL_K(LOAD_K)
        "1:\n\t"
        "test %[rounds], %[rounds]\n\t"
        "jz 3f\n\t"
        "mov $24, %%eax\n\t" // sched_yield
        "syscall\n\t"
        "mov %[spin], %%rdx\n\t"
        "2:\n\t"
        "dec %%rdx\n\t"
        "jnz 2b\n\t"
        "dec %[rounds]\n\t"
        "jmp 1b\n\t"
        "3:\n\t"
        ALL_Z(STORE_Z) ALL_K(STORE_K)
        : [rounds] "+r"(rounds)
        : [in] "r"(in), [out] "r"(out), [spin] "r"(spin)
        : "rax", "rcx", "rdx", "r11", "memory", "cc", ZMM_CLOBBERS);
}

// Load `in`, send this thread `sig` with tgkill (delivered on the way out of
// the syscall), store into `out`.
static void hold_across_signal(const struct regs *in, struct regs *out, long pid, long tid, long sig) {
    __asm__ volatile(
        ALL_Z(LOAD_Z) ALL_K(LOAD_K)
        "mov $234, %%eax\n\t" // tgkill
        "mov %[pid], %%rdi\n\t"
        "mov %[tid], %%rsi\n\t"
        "mov %[sig], %%rdx\n\t"
        "syscall\n\t"
        ALL_Z(STORE_Z) ALL_K(STORE_K)
        :
        : [in] "r"(in), [out] "r"(out), [pid] "r"(pid), [tid] "r"(tid), [sig] "r"(sig)
        : "rax", "rcx", "rdx", "rdi", "rsi", "r11", "memory", "cc", ZMM_CLOBBERS);
}

static void pattern(struct regs *r, uint64_t seed) {
    for (int i = 0; i < NZ; i++)
        for (int j = 0; j < 8; j++)
            r->z[i][j] = (seed << 32) ^ ((uint64_t)i << 16) ^ ((uint64_t)j << 8) ^ 0xA5A5000000000000ull;
    for (int i = 0; i < NK; i++)
        r->k[i] = (seed << 40) ^ ((uint64_t)i * 0x0101010101ull) ^ 0x5Aull;
}

// The first difference, or 0.
static int differs(const struct regs *want, const struct regs *got, char *what, size_t n) {
    for (int i = 0; i < NZ; i++)
        for (int j = 0; j < 8; j++)
            if (want->z[i][j] != got->z[i][j]) {
                snprintf(what, n, "zmm%d qword %d: want %#llx got %#llx", i, j,
                         (unsigned long long)want->z[i][j], (unsigned long long)got->z[i][j]);
                return 1;
            }
    for (int i = 0; i < NK; i++)
        if (want->k[i] != got->k[i]) {
            snprintf(what, n, "k%d: want %#llx got %#llx", i, (unsigned long long)want->k[i],
                     (unsigned long long)got->k[i]);
            return 1;
        }
    return 0;
}

struct job {
    int id;
    long rounds;
    int failed;
    char what[128];
};

static void *worker(void *arg) {
    struct job *j = arg;
    struct regs *in = aligned_alloc(64, sizeof *in), *out = aligned_alloc(64, sizeof *out);
    pattern(in, (uint64_t)j->id + 1);
    for (int pass = 0; pass < 8 && !j->failed; pass++) {
        memset(out, 0, sizeof *out);
        hold(in, out, j->rounds, 20000);
        j->failed = differs(in, out, j->what, sizeof j->what);
    }
    free(in);
    free(out);
    return NULL;
}

static volatile sig_atomic_t handled;

static void clobber(int sig) {
    (void)sig;
    // Every zmm to all-ones and every opmask to zero: what the interrupted code
    // gets back if the kernel does not restore the frame's image.
    __asm__ volatile(
        "vpternlogq $0xff, %%zmm0, %%zmm0, %%zmm0\n\t"
#define COPY(n) "vmovdqa64 %%zmm0, %%zmm" #n "\n\t"
        COPY(1) COPY(2) COPY(3) COPY(4) COPY(5) COPY(6) COPY(7) COPY(8) COPY(9) COPY(10)
        COPY(11) COPY(12) COPY(13) COPY(14) COPY(15) COPY(16) COPY(17) COPY(18) COPY(19)
        COPY(20) COPY(21) COPY(22) COPY(23) COPY(24) COPY(25) COPY(26) COPY(27) COPY(28)
        COPY(29) COPY(30) COPY(31)
#undef COPY
        "kxorq %%k0, %%k0, %%k0\n\t"
        "kxorq %%k1, %%k1, %%k1\n\t"
        "kxorq %%k2, %%k2, %%k2\n\t"
        "kxorq %%k3, %%k3, %%k3\n\t"
        "kxorq %%k4, %%k4, %%k4\n\t"
        "kxorq %%k5, %%k5, %%k5\n\t"
        "kxorq %%k6, %%k6, %%k6\n\t"
        "kxorq %%k7, %%k7, %%k7\n\t" ::
            : ZMM_CLOBBERS);
    handled = 1;
}

int main(int argc, char **argv) {
    long ncpu = sysconf(_SC_NPROCESSORS_ONLN);
    int threads = argc > 1 ? atoi(argv[1]) : (int)(ncpu > 0 ? 2 * ncpu : 4);
    long rounds = argc > 2 ? atol(argv[2]) : 200;
    unsigned a, b, c, d, lo, hi;

    __cpuid_count(7, 0, a, b, c, d);
    unsigned avx512f = (b >> 16) & 1;
    __asm__ volatile("xgetbv" : "=a"(lo), "=d"(hi) : "c"(0));
    unsigned long long xcr0 = ((unsigned long long)hi << 32) | lo;
    __cpuid_count(0xd, 0, a, b, c, d);
    printf("1. cpuid AVX512F=%u XCR0=%#llx xsave size=%u\n", avx512f, xcr0, b);
    if (!avx512f) {
        printf("   this CPU has no AVX-512F: nothing to check\n");
        return 0;
    }
    if ((xcr0 & 0xe0) != 0xe0) {
        printf("FAIL 1: AVX-512F advertised but XCR0 leaves its state off\n");
        return 1;
    }

    struct regs *in = aligned_alloc(64, sizeof *in), *out = aligned_alloc(64, sizeof *out);
    char what[128];
    pattern(in, 0x77);
    hold(in, out, 0, 0);
    if (differs(in, out, what, sizeof what)) {
        printf("FAIL 2: load/store with no kernel entry: %s\n", what);
        return 2;
    }
    printf("2. AVX-512 instructions run\n");

    printf("3. %d threads x %ld rounds (yield + spin) on %ld CPUs\n", threads, rounds, ncpu);
    struct job *jobs = calloc((size_t)threads, sizeof *jobs);
    pthread_t *tids = calloc((size_t)threads, sizeof *tids);
    for (int i = 0; i < threads; i++) {
        jobs[i].id = i;
        jobs[i].rounds = rounds;
        pthread_create(&tids[i], NULL, worker, &jobs[i]);
    }
    int bad = 0;
    for (int i = 0; i < threads; i++) {
        pthread_join(tids[i], NULL);
        if (jobs[i].failed) {
            printf("FAIL 3: thread %d: %s\n", i, jobs[i].what);
            bad = 1;
        }
    }
    if (bad)
        return 3;
    printf("   all threads kept their zmm0-31 and k0-7\n");

    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = clobber;
    sigaction(SIGUSR1, &sa, NULL);
    long pid = getpid(), tid = syscall(SYS_gettid);
    for (int i = 0; i < 100; i++) {
        handled = 0;
        pattern(in, 0x1000 + (uint64_t)i);
        memset(out, 0, sizeof *out);
        hold_across_signal(in, out, pid, tid, SIGUSR1);
        if (!handled) {
            printf("FAIL 4: the signal was not delivered\n");
            return 4;
        }
        if (differs(in, out, what, sizeof what)) {
            printf("FAIL 4: after a handler that clobbered them (round %d): %s\n", i, what);
            return 4;
        }
    }
    printf("4. 100 signals: the handler's clobbers were undone by rt_sigreturn\n");
    printf("PASS\n");
    return 0;
}
