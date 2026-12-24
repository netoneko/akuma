#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>
/* slirpsock: the socket calls libslirp (QEMU's user network) makes, each of which Akuma once got
 * wrong. Over loopback; prints PASS/FAIL per check, exits non-zero on any FAIL. Static musl, runs on
 * Linux as the reference and on Akuma:
 *   x86_64-linux-musl-gcc -static -O2 -o slirpsock slirpsock.c
 * docs/archive/MSG_ERRQUEUE_ATE_DATAGRAMS.md. */
static int fails;
static void check(const char *what, int ok, const char *detail) {
    printf("%s %s (%s)\n", ok ? "PASS" : "FAIL", what, detail);
    fails += !ok;
}
int main(void) {
    char b[64], c[256], d[96];
    struct sockaddr_in a = { .sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK) };
    socklen_t l = sizeof a;

    /* 1. UDP: an empty error queue answers EAGAIN, and the pending datagram survives the ask. */
    int u = socket(AF_INET, SOCK_DGRAM, 0), one = 1;
    setsockopt(u, IPPROTO_IP, 11 /* IP_RECVERR */, &one, sizeof one);
    bind(u, (void *)&a, sizeof a);
    getsockname(u, (void *)&a, &l);
    sendto(u, "hello", 5, 0, (void *)&a, sizeof a);
    struct pollfd p = { u, POLLIN, 0 };
    poll(&p, 1, 1000);
    struct iovec v = { b, sizeof b };
    struct msghdr m = { .msg_iov = &v, .msg_iovlen = 1, .msg_control = c, .msg_controllen = sizeof c };
    ssize_t e = recvmsg(u, &m, MSG_ERRQUEUE);
    int en = errno;
    ssize_t r = recvfrom(u, b, sizeof b, MSG_DONTWAIT, 0, 0);
    snprintf(d, sizeof d, "errqueue %zd errno %d, then data %zd", e, e < 0 ? en : 0, r);
    check("udp MSG_ERRQUEUE leaves the datagram", e < 0 && en == EAGAIN && r == 5, d);

    /* 2. TCP: a zero-length send sends nothing; the peer's first byte is the first real one. */
    int ls = socket(AF_INET, SOCK_STREAM, 0);
    a.sin_port = 0;
    bind(ls, (void *)&a, sizeof a);
    l = sizeof a;
    getsockname(ls, (void *)&a, &l);
    listen(ls, 1);
    int cs = socket(AF_INET, SOCK_STREAM, 0);
    connect(cs, (void *)&a, sizeof a);
    int ss = accept(ls, 0, 0);
    char canary[2] = { 'X', 'Y' };
    ssize_t z = send(cs, canary, 0, 0);
    send(cs, "GET", 3, 0);
    ssize_t g = recv(ss, b, 3, MSG_WAITALL);
    snprintf(d, sizeof d, "send(0) = %zd, peer read %zd: %.3s", z, g, g > 0 ? b : "");
    check("tcp zero-length send sends nothing", z == 0 && g == 3 && !memcmp(b, "GET", 3), d);

    /* 3. TCP: a zero-length recv consumes nothing and writes nothing. */
    send(cs, "AB", 2, 0);
    poll(&(struct pollfd){ ss, POLLIN, 0 }, 1, 1000);
    char guard[2] = { '#', '#' };
    ssize_t zr = recv(ss, guard, 0, 0);
    ssize_t rr = recv(ss, b, 2, MSG_WAITALL);
    snprintf(d, sizeof d, "recv(0) = %zd, guard %c, then %zd: %.2s", zr, guard[0], rr, rr > 0 ? b : "");
    check("tcp zero-length recv consumes nothing", zr == 0 && guard[0] == '#' && rr == 2 && !memcmp(b, "AB", 2), d);

    puts(fails ? "FAIL" : "PASS");
    return fails != 0;
}
