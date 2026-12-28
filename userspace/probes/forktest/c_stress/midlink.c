// midlink — every path call through a symlinked directory, one line each, for diffing against Linux.
//
// `/tmp/m/l` is a link to `/tmp/m/d`, and each call names something under `l/`. The output on a Linux kernel is the
// oracle; a kernel passes when its output is identical. Start with no `/tmp/m`. Before 2026-12-28 the calls that do
// not follow a final link did not follow one in the middle either (docs/archive/SYMLINKED_DIRECTORY_PATHS.md).
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <linux/stat.h>
#include <sys/syscall.h>
#include <unistd.h>
static void s(const char*n,long r){ if(r<0)printf("%-20s -%d\n",n,errno); else printf("%-20s ok\n",n);}
int main(void){ struct stat st; struct statx sx; char b[64];
 mkdir("/tmp/m",0755);chdir("/tmp/m");mkdir("d",0755);symlink("d","l");symlink("f","d/lf");close(open("d/f",O_CREAT|O_WRONLY,0644));close(open("d/g",O_CREAT|O_WRONLY,0644));
 s("stat",stat("l/f",&st)); s("lstat",lstat("l/f",&st)); s("lstat_link",lstat("l/lf",&st)<0?-1:S_ISLNK(st.st_mode)?0:-1);
 s("statx_nofollow",syscall(SYS_statx,AT_FDCWD,"l/f",AT_SYMLINK_NOFOLLOW,0x7ff,&sx));
 s("readlink",readlink("l/lf",b,64)); s("access",access("l/f",R_OK)); s("open_nofollow",open("l/f",O_RDONLY|O_NOFOLLOW));
 s("open_excl_new",open("l/n",O_CREAT|O_EXCL|O_WRONLY,0644)); s("n_is_in_d",lstat("d/n",&st)); s("excl_existing",open("l/f",O_CREAT|O_EXCL|O_WRONLY,0644));
 s("nofollow_midlink",open("l/lf",O_RDONLY|O_NOFOLLOW)); s("open_dir_mid",open("l/f",O_RDONLY|O_DIRECTORY));
 s("mkdir",mkdir("l/sub",0755)); s("sub_in_d",lstat("d/sub",&st)); s("mkdir_again",mkdir("l/sub",0755)); s("rmdir",rmdir("l/sub"));
 s("symlink",symlink("x","l/sy")); s("sy_in_d",lstat("d/sy",&st)); s("link",link("l/f","l/hard")); s("hard_in_d",lstat("d/hard",&st));
 s("rename",rename("l/g","l/g2")); s("g2_in_d",lstat("d/g2",&st)); s("lchown",lchown("l/f",getuid(),getgid()));
 s("utimens_nofollow",utimensat(AT_FDCWD,"l/f",0,AT_SYMLINK_NOFOLLOW)); s("chmod",chmod("l/f",0600));
 int c=open("l",O_RDONLY|O_DIRECTORY); s("dirfd",c); s("fstatat_dirfd",fstatat(c,"f",&st,AT_SYMLINK_NOFOLLOW)); s("openat_dirfd",openat(c,"f",O_RDONLY|O_NOFOLLOW)); s("unlinkat_dirfd",unlinkat(c,"sy",0));
 s("chdir",chdir("l")); s("lstat_cwd",lstat("f",&st)); s("getcwd",strcmp(getcwd(b,64),"/tmp/m/d")?-1:0); chdir("/tmp/m");
 s("chdir_file",chdir("l/f")); s("chdir_empty",chdir("")); s("mkfifo",mkfifo("l/ff",0600)); s("ff_in_d",lstat("d/ff",&st)); s("unlink",unlink("l/f")); s("f_gone",lstat("d/f",&st)); s("unlink_link",unlink("l/lf")); s("rmdir_link",rmdir("l")); s("unlink_dirlink",unlink("l"));
 return 0;}
