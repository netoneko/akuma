/* LD_PRELOAD shim: dump every type-0xAE ioctl's argument bytes before and after the call, and the
 * exit reason of each vCPU's run page after a RUN (the first three of each reason, with the start
 * of the exit union). The census instrument of docs/archive/QEMU_KVM_ACCEL.md: it observes a VMM
 * on Linux KVM, so the protocol is learned without reading either one's source.
 *
 * Build with the musl compiler (it is loaded by musl's loader, which QEMU's Alpine tree uses):
 *   x86_64-linux-musl-gcc -O2 -shared -fPIC -o kvmtap.so kvmtap.c
 * Run under musl's loader so a glibc helper the VMM spawns is not shimmed too:
 *   KVMTAP=/tmp/tap.log ld-musl-x86_64.so.1 --preload ./kvmtap.so qemu-system-x86_64 ...
 * KVMTAP_KEEPCAPS=0,3,4,...  answer CHECK_EXTENSION with 0 for every capability not listed (hex)
 * KVMTAP_DENY=4020aea5,...   refuse these request words with ENOTTY (hex) */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <pthread.h>
#include <unistd.h>
#include <sys/syscall.h>
static FILE *out; static pthread_mutex_t mu = PTHREAD_MUTEX_INITIALIZER;
static unsigned long runs;
static void hex(const char *tag, const unsigned char *p, unsigned n);
#include <sys/mman.h>
/* Each vCPU fd's run page (the VMM maps it from the vCPU descriptor at offset 0). */
static unsigned char *runpage[1024];
static unsigned seen[64];
void *mmap(void *addr, size_t len, int prot, int flags, int fd, off_t off) {
  void *p = (void *)syscall(SYS_mmap, addr, len, prot, flags, fd, off);
  if (p != MAP_FAILED && fd >= 0 && fd < 1024 && off == 0) {
    char link[64], path[64]; snprintf(path, sizeof path, "/proc/self/fd/%d", fd);
    ssize_t n = readlink(path, link, sizeof link - 1);
    if (n > 0) { link[n] = 0; if (strstr(link, "kvm-vcpu")) runpage[fd] = p; }
  }
  return p;
}
static void note_exit(int fd) {
  unsigned char *p = fd >= 0 && fd < 1024 ? runpage[fd] : 0; if (!p) return;
  unsigned reason = *(unsigned *)(p + 8);
  if (seen[reason & 63]++ >= 3) return;
  pthread_mutex_lock(&mu);
  if (out) { fprintf(out, "EXIT fd=%d reason=%u", fd, reason); hex("union", p + 32, 32); }
  pthread_mutex_unlock(&mu);
}
#include <errno.h>
static int inlist(const char *env, unsigned long v) {
  const char *s = getenv(env); if (!s) return -1; /* list absent */
  while (*s) { char *e; unsigned long x = strtoul(s, &e, 16); if (e == s) break; if (x == v) return 1; s = *e ? e + 1 : e; }
  return 0;
}
static void hex(const char *tag, const unsigned char *p, unsigned n) {
  fprintf(out, "  %s", tag);
  unsigned last = n; while (last > 0 && p[last-1] == 0) last--;
  for (unsigned i = 0; i < last; i++) { if (i % 32 == 0) fprintf(out, "\n    %04x:", i); fprintf(out, " %02x", p[i]); }
  fprintf(out, "%s\n", last < n ? " ...0" : "");
}
int ioctl(int fd, unsigned long req, ...) {
  va_list ap; va_start(ap, req); void *arg = va_arg(ap, void *); va_end(ap);
  unsigned ty = (req >> 8) & 0xff, nr = req & 0xff, dir = req >> 30, sz = (req >> 16) & 0x3fff;
  if (ty != 0xae) return syscall(SYS_ioctl, fd, req, arg);
  if (req == 0xae03 && inlist("KVMTAP_KEEPCAPS", (unsigned long)arg) == 0) {
    pthread_mutex_lock(&mu); if (out) fprintf(out, "CAP %lx -> 0 (hidden)\n", (unsigned long)arg); pthread_mutex_unlock(&mu); return 0; }
  if (inlist("KVMTAP_DENY", req) == 1) {
    pthread_mutex_lock(&mu); if (out) fprintf(out, "DENY %08lx\n", req); pthread_mutex_unlock(&mu); errno = ENOTTY; return -1; }
  if (nr == 0x80) { long r = syscall(SYS_ioctl, fd, req, arg); if (r == 0) note_exit(fd); if (runs++ < 400 || r < 0) { pthread_mutex_lock(&mu); fprintf(out, "RUN fd=%d -> %ld\n", fd, r); pthread_mutex_unlock(&mu);} return r; }
  pthread_mutex_lock(&mu);
  if (!out) { const char *p = getenv("KVMTAP"); out = fopen(p ? p : "/tmp/kvmtap.log", "w"); setvbuf(out, 0, _IOLBF, 0); }
  unsigned n = sz; /* variable-length lists: header words name a count */
  unsigned char before[65536]; unsigned extra = 0;
  if (arg && dir && (unsigned long)arg > 0x10000) {
    if (nr == 0x90 || nr == 0x05) extra = 8 + ((unsigned*)arg)[0] * 40;      /* cpuid2 lists */
    if (nr == 0x88 || nr == 0x89) extra = 8 + ((unsigned*)arg)[0] * 16;      /* msr lists */
    if (nr == 0x02 || nr == 0x0a) extra = 4 + ((unsigned*)arg)[0] * 4;       /* msr index lists */
    if (nr == 0x6a) extra = 8 + ((unsigned*)arg)[0] * 64;                    /* gsi routing */
    if (extra > n) n = extra;
    if (n > sizeof before) n = sizeof before;
    memcpy(before, arg, n);
  }
  fprintf(out, "IOCTL fd=%d req=%08lx nr=%02x dir=%u size=%u arg=%p\n", fd, req, nr, dir, sz, arg);
  if (arg && (dir & 1) && (unsigned long)arg > 0x10000) hex("in", before, n);
  pthread_mutex_unlock(&mu);
  long r = syscall(SYS_ioctl, fd, req, arg);
  pthread_mutex_lock(&mu);
  fprintf(out, "  -> %ld\n", r);
  if (arg && (dir & 2) && (unsigned long)arg > 0x10000 && r >= 0) { if (nr == 0x05 || nr == 0x02 || nr == 0x0a || nr == 0x88) { unsigned c = ((unsigned*)arg)[0]; n = nr == 0x05 ? 8 + c*40 : nr == 0x88 ? 8 + c*16 : 4 + c*4; if (n > 65536) n = 65536; } hex("out", arg, n); }
  pthread_mutex_unlock(&mu);
  return r;
}
