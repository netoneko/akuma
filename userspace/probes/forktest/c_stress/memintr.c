/* memintr.c — do memory syscalls answer EINTR while a handled signal lands?
 *
 * Linux never fails mmap, munmap, mprotect, madvise or mremap with EINTR, and a
 * raw brk answers a break, not an errno. musl's mmap does not retry, so an
 * EINTR there is a NULL from malloc: hx aborted with "memory allocation of N
 * bytes failed" with 14 GiB free (docs/archive/HX_MMAP_EINTR_ALLOC_ABORT.md).
 *
 * glue's prologue answered EINTR to every call off `never_interrupted` while
 * the thread's interrupt bit was set, and a process-directed signal (SIGWINCH
 * from a pty resize, here kill(getpid())) sets it between the post and the
 * handler's delivery. One thread loops the memory calls; another sends the
 * process a handled SIGWINCH as fast as it can.
 *
 *   memintr [seconds]        default 4
 *
 * Prints `PASS memintr ...` or `FAIL memintr ... mmap=N ...`, exit 0/1.
 * Unfixed amd64 kernel on yoga7, 2026-12-16: ~150 EINTRs in 4 s.
 *
 * Build: x86_64-linux-musl-gcc -O2 -static -pthread -o memintr memintr.c
 */
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

static atomic_long handled, sent;
static atomic_int stop;

static void on_sig(int s) { (void)s; atomic_fetch_add(&handled, 1); }

static void *killer(void *arg) {
    pid_t pid = getpid();
    (void)arg;
    while (!atomic_load(&stop)) {
        kill(pid, SIGWINCH);
        atomic_fetch_add(&sent, 1);
        for (volatile int i = 0; i < 200; i++) {}
    }
    return NULL;
}

int main(int argc, char **argv) {
    int secs = argc > 1 ? atoi(argv[1]) : 4;
    sigset_t only_main;
    struct sigaction sa = {0};
    sa.sa_handler = on_sig;
    sa.sa_flags = SA_RESTART;
    sigaction(SIGWINCH, &sa, NULL);

    /* The killer blocks SIGWINCH so the process-directed signal lands on the
     * thread doing the memory calls. */
    sigemptyset(&only_main);
    sigaddset(&only_main, SIGWINCH);
    pthread_sigmask(SIG_BLOCK, &only_main, NULL);
    pthread_t t;
    pthread_create(&t, NULL, killer, NULL);
    pthread_sigmask(SIG_UNBLOCK, &only_main, NULL);

    const char *names[] = {"mmap", "munmap", "mprotect", "madvise", "mremap", "brk"};
    long intr[6] = {0}, calls = 0;
    time_t end = time(NULL) + secs;
    while (time(NULL) < end) {
        void *p = mmap(NULL, 20480, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        calls++;
        if (p == MAP_FAILED) {
            if (errno == EINTR) intr[0]++;
            continue;
        }
        *(volatile char *)p = 1;
        if (mprotect(p, 4096, PROT_READ) && errno == EINTR) intr[2]++;
        if (madvise(p, 4096, MADV_DONTNEED) && errno == EINTR) intr[3]++;
        size_t len = 20480;
        void *q = mremap(p, 20480, 40960, MREMAP_MAYMOVE);
        if (q == MAP_FAILED) {
            if (errno == EINTR) intr[4]++;
        } else {
            p = q;
            len = 40960;
        }
        if (munmap(p, len) && errno == EINTR) intr[1]++;
        if (syscall(SYS_brk, 0) == -1 && errno == EINTR) intr[5]++;
        calls += 5;
    }
    atomic_store(&stop, 1);
    pthread_join(t, NULL);

    long total = 0;
    for (int i = 0; i < 6; i++) total += intr[i];
    printf("%s memintr: %ds calls=%ld signals_sent=%ld handled=%ld eintr=%ld", total ? "FAIL" : "PASS", secs,
           calls, atomic_load(&sent), atomic_load(&handled), total);
    for (int i = 0; i < 6; i++)
        if (intr[i]) printf(" %s=%ld", names[i], intr[i]);
    printf("\n");
    if (atomic_load(&handled) == 0) {
        printf("FAIL memintr: no signal was handled, so the probe tested nothing\n");
        return 1;
    }
    return total ? 1 : 0;
}
