// A thread blocked in accept() has to come back when another thread shuts the listener down: that is how
// a threaded server stops (cpp-httplib's Server::stop is shutdown + close). Linux: EINVAL.
#include <arpa/inet.h>
#include <errno.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

static int listener(void) {
    struct sockaddr_in a = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    int s = socket(AF_INET, SOCK_STREAM, 0);
    if (s < 0 || bind(s, (struct sockaddr *)&a, sizeof a) || listen(s, 8)) { perror("listener"); return -1; }
    return s;
}
static volatile int done, result, err;
static void *acceptor(void *p) {
    int r = accept4(*(int *)p, NULL, NULL, SOCK_CLOEXEC);
    err = errno; result = r; done = 1;
    return NULL;
}
static int blocked(int close_too) {
    int s = listener(); pthread_t t; done = 0;
    pthread_create(&t, NULL, acceptor, &s);
    usleep(200000);
    if (done) { printf("FAIL accept returned early (%d, %s)\n", result, strerror(err)); return 1; }
    shutdown(s, SHUT_RDWR);
    if (close_too) close(s);
    for (int i = 0; i < 200 && !done; i++) usleep(10000);
    if (!done) { printf("FAIL %s: accept still blocked after 2 s\n", close_too ? "shutdown+close" : "shutdown"); return 1; }
    pthread_join(t, NULL);
    // musl retries accept4 as accept on EINVAL, and by then the descriptor may be closed
    int ok = result == -1 && (err == EINVAL || (close_too && err == EBADF));
    printf("%s %s: accept -> %d %s\n", ok ? "PASS" : "FAIL", close_too ? "shutdown+close" : "shutdown", result, strerror(err));
    if (!close_too) close(s);
    return !ok;
}
int main(void) {
    int bad = 0;
    for (int i = 0; i < 5; i++) bad += blocked(0) + blocked(1);
    int s = listener();
    shutdown(s, SHUT_RDWR);
    int r = accept(s, NULL, NULL), e = errno;
    int ok = r == -1 && e == EINVAL; bad += !ok;
    printf("%s accept after shutdown -> %d %s\n", ok ? "PASS" : "FAIL", r, strerror(e));
    printf(bad ? "FAILED %d\n" : "ALL PASS\n", bad);
    return bad != 0;
}
