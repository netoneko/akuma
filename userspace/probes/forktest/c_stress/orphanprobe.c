// orphanprobe — are a dead process's children handed to init and reaped?
//
// Usage: orphanprobe exit|kill|pipe. A middle process forks two grandchildren, then dies by
// _exit(3), SIGKILL or SIGPIPE: Z exits at once (already a zombie when the middle dies), L exits
// 1 s later. The probe waits for the middle, then reads /proc/<pid>/stat of both every 0.2 s for
// 6 s and prints their state and ppid. Linux (the oracle) and Akuma both print ppid 1 and
// `RESULT <mode>: both reaped` within ~1 s, herd being init. A stuck orphan prints
// `NOT reaped after 6 s` and exits 1.
//
// Written 2026-12-26 for FUTURE_WORK O3 (zombies with ppid 0 seen once on the yoga7); it showed
// reparenting and herd's orphan sweep work on all three exit paths.
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/wait.h>
static void st(int pid, char *state, int *ppid) {
    char p[64], b[512]; snprintf(p, sizeof p, "/proc/%d/stat", pid);
    FILE *f = fopen(p, "r"); *state = '-'; *ppid = -1;
    if (!f) return;
    if (fgets(b, sizeof b, f)) { char *r = strrchr(b, ')'); if (r) sscanf(r + 2, "%c %d", state, ppid); }
    fclose(f);
}
int main(int argc, char **argv) {
    const char *mode = argc > 1 ? argv[1] : "exit";
    int pfd[2], info[2]; pipe(info);
    pid_t mid = fork();
    if (mid == 0) {
        pid_t z = fork(); if (z == 0) _exit(0);
        pid_t l = fork(); if (l == 0) { sleep(1); _exit(0); }
        int pids[2] = { z, l }; write(info[1], pids, sizeof pids);
        usleep(200000);  // z is a zombie by now
        if (!strcmp(mode, "kill")) kill(getpid(), SIGKILL);
        if (!strcmp(mode, "pipe")) { signal(SIGPIPE, SIG_DFL); pipe(pfd); close(pfd[0]); write(pfd[1], "x", 1); }
        _exit(3);
    }
    int pids[2]; read(info[0], pids, sizeof pids);
    int s; waitpid(mid, &s, 0);
    printf("%s: middle %d ended %s %d; z=%d l=%d\n", mode, mid, WIFSIGNALED(s) ? "signal" : "exit",
           WIFSIGNALED(s) ? WTERMSIG(s) : WEXITSTATUS(s), pids[0], pids[1]);
    for (int t = 0; t <= 30; t++) {
        char sz, sl; int pz, pl; st(pids[0], &sz, &pz); st(pids[1], &sl, &pl);
        if (t % 5 == 0 || (sz == '-' && sl == '-'))
            printf("  t=%.1fs z: %c ppid %d   l: %c ppid %d\n", t / 10.0 * 2, sz, pz, sl, pl);
        if (sz == '-' && sl == '-') { printf("RESULT %s: both reaped\n", mode); return 0; }
        usleep(200000);
    }
    printf("RESULT %s: NOT reaped after 6 s\n", mode); return 1;
}
