// Streaming read of a 1 GiB anonymous buffer, 4 KiB pages vs 2 MiB pages (MADV_HUGEPAGE / NOHUGEPAGE).
// usage: hugestream <huge 0|1> <threads> [passes]
// Prints first-touch time of the whole buffer, how much of it the kernel backed with huge pages
// (AnonHugePages; 0 on a kernel without them) and the streaming-read bandwidth over the passes.
#define _GNU_SOURCE
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#ifndef MADV_HUGEPAGE
#define MADV_HUGEPAGE 14
#define MADV_NOHUGEPAGE 15
#endif
#define SZ (1UL << 30)
static uint64_t *buf; static int nthr, passes; static volatile uint64_t sink[64];
static double now(void){struct timespec t;clock_gettime(CLOCK_MONOTONIC,&t);return t.tv_sec+t.tv_nsec*1e-9;}
static pthread_barrier_t bar;
static void *work(void *a){ long id=(long)a; size_t n=SZ/8/nthr, lo=id*n; uint64_t s=0;
  pthread_barrier_wait(&bar);
  for(int p=0;p<passes;p++) for(size_t i=lo;i<lo+n;i+=4) s+=buf[i]+buf[i+1]+buf[i+2]+buf[i+3];
  sink[id]=s; pthread_barrier_wait(&bar); return 0; }
int main(int c,char**v){ int huge=atoi(v[1]); nthr=atoi(v[2]); passes=c>3?atoi(v[3]):20;
  void *raw=mmap(0,SZ+(2<<20),PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0); if(raw==MAP_FAILED){perror("mmap");return 1;}
  buf=(uint64_t*)(((uintptr_t)raw+(2<<20)-1)&~((uintptr_t)(2<<20)-1));
  if(madvise(buf,SZ,huge?MADV_HUGEPAGE:MADV_NOHUGEPAGE)) perror("madvise");
  double t0=now(); for(size_t i=0;i<SZ/8;i+=512) buf[i]=i; double t1=now();
  for(size_t i=0;i<SZ/8;i++) buf[i]=i*2654435761u;
  unsigned long ah=0; FILE*f=fopen("/proc/self/smaps_rollup","r"); char l[256];
  while(f&&fgets(l,sizeof l,f)) if(!strncmp(l,"AnonHugePages:",14)) ah=strtoul(l+14,0,10);
  if(f) fclose(f);
  pthread_t th[64]; pthread_barrier_init(&bar,0,nthr+1);
  for(long i=0;i<nthr;i++) pthread_create(&th[i],0,work,(void*)i);
  pthread_barrier_wait(&bar); double t2=now(); pthread_barrier_wait(&bar); double t3=now();
  for(int i=0;i<nthr;i++) pthread_join(th[i],0);
  printf("huge=%d threads=%d first_touch=%.3fs anon_huge=%luMB stream=%.1f GB/s\n",huge,nthr,t1-t0,ah/1024,(double)SZ*passes/(t3-t2)/1e9);
  return 0; }
