#define _GNU_SOURCE
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/eventfd.h>
#include <time.h>
#include <unistd.h>
/* wakelat CORE: how late a thread pinned to CORE wakes. (1) 200 sleeps of 1 ms on CORE; (2) 200
 * eventfd wakes of a thread on CORE by a writer on core 0, one at a time. Prints the mean and worst
 * latency of each. Static musl, runs on Linux as the reference and on Akuma:
 *   x86_64-linux-musl-gcc -static -O2 -pthread -o wakelat wakelat.c
 * docs/archive/QEMU_KVM_ACCEL.md section 6 has the yoga's numbers. */
static int efd, core;
static volatile double sent;
static volatile int ready = -1;
static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec + t.tv_nsec / 1e9; }
static void pin(int c) { cpu_set_t s; CPU_ZERO(&s); CPU_SET(c, &s); if (sched_setaffinity(0, sizeof s, &s)) perror("setaffinity"); }
static void *waiter(void *a) {
    (void)a; pin(core);
    double sum = 0, worst = 0; int n = 200;
    for (int i = 0; i < n; i++) { double t0 = now(); usleep(1000); double d = now() - t0 - 0.001; sum += d; if (d > worst) worst = d; }
    printf("core %d: 1 ms sleep overshoot mean %.2f ms worst %.2f ms\n", core, sum / n * 1e3, worst * 1e3);
    sum = 0; worst = 0;
    for (int i = 0; i < n; i++) {
        ready = i;
        struct pollfd p = { efd, POLLIN, 0 };
        poll(&p, 1, 5000);
        double d = now() - sent; uint64_t v; read(efd, &v, 8);
        sum += d; if (d > worst) worst = d;
    }
    printf("core %d: eventfd wake from core 0: mean %.2f ms worst %.2f ms\n", core, sum / n * 1e3, worst * 1e3);
    return 0;
}
int main(int argc, char **argv) {
    core = argc > 1 ? atoi(argv[1]) : 1;
    efd = eventfd(0, EFD_NONBLOCK);
    pthread_t t; pthread_create(&t, 0, waiter, 0);
    pin(0);
    for (int i = 0; i < 200; i++) { while (ready != i) usleep(100); usleep(3000); uint64_t one = 1; sent = now(); write(efd, &one, 8); }
    pthread_join(t, 0);
    return 0;
}
