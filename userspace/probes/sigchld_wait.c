/* SPDX-License-Identifier: MIT
 * Static musl probe: temporary wait masks, pending SIGCHLD and mask restoration.
 * Build: x86_64-linux-musl-gcc -static -O2 -Wall -Wextra -Werror
 *        userspace/probes/sigchld_wait.c -o /tmp/sigchld_wait
 * Replace the compiler prefix with aarch64-linux-musl for that guest.
 * Uses Linux's documented raw ABI (man-pages pselect(2), poll(2),
 * epoll_wait(2), sigsuspend(2)); no libc/kernel implementation sources.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/epoll.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static volatile sig_atomic_t caught, watchdog;
static void handler(int sig) {
    if (sig == SIGCHLD) caught++;
    else watchdog++;
}
static long millis(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts)) exit(2);
    return ts.tv_sec * 1000L + ts.tv_nsec / 1000000;
}
static void delay(void) {
    struct timespec ts = {0, 50000000};
    while (nanosleep(&ts, &ts) && errno == EINTR) {}
}
enum kind { SELECT, POLL, EPOLL, SUSPEND };
static const char *names[] = {"pselect6", "ppoll", "epoll_pwait", "sigsuspend"};
static const uint64_t chld = UINT64_C(1) << (SIGCHLD - 1);

static int run(enum kind kind, int blocked, int pending_first, int inverse, int restart) {
    sigset_t original, baseline, after;
    sigemptyset(&baseline);
    if (!inverse) sigaddset(&baseline, SIGCHLD);
    if (sigprocmask(SIG_SETMASK, &baseline, &original)) exit(2);
    struct sigaction sa = {.sa_handler = handler, .sa_flags = restart ? SA_RESTART : 0};
    sigemptyset(&sa.sa_mask);
    if (sigaction(SIGCHLD, &sa, NULL)) exit(2);
    caught = watchdog = 0;
    int epfd = kind == EPOLL ? epoll_create1(0) : -1;
    if (kind == EPOLL && epfd < 0) exit(2);
    pid_t child = fork();
    if (child < 0) exit(2);
    if (!child) { delay(); _exit(0); }
    if (pending_first) {
        sigset_t pending;
        do {
            delay();
            if (sigpending(&pending)) exit(2);
        } while (!sigismember(&pending, SIGCHLD));
    }
    uint64_t mask = blocked ? chld : 0;
    struct { const uint64_t *mask; size_t size; } arg = {&mask, 8};
    struct timespec ts = {0, 300000000};
    struct epoll_event ev;
    alarm(2); /* a broken infinite wait becomes a reported FAIL */
    long start = millis(), rc;
    errno = 0;
    switch (kind) {
    case SELECT:
        rc = syscall(SYS_pselect6, 0, NULL, NULL, NULL, blocked ? &ts : NULL, &arg);
        break;
    case POLL:
        rc = syscall(SYS_ppoll, NULL, 0, blocked ? &ts : NULL, &mask, 8);
        break;
    case EPOLL:
        rc = syscall(SYS_epoll_pwait, epfd, &ev, 1, blocked ? 300 : -1, &mask, 8);
        break;
    default:
        rc = syscall(SYS_rt_sigsuspend, &mask, 8);
        break;
    }
    int err = errno;
    long elapsed = millis() - start;
    alarm(0);
    if (sigprocmask(SIG_SETMASK, NULL, &after)) exit(2);
    /* The inverse case may deliver the still-pending signal after restoring
     * the original unblocked mask. It must nevertheless return timeout. */
    int ok = !watchdog && sigismember(&after, SIGCHLD) == !inverse;
    if (blocked) ok &= rc == 0 && elapsed >= 250 && elapsed < 1000 && (inverse || caught == 0);
    else ok &= rc == -1 && err == EINTR && caught == 1 && elapsed < 1000;
    printf("%s %s %s%s%s restart=%d rc=%ld errno=%d handler=%d watchdog=%d elapsed=%ldms restored=%d\n",
           ok ? "PASS" : "FAIL", names[kind], blocked ? "blocked" : "unblocked",
           pending_first ? " pending-first" : " child-during-wait", inverse ? " inverse" : "",
           restart, rc, err, caught, watchdog, elapsed, sigismember(&after, SIGCHLD) == !inverse);
    /* Reap with SIGCHLD blocked, then clear it by unblocking before next case. */
    sigaddset(&baseline, SIGCHLD);
    sigprocmask(SIG_SETMASK, &baseline, NULL);
    int status;
    while (waitpid(child, &status, 0) < 0) if (errno != EINTR) exit(2);
    if (epfd >= 0) close(epfd);
    sigprocmask(SIG_SETMASK, &original, NULL);
    return !ok;
}

