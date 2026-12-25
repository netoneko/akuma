#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <pthread.h>
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { PAGE = 4096, HUGE = 512 * PAGE, PASSES = 20, WORKERS = 8 };
static const size_t gib = (size_t)1 << 30;

static void require(int ok, const char *what)
{
    if (!ok) {
        fprintf(stderr, "%s failed (errno=%d)\n", what, errno);
        exit(1);
    }
}

static double now(void)
{
    struct timespec t;
    require(clock_gettime(CLOCK_MONOTONIC, &t) == 0, "clock_gettime");
    return t.tv_sec + t.tv_nsec * 1e-9;
}

static long faults(void)
{
    struct rusage usage;
    if (getrusage(RUSAGE_SELF, &usage) != 0)
        return -1;
    return usage.ru_minflt + usage.ru_majflt;
}

static int advice_for(const char *mode)
{
    if (!strcmp(mode, "willneed")) return MADV_WILLNEED;
    if (!strcmp(mode, "sequential")) return MADV_SEQUENTIAL;
    if (!strcmp(mode, "huge")) return MADV_HUGEPAGE;
    return -1;
}

static void filewalk(const char *path, const char *mode)
{
    int fd = open(path, O_RDONLY);
    require(fd >= 0, "open");
    require(lseek(fd, 0, SEEK_END) >= (off_t)gib, "file length");
    long before = faults();
    double start = now();
    int flags = MAP_PRIVATE;
    if (!strcmp(mode, "populate")) flags |= MAP_POPULATE;
    const volatile unsigned char *p = mmap(NULL, gib, PROT_READ, flags, fd, 0);
    require(p != MAP_FAILED, "mmap");
    double mapped = now();
    int advice = advice_for(mode);
    if (advice >= 0)
        require(madvise((void *)p, gib, advice) == 0, "madvise");
    double advised = now();
    unsigned sum = 0;
    for (size_t i = 0; i < gib; i += PAGE)
        sum += p[i];
    double finished = now();
    long after = faults();
    printf("file %s pid=%d mmap=%.6f advice=%.6f walk=%.6f total=%.6f faults=%ld sum=%u\n",
           mode, getpid(), mapped - start, advised - mapped, finished - advised,
           finished - start, before < 0 || after == 0 ? -1 : after - before, sum);
    require(munmap((void *)p, gib) == 0, "munmap");
    close(fd);
}

struct stream {
    const uint64_t *p;
    size_t words;
    uint64_t sum;
};

static void *stream_read(void *arg)
{
    struct stream *s = arg;
    uint64_t sum = 0;
    for (int pass = 0; pass < PASSES; ++pass) {
        // Force a new load of each word on each pass while allowing vectorization.
        __asm__ volatile("" ::: "memory");
        for (size_t i = 0; i < s->words; ++i)
            sum += s->p[i];
    }
    s->sum = sum;
    return NULL;
}

static void bandwidth(const uint64_t *p, int n)
{
    pthread_t threads[WORKERS];
    struct stream streams[WORKERS];
    uint64_t sum = 0;
    size_t words = gib / sizeof(*p) / n;
    double start = now();
    for (int i = 0; i < n; ++i) {
        streams[i] = (struct stream){p + i * words, words, 0};
        if (n == 1)
            stream_read(&streams[i]);
        else
            require(pthread_create(&threads[i], NULL, stream_read, &streams[i]) == 0,
                    "pthread_create");
    }
    for (int i = 0; i < n; ++i) {
        if (n > 1)
            require(pthread_join(threads[i], NULL) == 0, "pthread_join");
        sum += streams[i].sum;
    }
    double elapsed = now() - start;
    require(sum == (gib / PAGE) * PASSES, "stream checksum");
    printf("stream threads=%d passes=%d seconds=%.6f GB/s=%.3f sum=%" PRIu64 "\n",
           n, PASSES, elapsed, gib * (double)PASSES / elapsed * 1e-9, sum);
}

