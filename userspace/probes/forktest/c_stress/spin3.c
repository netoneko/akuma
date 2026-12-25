// spin3 — three busy threads, one sleeper, the leader in pause(): what busybox top should show as one
// process (docs/archive/PROC_THREADS_LISTED_AS_PROCESSES.md). x86_64-linux-musl-gcc -O2 -static -o spin3 spin3.c -lpthread
#include <pthread.h>
#include <unistd.h>
static void *spin(void*a){ (void)a; volatile unsigned long x=0; for(;;) x++; return 0; }
static void *nap(void*a){ (void)a; for(;;) sleep(10); return 0; }
int main(void){ pthread_t t; for(int i=0;i<3;i++) pthread_create(&t,0,spin,0); pthread_create(&t,0,nap,0); for(;;) pause(); }
