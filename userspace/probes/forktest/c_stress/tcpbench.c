// tcpbench - one TCP stream's throughput, with the socket buffer it is told to use.
//
//   tcpbench get HOST PORT PATH BUF [SECONDS]   plain HTTP GET, SO_RCVBUF=BUF
//   tcpbench put HOST PORT PATH BUF [SECONDS]   plain HTTP POST, SO_SNDBUF=BUF
//   tcpbench serve PORT                         the other end: a GET gets zeros, a POST is read, until it closes
//
// BUF 0 leaves the system's default. HOST may be a name. Prints the size getsockopt reports, the time to connect, the
// rate over the whole transfer and over its second half (past the sender's slow start), and the longest pause.
#define _GNU_SOURCE
#include <errno.h>
#include <netdb.h>
#include <netinet/in.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

static double now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec + t.tv_nsec / 1e9;
}

#define MARKS 4096
static struct { double t; long long n; } mark[MARKS];
static char buf[256 * 1024];

static int serve(int port) {
    int one = 1, l = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_port = htons(port)};
    signal(SIGCHLD, SIG_IGN);
    signal(SIGPIPE, SIG_IGN);
    setsockopt(l, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    if (bind(l, (void *)&a, sizeof a) || listen(l, 16)) return perror("listen"), 1;
    for (;;) {
        int s = accept(l, 0, 0);
        if (s < 0) return perror("accept"), 1;
        if (!fork()) {
            if (read(s, buf, sizeof buf) <= 0) _exit(1);
            if (*buf == 'P')
                while (read(s, buf, sizeof buf) > 0) {}
            else if (write(s, "HTTP/1.1 200 OK\r\n\r\n", 19) == 19) {
                memset(buf, 0, sizeof buf);
                while (write(s, buf, sizeof buf) > 0) {}
            }
            _exit(0);
        }
        close(s);
    }
}

int main(int c, char **v) {
    if (c == 3 && !strcmp(v[1], "serve")) return serve(atoi(v[2]));
    if (c < 6) return fprintf(stderr, "usage: tcpbench get|put HOST PORT PATH BUF [SECONDS] | serve PORT\n"), 2;
    int put = !strcmp(v[1], "put"), size = atoi(v[5]);
    double limit = c > 6 ? atof(v[6]) : 10;
    struct addrinfo want = {.ai_family = AF_INET, .ai_socktype = SOCK_STREAM}, *a;
    int e = getaddrinfo(v[2], v[3], &want, &a);
    if (e) return fprintf(stderr, "%s: %s\n", v[2], gai_strerror(e)), 1;
    int s = socket(AF_INET, SOCK_STREAM, 0), opt = put ? SO_SNDBUF : SO_RCVBUF;
    if (size && setsockopt(s, SOL_SOCKET, opt, &size, sizeof size)) perror("setsockopt");
    socklen_t l = sizeof size;
    getsockopt(s, SOL_SOCKET, opt, &size, &l);
    double t0 = now();
    if (connect(s, a->ai_addr, a->ai_addrlen)) return perror("connect"), 1;
    double t1 = now();
    int n = snprintf(buf, sizeof buf, "%s %s HTTP/1.1\r\nHost: %s\r\nUser-Agent: tcpbench\r\n%sConnection: close\r\n\r\n",
                     put ? "POST" : "GET", v[4], v[2], put ? "Content-Length: 1000000000000\r\n" : "");
    if (write(s, buf, n) != n) return perror("request"), 1;
    double last = now(), pause = 0, t = last;
    long long total = 0;
    int k = 0;
    char head[80] = "";
    while (t - t1 < limit) {
        ssize_t r = put ? write(s, buf, sizeof buf) : read(s, buf, sizeof buf);
        t = now();
        if (r <= 0) {
            if (r < 0) perror(put ? "write" : "read");
            break;
        }
        if (!total && !put) snprintf(head, sizeof head, "%.*s", (int)strcspn(buf, "\r\n"), buf);
        if (total && t - last > pause) pause = t - last;
        last = t;
        total += r;
        if (k < MARKS && (!k || t - mark[k - 1].t > 0.01)) mark[k].t = t, mark[k++].n = total;
    }
    double half = 0;
    for (int i = 0; i < k; i++)
        if (mark[i].t - t1 >= (last - t1) / 2 && last > mark[i].t) {
            half = (total - mark[i].n) / (last - mark[i].t);
            break;
        }
    printf("%s buf %8d  connect %5.1f ms  %7.2f MB in %5.2f s  %7.2f MB/s  second half %7.2f MB/s  pause %4.0f ms  %s\n", v[1],
           size, (t1 - t0) * 1e3, total / 1e6, last - t1, total / 1e6 / (last - t1), half / 1e6, pause * 1e3, head);
    return 0;
}