static void anonwalk(const char *mode)
{
    long before = faults();
    double start = now();
    int flags = MAP_PRIVATE | MAP_ANONYMOUS;
    if (!strcmp(mode, "populate")) flags |= MAP_POPULATE;
    uint64_t *p = mmap(NULL, gib, PROT_READ | PROT_WRITE, flags, -1, 0);
    require(p != MAP_FAILED, "mmap");
    double mapped = now();
    int advice = advice_for(mode);
    if (advice >= 0)
        require(madvise(p, gib, advice) == 0, "madvise");
    double advised = now();
    for (size_t i = 0; i < gib / sizeof(*p); i += PAGE / sizeof(*p))
        p[i] = 1;
    double touched = now();
    long after = faults();
    printf("anon %s pid=%d mmap=%.6f advice=%.6f touch=%.6f total=%.6f faults=%ld aligned2m=%d\n",
           mode, getpid(), mapped - start, advised - mapped, touched - advised,
           touched - start, before < 0 || after == 0 ? -1 : after - before,
           (uintptr_t)p % HUGE == 0);
    bandwidth(p, 1);
    bandwidth(p, WORKERS);
    require(munmap(p, gib) == 0, "munmap");
}

static sigjmp_buf fault_return;

static void caught_fault(int sig)
{
    (void)sig;
    siglongjmp(fault_return, 1);
}

static void check_fault(volatile unsigned char *p, int write)
{
    if (sigsetjmp(fault_return, 1) == 0) {
        if (write)
            *p = 91;
        else
            (void)*p;
        require(0, "expected SIGSEGV");
    }
}

static void correctness(void)
{
    size_t len = 4 * HUGE;
    void *reservation = mmap(NULL, len + 2 * HUGE, PROT_NONE,
                             MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    require(reservation != MAP_FAILED, "aligned reservation");
    uintptr_t base = ((uintptr_t)reservation + HUGE - 1) & ~(uintptr_t)(HUGE - 1);
    volatile unsigned char *p = mmap((void *)base, len, PROT_READ | PROT_WRITE,
                                    MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED, -1, 0);
    require(p == (void *)base, "aligned mmap");
    (void)madvise((void *)p, len, MADV_HUGEPAGE);
    for (size_t i = 0; i < len; i += PAGE)
        p[i] = (unsigned char)(1 + i / PAGE % 127);

    // Fork while every 2 MiB span is still intact.
    pid_t child = fork();
    require(child >= 0, "fork");
    if (child == 0) {
        require(p[PAGE] == 2 && p[2 * HUGE] == 9, "child initial contents");
        p[PAGE] = 170;
        p[2 * HUGE] = 171;
        _exit(p[PAGE] == 170 && p[2 * HUGE] == 171 ? 0 : 1);
    }
    p[2 * PAGE] = 190;
    int status;
    require(waitpid(child, &status, 0) == child && WIFEXITED(status) &&
            WEXITSTATUS(status) == 0, "child writes");
    require(p[PAGE] == 2 && p[2 * PAGE] == 190 && p[2 * HUGE] == 9, "parent contents");

    struct sigaction sa = { .sa_handler = caught_fault };
    sigemptyset(&sa.sa_mask);
    require(sigaction(SIGSEGV, &sa, NULL) == 0, "sigaction");
    require(mprotect((void *)(p + HUGE + PAGE), PAGE, PROT_READ) == 0, "partial mprotect");
    require(p[HUGE + PAGE] == 6, "read after mprotect");
    check_fault(p + HUGE + PAGE, 1);
    p[HUGE + 2 * PAGE] = 201;
    require(munmap((void *)(p + 2 * HUGE + PAGE), PAGE) == 0, "partial munmap");
    check_fault(p + 2 * HUGE + PAGE, 0);
    require(p[2 * HUGE] == 9 && p[2 * HUGE + 2 * PAGE] == 11, "munmap neighbors");
    require(madvise((void *)(p + 3 * HUGE + PAGE), PAGE, MADV_DONTNEED) == 0,
            "partial DONTNEED");
    require(p[3 * HUGE + PAGE] == 0 && p[3 * HUGE + 2 * PAGE] == 15, "DONTNEED contents");
    require(munmap(reservation, len + 2 * HUGE) == 0, "final munmap");
    puts("correctness PASS");
}

int main(int argc, char **argv)
{
    if (argc == 4 && !strcmp(argv[1], "file"))
        filewalk(argv[2], argv[3]);
    else if (argc == 3 && !strcmp(argv[1], "anon"))
        anonwalk(argv[2]);
    else if (argc == 2 && !strcmp(argv[1], "correctness"))
        correctness();
    else {
        fprintf(stderr, "usage: %s file PATH plain|willneed|sequential|populate | "
                        "anon plain|willneed|sequential|populate|huge | correctness\n", argv[0]);
        return 2;
    }
    return 0;
}
