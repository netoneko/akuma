// zerolen — see docs/archive/ZERO_LENGTH_IO_EFAULT.md. Zero-length I/O with Rust's empty-slice
// pointer (address 1); Linux is the reference. Build: x86_64-linux-musl-gcc -O2 -static -o zerolen zerolen.c
// Zero-length I/O with a dangling buffer (Rust passes address 1 for an empty slice).
// Linux answers 0 (or the call's own errno) without touching the buffer. Print each result.
#define _GNU_SOURCE
#include <stdio.h>
#include <unistd.h>
#include <errno.h>
#include <fcntl.h>
#include <string.h>
#include <sys/uio.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/random.h>
#include <sys/stat.h>
#define BAD ((void*)1)
static int fails;
static void show(const char*name,long r){ printf("%-22s %ld%s%s\n",name,r,r<0?" errno=":"",r<0?strerror(errno):""); }
int main(void){
  int p[2]; pipe(p); write(p[1],"x",1);
  int sv[2]; socketpair(AF_UNIX,SOCK_STREAM,0,sv); send(sv[1],"y",1,0);
  int dg[2]; socketpair(AF_UNIX,SOCK_DGRAM,0,dg);
  int f=open("/tmp/zl.txt",O_CREAT|O_RDWR|O_TRUNC,0644); write(f,"abc",3); lseek(f,0,SEEK_SET);
  int dn=open("/dev/null",O_RDWR);
  struct iovec iv={BAD,0};
  show("read pipe",read(p[0],BAD,0));
  show("write pipe",write(p[1],BAD,0));
  show("read file",read(f,BAD,0));
  show("write file",write(f,BAD,0));
  show("pread file",pread(f,BAD,0,0));
  show("pwrite file",pwrite(f,BAD,0,0));
  show("read devnull",read(dn,BAD,0));
  show("write devnull",write(dn,BAD,0));
  show("readv iov0",readv(f,&iv,1));
  show("writev iov0",writev(f,&iv,1));
  show("readv cnt0",readv(f,BAD,0));
  show("writev cnt0",writev(f,BAD,0));
  show("preadv iov0",preadv(f,&iv,1,0));
  show("pwritev iov0",pwritev(f,&iv,1,0));
  show("recv stream",recv(sv[0],BAD,0,MSG_DONTWAIT));
  show("send stream",send(sv[0],BAD,0,0));
  show("recvfrom stream",recvfrom(sv[0],BAD,0,MSG_DONTWAIT,0,0));
  show("sendto stream",sendto(sv[0],BAD,0,0,0,0));
  struct msghdr mh={0}; mh.msg_iov=&iv; mh.msg_iovlen=1;
  show("sendmsg iov0",sendmsg(sv[0],&mh,0));
  show("recvmsg iov0",recvmsg(sv[0],&mh,MSG_DONTWAIT));
  show("send dgram",send(dg[0],BAD,0,0));
  show("recv dgram",recv(dg[1],BAD,0,MSG_DONTWAIT));
  show("getrandom",getrandom(BAD,0,0));
  show("getdents64",syscall(SYS_getdents64,f,BAD,0));
  show("readlink",readlink("/proc/self/exe",BAD,0));
  show("getcwd",syscall(SYS_getcwd,BAD,0));
  show("splice-ish copy_file_range",syscall(SYS_copy_file_range,f,0,dn,0,0,0));
  // the data is still there: a zero-length read consumed nothing
  char c=0; show("pipe still has x",read(p[0],&c,1)); 
  char d=0; show("stream still has y",recv(sv[0],&d,1,0));
  return 0;
}
