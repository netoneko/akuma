// sigrestart — see docs/archive/SIGNAL_RESTART_AND_ENTRY_EINTR.md. Linux is the reference: run the same
// static binary there first. Build: x86_64-linux-musl-gcc -O2 -static -o sigrestart sigrestart.c -lpthread
// SA_RESTART restart vs EINTR, per signal(7). Prints one line per case and PASS/FAIL.
#define _GNU_SOURCE
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <errno.h>
#include <time.h>
#include <pthread.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <stdatomic.h>
static int wfd = -1; static atomic_int hits;
static void feed(int s){ (void)s; hits++; if(wfd>=0){ char c='x'; write(wfd,&c,1);} }
static void count(int s){ (void)s; hits++; }
static void on(int sig, void(*h)(int), int flags){ struct sigaction sa={0}; sa.sa_handler=h; sa.sa_flags=flags; sigemptyset(&sa.sa_mask); sigaction(sig,&sa,0); }
static void arm_ms(int ms){ struct itimerval it={{0,0},{ms/1000,(ms%1000)*1000}}; setitimer(ITIMER_REAL,&it,0); }
static int ok=1;
static void check(const char*name,int cond,const char*detail){ printf("%-34s %s %s\n",name,cond?"ok  ":"FAIL",detail); if(!cond) ok=0; }
static atomic_int stop; static pid_t me;
static void *storm(void*a){ (void)a; while(!stop){ kill(me,SIGUSR1); usleep(50);} return 0; }
static int only=0; static int want(int c){ return !only || only==c; }
int main(int argc,char**argv){ if(argc>1) only=atoi(argv[1]);
  char buf[64]; int p[2]; ssize_t n; pthread_t th;
  me=getpid(); setvbuf(stdout,0,_IONBF,0);
  if(want(1)){
  // 1. pipe read, SA_RESTART, handler supplies the data: restarted read returns it.
  pipe(p); wfd=p[1]; hits=0; on(SIGALRM,feed,SA_RESTART); arm_ms(200);
  n=read(p[0],buf,1); snprintf(buf,sizeof buf,"n=%zd errno=%d hits=%d",n,n<0?errno:0,hits);
  check("pipe read + SA_RESTART restarts",n==1&&hits==1,buf); close(p[0]);close(p[1]);
  }
  if(want(2)){
  // 2. pipe read without SA_RESTART: EINTR.
  pipe(p); wfd=p[1]; hits=0; on(SIGALRM,feed,0); arm_ms(200);
  n=read(p[0],buf,1); snprintf(buf,sizeof buf,"n=%zd errno=%d hits=%d",n,n<0?errno:0,hits);
  check("pipe read, no SA_RESTART -> EINTR",n==-1&&errno==EINTR&&hits==1,buf); close(p[0]);close(p[1]);
  }
  if(want(3)){
  // 3. socket recv, SA_RESTART.
  int sv[2]; socketpair(AF_UNIX,SOCK_STREAM,0,sv); wfd=sv[1]; hits=0; on(SIGALRM,feed,SA_RESTART); arm_ms(200);
  n=recv(sv[0],buf,1,0); snprintf(buf,sizeof buf,"n=%zd errno=%d hits=%d",n,n<0?errno:0,hits);
  check("recv + SA_RESTART restarts",n==1&&hits==1,buf); close(sv[0]);close(sv[1]); wfd=-1;
  }
  if(want(4)){
  // 4. nanosleep is never restarted.
  hits=0; on(SIGALRM,count,SA_RESTART); arm_ms(100); struct timespec t={2,0},rem;
  int r=nanosleep(&t,&rem); snprintf(buf,sizeof buf,"r=%d errno=%d hits=%d rem=%lds",r,r?errno:0,hits,(long)rem.tv_sec);
  check("nanosleep + SA_RESTART -> EINTR",r==-1&&errno==EINTR&&hits==1&&rem.tv_sec==1,buf);
  hits=0; arm_ms(1000); unsigned left=sleep(4); snprintf(buf,sizeof buf,"left=%u hits=%d",left,hits);
  check("sleep(4) interrupted at 1s -> 2",left==2&&hits==1,buf);
  }
  if(want(5)){
  // 5. waitpid restarts across a SIGCHLD handler.
  int reps = argc>2 ? atoi(argv[2]) : 1, good=0;
  for(int k=0;k<reps;k++){
  hits=0; on(SIGCHLD,count,SA_RESTART); pid_t c=fork(); if(!c){ usleep(200000); _exit(3);} 
  int st=0; pid_t w=waitpid(c,&st,0); snprintf(buf,sizeof buf,"w=%d errno=%d status=%d hits=%d",(int)w,w<0?errno:0,WEXITSTATUS(st),hits);
  if(reps==1) check("waitpid + SIGCHLD SA_RESTART",w==c&&WEXITSTATUS(st)==3&&hits==1,buf);
  good += w==c&&WEXITSTATUS(st)==3&&hits==1; on(SIGCHLD,SIG_DFL,0);
  }
  if(reps>1){ snprintf(buf,sizeof buf,"%d of %d had the handler run first",good,reps); check("waitpid + SIGCHLD xN",good==reps,buf); }
  }
  if(want(6)){
  // 6. storm of SA_RESTART signals against calls that cannot block: no EINTR.
  on(SIGUSR1,count,SA_RESTART); hits=0; stop=0; pthread_create(&th,0,storm,0);
  int eintr=0, calls=0; struct stat sb; time_t end=time(0)+2;
  while(time(0)<end){
    int d=dup(1); if(d<0&&errno==EINTR) eintr++; if(d>=0&&close(d)<0&&errno==EINTR) eintr++;
    if(fstat(1,&sb)<0&&errno==EINTR) eintr++;
    if(lseek(0,0,SEEK_CUR)<0&&errno==EINTR) eintr++;
    void*m=mmap(0,4096,PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0); if(m==MAP_FAILED&&errno==EINTR) eintr++; else munmap(m,4096);
    if(fcntl(1,F_GETFL)<0&&errno==EINTR) eintr++;
    if(umask(022)<0) eintr++;
    calls+=7;
  }
  stop=1; pthread_join(th,0);
  snprintf(buf,sizeof buf,"eintr=%d of %d calls, signals=%d",eintr,calls,hits);
  check("non-blocking calls under a storm",eintr==0&&hits>0,buf);
  }
  if(want(7)){
  // 7. a blocking read under the same storm, SA_RESTART: it keeps waiting and gets the data.
  pipe(p); hits=0; stop=0; pthread_create(&th,0,storm,0);
  if(!fork()){ usleep(300000); write(p[1],"y",1); _exit(0);} 
  n=read(p[0],buf,1); stop=1; pthread_join(th,0); wait(0);
  snprintf(buf,sizeof buf,"n=%zd errno=%d signals=%d",n,n<0?errno:0,hits);
  check("read under SA_RESTART storm",n==1,buf);
  }
  puts(ok?"SIGRESTART PASS":"SIGRESTART FAIL"); return !ok;
}