static int errors(enum kind kind) {
    sigset_t baseline, original, after;
    sigemptyset(&baseline);
    sigaddset(&baseline, SIGCHLD);
    sigprocmask(SIG_SETMASK, &baseline, &original);
    uint64_t mask = 0;
    struct { const uint64_t *mask; size_t size; } arg = {&mask, 8};
    struct timespec ts = {0, 0};
    struct epoll_event ev;
    long rc;
    int expect;
    errno = 0;
    if (kind == SELECT) {
        rc = syscall(SYS_pselect6, 1, (void *)1, NULL, NULL, &ts, &arg);
        expect = EFAULT;
    } else if (kind == POLL) {
        rc = syscall(SYS_ppoll, (void *)1, 1, &ts, &mask, 8);
        expect = EFAULT;
    } else {
        rc = syscall(SYS_epoll_pwait, -1, &ev, 1, 0, &mask, 8);
        expect = EBADF;
    }
    int err = errno;
    sigprocmask(SIG_SETMASK, NULL, &after);
    int ok = rc == -1 && err == expect && sigismember(&after, SIGCHLD);
    printf("%s %s error-restores-mask rc=%ld errno=%d restored=%d\n",
           ok ? "PASS" : "FAIL", names[kind], rc, err, sigismember(&after, SIGCHLD));
    sigprocmask(SIG_SETMASK, &original, NULL);
    return !ok;
}

static int blocked_read(int explicit_kill) {
    sigset_t baseline, original;
    sigemptyset(&baseline);
    sigaddset(&baseline, SIGCHLD);
    sigprocmask(SIG_SETMASK, &baseline, &original);
    caught = watchdog = 0;
    int fds[2];
    if (pipe(fds)) exit(2);
    pid_t parent = getpid(), writer = fork();
    if (writer < 0) exit(2);
    if (!writer) {
        close(fds[0]);
        for (int i = 0; i < 4; i++) delay();
        _exit(write(fds[1], "x", 1) == 1 ? 0 : 1);
    }
    pid_t child = fork();
    if (child < 0) exit(2);
    if (!child) { delay(); if (explicit_kill) kill(parent, SIGCHLD); _exit(0); }
    close(fds[1]);
    alarm(2);
    long start = millis();
    char c = 0;
    errno = 0;
    long rc = syscall(SYS_read, fds[0], &c, 1);
    int err = errno;
    long elapsed = millis() - start;
    alarm(0);
    /* The byte proves that read waited for its writer. AArch64's emulated
     * nanosleep ticks can round the writer's four short sleeps down. */
    int ok = rc == 1 && c == 'x' && caught == 0 && !watchdog && elapsed < 1000;
    printf("%s read blocked-SIGCHLD%s rc=%ld errno=%d handler=%d elapsed=%ldms\n",
           ok ? "PASS" : "FAIL", explicit_kill ? " kill" : " exit", rc, err, caught, elapsed);
    close(fds[0]);
    int status;
    while (waitpid(child, &status, 0) < 0) if (errno != EINTR) exit(2);
    while (waitpid(writer, &status, 0) < 0) if (errno != EINTR) exit(2);
    sigprocmask(SIG_SETMASK, &original, NULL);
    return !ok;
}
int main(void) {
    setbuf(stdout, NULL);
    struct sigaction sa = {.sa_handler = handler};
    sigemptyset(&sa.sa_mask);
    if (sigaction(SIGALRM, &sa, NULL)) return 2;
    int failed = 0;
    for (enum kind k = SELECT; k <= SUSPEND; k++) {
        failed += run(k, 0, 0, 0, 0);
        failed += run(k, 0, 1, 0, 1);
        if (k != SUSPEND) {
            failed += run(k, 1, 0, 0, 0);
            failed += run(k, 1, 0, 1, 0);
            failed += errors(k);
        }
    }
    failed += blocked_read(0);
    failed += blocked_read(1);
    printf("sigchld_wait: %d failures\n", failed);
    return !!failed;
}
