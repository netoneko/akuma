// sigmany — see docs/archive/KILL_GROUP_SIGNAL_ONE_THREAD.md. Linux is the reference: run the same
// static binary there first. Build: x86_64-linux-musl-gcc -O2 -static -o sigmany sigmany.c -lpthread
// Group signal routing across >1 chunk (Akuma walks a group 32 rows at a time).
#include <signal.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
#include <stdatomic.h>
#include <sys/wait.h>
#define N 80
static atomic_int hits, who=-1, ready;
static _Thread_local int me=-2;
static void h(int s){ (void)s; atomic_fetch_add(&hits,1); atomic_store(&who,me); }
static void *w(void *a){ int i=(int)(long)a; me=i;
  sigset_t s; sigemptyset(&s); sigaddset(&s,SIGTERM);
  pthread_sigmask(i==N-3?SIG_UNBLOCK:SIG_BLOCK,&s,0);   // only thread N-3 takes SIGTERM
  atomic_fetch_add(&ready,1);
  for(int k=0;k<40;k++) usleep(25000);
  return 0; }
static void *idle(void *a){ (void)a; for(;;) pause(); }
int main(int argc,char**argv){
  if(argc>1){ // child for fatal/exit_group cases
    pthread_t t; for(int i=0;i<N;i++) pthread_create(&t,0,idle,0);
    usleep(200000);
    if(argv[1][0]=='x') exit(7);          // exit_group with N threads parked
    for(;;) pause();                       // wait for the parent's SIGKILL / SIGTERM
  }
  struct sigaction sa={0}; sa.sa_handler=h; sigaction(SIGTERM,&sa,0);
  sigset_t s; sigemptyset(&s); sigaddset(&s,SIGTERM); pthread_sigmask(SIG_BLOCK,&s,0); // main blocks it too
  pthread_t t[N]; for(int i=0;i<N;i++) pthread_create(&t[i],0,w,(void*)(long)i);
  while(atomic_load(&ready)<N) usleep(1000);
  kill(getpid(),SIGTERM);
  for(int i=0;i<N;i++) pthread_join(t[i],0);
  printf("caught: runs=%d thread=%d (want 1 and %d)\n",hits,who,N-3);
  int ok = hits==1 && who==N-3;
  pthread_sigmask(SIG_UNBLOCK,&s,0); signal(SIGTERM,SIG_DFL); // children inherit both
  const char *modes[]={"k","t","x"}; int sigs[]={SIGKILL,SIGTERM,0};
  for(int m=0;m<3;m++){
    pid_t p=fork();
    if(!p){ execl("/proc/self/exe",argv[0],modes[m],(char*)0); execl(argv[0],argv[0],modes[m],(char*)0); _exit(99);}
    usleep(600000);
    if(sigs[m]) kill(p,sigs[m]);
    int st=0; waitpid(p,&st,0);
    printf("mode %s: %s %d\n",modes[m], WIFSIGNALED(st)?"signal":"exit", WIFSIGNALED(st)?WTERMSIG(st):WEXITSTATUS(st));
    if(m==0) ok&=WIFSIGNALED(st)&&WTERMSIG(st)==9;
    if(m==1) ok&=WIFSIGNALED(st)&&WTERMSIG(st)==15;
    if(m==2) ok&=WIFEXITED(st)&&WEXITSTATUS(st)==7;
  }
  puts(ok?"SIGMANY PASS":"SIGMANY FAIL"); return !ok;
}
