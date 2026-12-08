**Yes: the supplied Akuma TinyCC compiles a static aarch64 hello inside the wasm kernel under Node, and that program prints `Hello, Akuma!` and exits 0.** The measured full compiler addition costs **12.124 MB raw / 2.687 MB gzip-9 / 2.175 MB Brotli-6**, making the basic rootfs **20.490 / 6.783 / 5.842 MB** respectively. A validated hello-header trim costs **11.510 / 2.572 / 2.063 MB** respectively. **No ROOTFS_MAX increase or kernel change is needed.** Plain `tcc -o` compiles but produces a program that faults (139); an explicit musl interpreter fixes it. Stock `tcc -run` fails (1) because `runmain.o` is missing; adding that object and forwarding the port's no-op `mprotect` shim proves `-run` works in a throwaway copy. These measurements replace the first pass's estimates and missing-input blocker.

Date: **2026-12-06**. MB means 1,000,000 bytes; MiB means 1,048,576 bytes. Only this report was changed in the Akuma repository; experiments live in `/tmp/codex-tcc` and the permitted PoC build-output directory. No git operations or Linux kernel source reads were performed.

## How the image is built today

The PoC README is an overview, but several statements are older than its build script: the current script enables kwemu JIT by default, stages a real musl interpreter, and includes a writable archive-backed rootfs. The execution path is wasm64 Akuma → kwemu → ordinary aarch64 user instructions. TinyCC does not need a wasm backend: its aarch64 compiler executable and emitted aarch64 machine code are both guest programs.

`../unkernel/poc/akuma/build.sh:36` builds kwemu and test guests with Zig; lines 40–45 build this checkout's `akuma-kernel-wasm` using nightly Cargo, `-Zbuild-std=core,alloc`, wasm64, and the kwemu JIT object unless `KWEMU_JIT=0`. Lines 47–59 recreate `vendor/build/akuma-poc/site`, copy the host from `../live.akuma.sh/site`, and stage `akuma.wasm` and guest ELFs.

The basic rootfs is assembled at lines 66–111:

- Copy `poc/akuma/rootfs`: passwd/group, resolver `10.0.2.3`, motd/os-release, and a 16,000-byte fixture `/data/big.bin`.
- Build `/bin/echoargs` using Zig's static aarch64 musl toolchain.
- Add cached Alpine aarch64 static BusyBox and apk, applet symlinks, musl loader, two tiny test shared libraries, APK keys, and an empty package database.
- Write an uncompressed ustar `rootfs.tar`. It is a separate download, not embedded in the wasm module.
- Build `rootfs-curl.tar` by adding curl and its explicitly listed dependencies with `fetch-pkgs.py` (lines 112–115).

`fetch-pkgs.py:12` uses Alpine `latest-stable/main/aarch64`, caches APKINDEX and package archives at `DEST.cache`, and extracts named packages. It does **not** resolve dependencies automatically. The cached index and packages made this particular PoC build possible offline. Rebuilding on a fresh machine requires downloads. `latest-stable` and the locally cached index are not a reproducible package lock.

The real page has a different rootfs build: `../live.akuma.sh/build.sh:67` calls `scripts/mkrootfs.sh`, whose default package list at line 25 includes curl, BusyBox, apk, certificates, keys, and Alpine base metadata. Host-native apk resolves dependencies for `--arch aarch64`, producing a real installed-package database. It copies `rootfs.tar` and `busybox.elf` to `public/`. The local public artifacts are dated 2026-11-29, with revisions recorded in `public/version.json`; they are not the kernel rebuilt here and are not a measurement of a fresh HTTP response from the deployed domain.

Measured basic archive: **163 tar entries, 38 regular files, 8,270,101 payload bytes**, 8,366,080 bytes including tar overhead. Largest files:

| Path | Bytes |
| --- | ---: |
| `/bin/apk` | 5,009,608 |
| `/bin/echoargs` | 1,384,976 |
| `/bin/busybox` | 1,116,408 |
| `/lib/ld-musl-aarch64.so.1` | 723,480 |
| `/data/big.bin` | 16,000 |
| `/lib/libfoo.so` | 3,792 |
| `/lib/libbar.so` | 3,096 |

The local page archive has **257 tar entries, 78 regular files, 18,516,242 payload bytes**. Its largest files are apk.static (5,009,608), libcrypto.so.3 (4,533,144), libunistring.so.5.2.1 (1,967,944), and busybox.static (1,116,408). These existing packages dominate download size. A compiler-only image could omit apk/curl and the PoC fixtures, but that is a separate product choice and was not built here.

## What tcc needs at runtime

The supplied `/tmp/codex-tcc/artifacts/tcc` is the **229,864-byte static aarch64 Akuma compiler**, not Alpine's compiler. `userspace/tcc/build.rs:128` builds TinyCC's C core with `TCC_TARGET_ARM64`, `ONE_SOURCE`, `CONFIG_TCC_STATIC`, and Rust/libakuma shims. `userspace/build.sh:90` uses `aarch64-unknown-none`. TinyCC emits aarch64 machine code; neither compiler nor output requires a wasm backend. The current packaging supersedes the obsolete custom-libc runtime described in older TinyCC documentation.

`userspace/tcc/src/config.h:5–10` sets `/usr/lib/tcc`, crt prefix `/usr/lib`, includes `/usr/lib/tcc/include:/usr/include`, libraries `/usr/lib:/usr/lib/tcc`, and an **empty ELF interpreter**. Actual successful-open logs confirm those paths. The failed `/usr/lib/libtcc1.a` probe followed by successful `/usr/lib/tcc/libtcc1.a` is normal search fallback, not an error.

Full staged additions (regular-file payload, excluding tar padding):

| Destination | Files | Bytes |
| --- | ---: | ---: |
| `/bin/tcc` | 1 | 229,864 |
| `/usr/lib/tcc/libtcc1.a` | 1 | 18,156 |
| `/usr/lib/tcc/include/` | 10 | 27,876 |
| `/usr/lib/crt1.o` | 1 | 5,672 |
| `/usr/lib/crti.o` | 1 | 2,872 |
| `/usr/lib/crtn.o` | 1 | 2,816 |
| `/usr/lib/libc.a` | 1 | 11,182,236 |
| `/usr/include/` (complete musl public headers) | 216 | 467,378 |
| `/tmp/hello.c` | 1 | 71 |
| **Total** | **233** | **11,936,941** |

`libtcc1.tar` is extracted into the image, rather than retained as another nested archive. From musl-dev, only the three startup objects, libc.a and public headers are staged; no libc.so or empty compatibility libraries are needed for the static demo. The base already supplies `/lib/ld-musl-aarch64.so.1` for the interpreter experiment. The input APK is 2,540,218 compressed bytes; that is not the rootfs download increment.

The trimmed image keeps **all TinyCC internal headers and libc.a unchanged**, and only these musl headers: `stdio.h` (6,061 bytes), `features.h` (865), `bits/alltypes.h` (11,548), totaling **18,474 bytes**. This is the actual `tcc -static -MD -MF /tmp/hello.d ...` dependency closure, not a guessed architecture-independent list. Removing the other 213 headers saves 448,904 payload bytes and 614,400 tar bytes. The result supports this stdio hello; it is not a general development sysroot. Other demos need their own include closure. libc.a dominates the remaining cost; reducing it was outside this experiment.

<details>
<summary>Per-file added payload: all 233 regular files (bytes)</summary>

| Path | Bytes |
| --- | ---: |
| `/bin/tcc` | 229,864 |
| `/tmp/hello.c` | 71 |
| `/usr/include/aio.h` | 1,487 |
| `/usr/include/alloca.h` | 219 |
| `/usr/include/ar.h` | 311 |
| `/usr/include/arpa/ftp.h` | 821 |
| `/usr/include/arpa/inet.h` | 703 |
| `/usr/include/arpa/nameser.h` | 12,343 |
| `/usr/include/arpa/nameser_compat.h` | 27 |
| `/usr/include/arpa/telnet.h` | 5,752 |
| `/usr/include/arpa/tftp.h` | 544 |
| `/usr/include/assert.h` | 428 |
| `/usr/include/bits/alltypes.h` | 11,548 |
| `/usr/include/bits/dirent.h` | 201 |
| `/usr/include/bits/errno.h` | 3,669 |
| `/usr/include/bits/fcntl.h` | 839 |
| `/usr/include/bits/fenv.h` | 415 |
| `/usr/include/bits/float.h` | 472 |
| `/usr/include/bits/hwcap.h` | 1,587 |
| `/usr/include/bits/io.h` | 0 |
| `/usr/include/bits/ioctl.h` | 3,054 |
| `/usr/include/bits/ioctl_fix.h` | 0 |
| `/usr/include/bits/ipc.h` | 157 |
| `/usr/include/bits/ipcstat.h` | 19 |
| `/usr/include/bits/kd.h` | 22 |
| `/usr/include/bits/limits.h` | 0 |
| `/usr/include/bits/link.h` | 29 |
| `/usr/include/bits/mman.h` | 44 |
| `/usr/include/bits/msg.h` | 239 |
| `/usr/include/bits/poll.h` | 0 |
| `/usr/include/bits/ptrace.h` | 0 |
| `/usr/include/bits/reg.h` | 0 |
| `/usr/include/bits/resource.h` | 0 |
| `/usr/include/bits/sem.h` | 325 |
| `/usr/include/bits/setjmp.h` | 37 |
| `/usr/include/bits/shm.h` | 472 |
| `/usr/include/bits/signal.h` | 4,028 |
| `/usr/include/bits/socket.h` | 0 |
| `/usr/include/bits/soundcard.h` | 29 |
| `/usr/include/bits/stat.h` | 330 |
| `/usr/include/bits/statfs.h` | 195 |
| `/usr/include/bits/stdint.h` | 789 |
| `/usr/include/bits/syscall.h` | 17,407 |
| `/usr/include/bits/termios.h` | 3,509 |
| `/usr/include/bits/user.h` | 361 |
| `/usr/include/bits/vt.h` | 22 |
| `/usr/include/byteswap.h` | 501 |
| `/usr/include/complex.h` | 3,705 |
| `/usr/include/cpio.h` | 551 |
| `/usr/include/crypt.h` | 277 |
| `/usr/include/ctype.h` | 1,787 |
| `/usr/include/dirent.h` | 1,875 |
| `/usr/include/dlfcn.h` | 803 |
| `/usr/include/elf.h` | 86,962 |
| `/usr/include/endian.h` | 1,958 |
| `/usr/include/err.h` | 472 |
| `/usr/include/errno.h` | 369 |
| `/usr/include/fcntl.h` | 4,661 |
| `/usr/include/features.h` | 865 |
| `/usr/include/fenv.h` | 449 |
| `/usr/include/float.h` | 1,060 |
| `/usr/include/fmtmsg.h` | 741 |
| `/usr/include/fnmatch.h` | 386 |
| `/usr/include/ftw.h` | 654 |
| `/usr/include/getopt.h` | 559 |
| `/usr/include/glob.h` | 901 |
| `/usr/include/grp.h` | 1,025 |
| `/usr/include/iconv.h` | 385 |
| `/usr/include/ifaddrs.h` | 592 |
| `/usr/include/inttypes.h` | 4,638 |
| `/usr/include/iso646.h` | 267 |
| `/usr/include/langinfo.h` | 1,820 |
| `/usr/include/lastlog.h` | 18 |
| `/usr/include/libgen.h` | 161 |
| `/usr/include/limits.h` | 4,179 |
| `/usr/include/link.h` | 921 |
| `/usr/include/locale.h` | 1,705 |
| `/usr/include/malloc.h` | 362 |
| `/usr/include/math.h` | 11,491 |
| `/usr/include/memory.h` | 20 |
| `/usr/include/mntent.h` | 837 |
| `/usr/include/monetary.h` | 395 |
| `/usr/include/mqueue.h` | 1,102 |
| `/usr/include/net/ethernet.h` | 1,177 |
| `/usr/include/net/if.h` | 3,488 |
| `/usr/include/net/if_arp.h` | 2,924 |
| `/usr/include/net/route.h` | 2,628 |
| `/usr/include/netdb.h` | 4,001 |
| `/usr/include/netinet/ether.h` | 543 |
| `/usr/include/netinet/icmp6.h` | 8,632 |
| `/usr/include/netinet/if_ether.h` | 3,675 |
| `/usr/include/netinet/igmp.h` | 1,030 |
| `/usr/include/netinet/in.h` | 12,222 |
| `/usr/include/netinet/in_systm.h` | 145 |
| `/usr/include/netinet/ip.h` | 4,361 |
| `/usr/include/netinet/ip6.h` | 2,674 |
| `/usr/include/netinet/ip_icmp.h` | 4,660 |
| `/usr/include/netinet/tcp.h` | 6,438 |
| `/usr/include/netinet/udp.h` | 759 |
| `/usr/include/netpacket/packet.h` | 1,379 |
| `/usr/include/nl_types.h` | 316 |
| `/usr/include/paths.h` | 830 |
| `/usr/include/poll.h` | 994 |
| `/usr/include/pthread.h` | 9,367 |
| `/usr/include/pty.h` | 312 |
| `/usr/include/pwd.h` | 899 |
| `/usr/include/regex.h` | 1,227 |
| `/usr/include/resolv.h` | 3,587 |
| `/usr/include/sched.h` | 4,350 |
| `/usr/include/scsi/scsi.h` | 3,905 |
| `/usr/include/scsi/scsi_ioctl.h` | 322 |
| `/usr/include/scsi/sg.h` | 3,085 |
| `/usr/include/search.h` | 1,378 |
| `/usr/include/semaphore.h` | 810 |
| `/usr/include/setjmp.h` | 984 |
| `/usr/include/shadow.h` | 683 |
| `/usr/include/signal.h` | 7,500 |
| `/usr/include/spawn.h` | 2,913 |
| `/usr/include/stdalign.h` | 409 |
| `/usr/include/stdarg.h` | 351 |
| `/usr/include/stdbool.h` | 167 |
| `/usr/include/stdc-predef.h` | 302 |
| `/usr/include/stddef.h` | 547 |
| `/usr/include/stdint.h` | 2,578 |
| `/usr/include/stdio.h` | 6,061 |
| `/usr/include/stdio_ext.h` | 611 |
| `/usr/include/stdlib.h` | 4,875 |
| `/usr/include/stdnoreturn.h` | 129 |
| `/usr/include/string.h` | 3,013 |
| `/usr/include/strings.h` | 964 |
| `/usr/include/stropts.h` | 2,399 |
| `/usr/include/sys/acct.h` | 1,091 |
| `/usr/include/sys/auxv.h` | 200 |
| `/usr/include/sys/cachectl.h` | 347 |
| `/usr/include/sys/dir.h` | 42 |
| `/usr/include/sys/epoll.h` | 1,592 |
| `/usr/include/sys/errno.h` | 86 |
| `/usr/include/sys/eventfd.h` | 404 |
| `/usr/include/sys/fanotify.h` | 3,531 |
| `/usr/include/sys/fcntl.h` | 86 |
| `/usr/include/sys/file.h` | 261 |
| `/usr/include/sys/fsuid.h` | 233 |
| `/usr/include/sys/inotify.h` | 1,384 |
| `/usr/include/sys/io.h` | 219 |
| `/usr/include/sys/ioctl.h` | 3,083 |
| `/usr/include/sys/ipc.h` | 651 |
| `/usr/include/sys/kd.h` | 21 |
| `/usr/include/sys/klog.h` | 150 |
| `/usr/include/sys/membarrier.h` | 654 |
| `/usr/include/sys/mman.h` | 3,705 |
| `/usr/include/sys/mount.h` | 1,927 |
| `/usr/include/sys/msg.h` | 937 |
| `/usr/include/sys/mtio.h` | 5,191 |
| `/usr/include/sys/param.h` | 755 |
| `/usr/include/sys/personality.h` | 1,494 |
| `/usr/include/sys/poll.h` | 83 |
| `/usr/include/sys/prctl.h` | 4,885 |
| `/usr/include/sys/procfs.h` | 1,148 |
| `/usr/include/sys/ptrace.h` | 3,619 |
| `/usr/include/sys/quota.h` | 2,276 |
| `/usr/include/sys/random.h` | 324 |
| `/usr/include/sys/reboot.h` | 374 |
| `/usr/include/sys/reg.h` | 244 |
| `/usr/include/sys/resource.h` | 2,217 |
| `/usr/include/sys/select.h` | 1,332 |
| `/usr/include/sys/sem.h` | 1,157 |
| `/usr/include/sys/sendfile.h` | 305 |
| `/usr/include/sys/shm.h` | 1,444 |
| `/usr/include/sys/signal.h` | 89 |
| `/usr/include/sys/signalfd.h` | 845 |
| `/usr/include/sys/socket.h` | 11,299 |
| `/usr/include/sys/soundcard.h` | 28 |
| `/usr/include/sys/stat.h` | 5,030 |
| `/usr/include/sys/statfs.h` | 484 |
| `/usr/include/sys/statvfs.h` | 1,181 |
| `/usr/include/sys/stropts.h` | 21 |
| `/usr/include/sys/swap.h` | 332 |
| `/usr/include/sys/syscall.h` | 81 |
| `/usr/include/sys/sysinfo.h` | 634 |
| `/usr/include/sys/syslog.h` | 20 |
| `/usr/include/sys/sysmacros.h` | 394 |
| `/usr/include/sys/termios.h` | 92 |
| `/usr/include/sys/time.h` | 2,254 |
| `/usr/include/sys/timeb.h` | 356 |
| `/usr/include/sys/timerfd.h` | 591 |
| `/usr/include/sys/times.h` | 301 |
| `/usr/include/sys/timex.h` | 2,160 |
| `/usr/include/sys/ttydefaults.h` | 831 |
| `/usr/include/sys/types.h` | 1,886 |
| `/usr/include/sys/ucontext.h` | 22 |
| `/usr/include/sys/uio.h` | 1,346 |
| `/usr/include/sys/un.h` | 472 |
| `/usr/include/sys/user.h` | 334 |
| `/usr/include/sys/utsname.h` | 372 |
| `/usr/include/sys/vfs.h` | 24 |
| `/usr/include/sys/vt.h` | 21 |
| `/usr/include/sys/wait.h` | 1,446 |
| `/usr/include/sys/xattr.h` | 921 |
| `/usr/include/syscall.h` | 25 |
| `/usr/include/sysexits.h` | 430 |
| `/usr/include/syslog.h` | 2,739 |
| `/usr/include/tar.h` | 578 |
| `/usr/include/termios.h` | 968 |
| `/usr/include/tgmath.h` | 8,558 |
| `/usr/include/threads.h` | 1,795 |
| `/usr/include/time.h` | 4,410 |
| `/usr/include/uchar.h` | 629 |
| `/usr/include/ucontext.h` | 495 |
| `/usr/include/ulimit.h` | 183 |
| `/usr/include/unistd.h` | 13,741 |
| `/usr/include/utime.h` | 343 |
| `/usr/include/utmp.h` | 998 |
| `/usr/include/utmpx.h` | 1,302 |
| `/usr/include/values.h` | 846 |
| `/usr/include/wait.h` | 87 |
| `/usr/include/wchar.h` | 6,875 |
| `/usr/include/wctype.h` | 1,915 |
| `/usr/include/wordexp.h` | 650 |
| `/usr/lib/crt1.o` | 5,672 |
| `/usr/lib/crti.o` | 2,872 |
| `/usr/lib/crtn.o` | 2,816 |
| `/usr/lib/libc.a` | 11,182,236 |
| `/usr/lib/tcc/include/float.h` | 1,930 |
| `/usr/lib/tcc/include/stdalign.h` | 354 |
| `/usr/lib/tcc/include/stdarg.h` | 335 |
| `/usr/lib/tcc/include/stdatomic.h` | 7,890 |
| `/usr/lib/tcc/include/stdbool.h` | 176 |
| `/usr/lib/tcc/include/stddef.h` | 1,072 |
| `/usr/lib/tcc/include/stdnoreturn.h` | 125 |
| `/usr/lib/tcc/include/tccdefs.h` | 11,685 |
| `/usr/lib/tcc/include/tgmath.h` | 3,954 |
| `/usr/lib/tcc/include/varargs.h` | 355 |
| `/usr/lib/tcc/libtcc1.a` | 18,156 |

</details>

The same machine-readable inventory is `/tmp/codex-tcc/added-files.tsv`; directory entries and symlinks have no regular-file payload. Tar overhead is accounted for in the complete-image table below.

## The Node experiment (exact commands and output)

Working directory: `/home/netoneko/github.com/netoneko/akuma`. Node **v26.13.1**, the site's unchanged `../live.akuma.sh/site/run-node.mjs`, and the first pass's PoC JIT kernel/BusyBox assets were used. Every primary mode boots a fresh instance with `--net none`. Shell status markers report the actual compiler/program statuses; the surrounding shell exits 0 because its final `echo` succeeds.

### Kernel build

```sh
cd ../unkernel
poc/akuma/build.sh build > /tmp/codex-tcc/build.log 2>&1
```

Cargo succeeded, but Zig's default global cache was unwritable:

```text
Finished `release` profile [optimized] target(s) in 43.93s
error: sub-compilation of musl crt1.o failed
    note: failed to check cache: manifest_create ReadOnlyFileSystem
```

The same cache error appeared for libzigc, compiler_rt and libc.a. Successful retry (no source patch):

```sh
cp -a /home/netoneko/.cache/zig /tmp/codex-tcc/zig-cache
ZIG_GLOBAL_CACHE_DIR=/tmp/codex-tcc/zig-cache \
  poc/akuma/build.sh build > /tmp/codex-tcc/build-retry.log 2>&1
```

This completed with exit 0 and `Finished ... in 44.34s` for Cargo. That duration is the Cargo stage, not whole-build wall time. The built module identifies itself as `Akuma 0.0.9 (4c5bfc71-release-wasm64)`.

### Compiler build inputs (resolved)

The user supplied the three artifacts in `/tmp/codex-tcc/artifacts/`, built from this checkout with the TinyCC submodule initialized. Build provenance supplied with them: `userspace/tcc/build.rs:20`'s `musl-dev-1.2.6-r2.apk` URL now returns 404; the artifact build used **1.2.6-r7**. It required `CC_aarch64_unknown_none=clang`, `CFLAGS_aarch64_unknown_none=--target=aarch64-unknown-none`, llvm-ar and the encoded userspace linker flags. Plain Cargo otherwise selects host gcc for `.S` and fails. This follow-up did not change the tracked build script or initialize a submodule itself.

Executed staging recipe (`/tmp/codex-tcc/stage-followup.sh`):

```sh
stage=/tmp/codex-tcc/rootfs-tcc-full
cp -a ../unkernel/vendor/build/akuma-poc/rootfs-stage "$stage"
mkdir -p "$stage/tmp"
cp /tmp/codex-tcc/artifacts/tcc "$stage/bin/tcc"
chmod +x "$stage/bin/tcc"
tar -xzif /tmp/codex-tcc/artifacts/musl-dev-aarch64.apk \
  --warning=no-unknown-keyword -C "$stage" \
  usr/include usr/lib/crt1.o usr/lib/crti.o usr/lib/crtn.o usr/lib/libc.a
tar -xf /tmp/codex-tcc/artifacts/libtcc1.tar -C "$stage"
cat > "$stage/tmp/hello.c" <<'C'
#include <stdio.h>
int main(void) { puts("Hello, Akuma!"); return 0; }
C
tar --format=ustar --owner=0 --group=0 --numeric-owner \
  -cf /tmp/codex-tcc/rootfs-tcc-full.tar -C "$stage" .
ln -s /tmp/codex-tcc/rootfs-tcc-full.tar \
  ../unkernel/vendor/build/akuma-poc/site/rootfs-tcc-full.tar
```

GNU tar's `-i` reads across the APK's concatenated gzip/tar streams. All staging commands succeeded. The runner joins `--rootfs` to `--site`; use the basename and symlink above. An initial absolute-rootfs invocation failed in host `readFileSync` before boot, and was corrected; it is not a TinyCC result.

### Noninteractive Node attempt

Each command uses this prefix:

```sh
node ../live.akuma.sh/site/run-node.mjs \
  --site ../unkernel/vendor/build/akuma-poc/site \
  --net none --rootfs rootfs-tcc-full.tar --sh 'COMMAND'
```

Exact `COMMAND` strings and complete captured guest output follow. Measured wall time includes Node startup, wasm compilation/boot, shell, TinyCC and execution. Exact argv, output and monotonic durations are saved in `/tmp/codex-tcc/{static,default,run}-followup.json`; orchestration is `run-followup.py` (45-second timeout, none reached).

**static: 4.245 s wall; Node/shell exit 0.**

```sh
tcc -static -o /tmp/hello /tmp/hello.c; s=$?; echo compile-static=$s; if [ $s = 0 ]; then /tmp/hello; echo run-static=$?; fi
```

```text
tcc: open('/usr/lib/crt1.o') -> SUCCESS (fd=3)
tcc: open('/usr/lib/crti.o') -> SUCCESS (fd=3)
tcc: open('/usr/lib/libc.a') -> SUCCESS (fd=3)
tcc: open('/usr/lib/libtcc1.a') -> FAILED (-2)
tcc: open('/usr/lib/tcc/libtcc1.a') -> SUCCESS (fd=3)
tcc: open('/usr/lib/libc.a') -> SUCCESS (fd=3)
tcc: open('/usr/lib/crtn.o') -> SUCCESS (fd=3)
compile-static=0
Hello, Akuma!
run-static=0
```

**default: 4.218 s wall; Node/shell exit 0.**

```sh
tcc -o /tmp/hello /tmp/hello.c; s=$?; echo compile-default=$s; if [ $s = 0 ]; then /tmp/hello; echo run-default=$?; fi
```

```text
tcc: open('/usr/lib/crt1.o') -> SUCCESS (fd=3)
tcc: open('/usr/lib/crti.o') -> SUCCESS (fd=3)
tcc: open('/usr/lib/libc.a') -> SUCCESS (fd=3)
tcc: open('/usr/lib/libtcc1.a') -> FAILED (-2)
tcc: open('/usr/lib/tcc/libtcc1.a') -> SUCCESS (fd=3)
tcc: open('/usr/lib/libc.a') -> SUCCESS (fd=3)
tcc: open('/usr/lib/crtn.o') -> SUCCESS (fd=3)
compile-default=0
Segmentation fault
run-default=139
```

**run: 3.803 s wall; Node/shell exit 0.**

```sh
tcc -run /tmp/hello.c; echo tcc-run=$?
```

```text
tcc: open('/usr/lib/runmain.o') -> FAILED (-2)
tcc: open('/usr/lib/tcc/runmain.o') -> FAILED (-2)
tcc: error: file 'runmain.o' not found
tcc: open('/usr/lib/libc.a') -> SUCCESS (fd=3)
tcc: open('/usr/lib/libtcc1.a') -> FAILED (-2)
tcc: open('/usr/lib/tcc/libtcc1.a') -> SUCCESS (fd=3)
tcc: open('/usr/lib/libc.a') -> SUCCESS (fd=3)
tcc: error: _runmain not defined
tcc-run=1
```


The static output is **11,411 bytes**; the default output is **13,356 bytes**. A dependency probe used:

```sh
tcc -static -MD -MF /tmp/hello.d -o /tmp/hello /tmp/hello.c
cat /tmp/hello.d
```

```text
/tmp/hello: \
  /tmp/hello.c \
  /usr/lib/tcc/include/tccdefs.h \
  /usr/include/stdio.h \
  /usr/include/features.h \
  /usr/include/bits/alltypes.h
```

The trim was made by copying the full stage, replacing `usr/include` with those three public headers, and repacking with the identical tar flags. With `--rootfs rootfs-tcc-trim.tar`, the exact guest command `tcc -static -o /tmp/hello /tmp/hello.c; echo compile=$?; /tmp/hello; echo run=$?` reported `compile=0`, `Hello, Akuma!`, `run=0`. Node exited 0; `/usr/bin/time` recorded **4.37 s** and **144,476 KiB** host maximum RSS. Full open-path diagnostics are in `trim-test.log`.

Default-output diagnosis: the verbose run faults on a **write to 0x0 at PC 0x411a08**. Guest `od -An -v -tx1 /tmp/hello` was decoded on the host into `/tmp/codex-tcc/default-hello.elf`; `readelf -l -r` shows a one-byte NUL `PT_INTERP` and **11 R_AARCH64_GLOB_DAT relocations**. `config.h:10` supplies the empty path; `tinycc/tccelf.c:3047–3053` still emits dynamic-link sections without `-static`. `crates/akuma-elf-exec/src/lib.rs:216–218` treats the one-byte interpreter as absent, so the program starts without a loader resolving its GOT. This is a compiler configuration/output mismatch, not missing libc.a or insufficient rootfs space. With the same stage and compiler:

```sh
tcc -Wl,-dynamic-linker=/lib/ld-musl-aarch64.so.1 -o /tmp/fixed /tmp/hello.c
/tmp/fixed
echo fixed=$?
```

```text
Hello, Akuma!
fixed=0
```

A separately timed repeat (`interp-fixed-timed.log`) recorded **4.25 s wall** and **147,276 KiB** max RSS and Node/shell exit 0, with compiler and program statuses both 0. This successful control uses the base's existing musl loader, even though the link selected libc.a. Prefer the simpler validated `-static` command for the demo. No source patch is needed for it.

For `-run`, the supplied `libtcc1.tar` lacks **`runmain.o`**: `tinycc/tccrun.c:239` unconditionally requests it, while `userspace/tcc/build.rs:260–282` packages libtcc1 plus headers. Built the checkout-matching support object and staged a diagnostic image:

```sh
clang --target=aarch64-unknown-none -O2 -c \
  userspace/tcc/tinycc/lib/runmain.c -o /tmp/codex-tcc/runmain.o
cp -a /tmp/codex-tcc/rootfs-tcc-full /tmp/codex-tcc/rootfs-tcc-runmain
cp /tmp/codex-tcc/runmain.o /tmp/codex-tcc/rootfs-tcc-runmain/usr/lib/tcc/
printf 'int main(void) { return 42; }\n' \
  > /tmp/codex-tcc/rootfs-tcc-runmain/tmp/return42.c
```

After repacking with the same tar flags and adding the site symlink, ran the standard Node prefix with `--rootfs rootfs-tcc-runmain.tar --verbose`, wrapped in `/usr/bin/time -f 'wall-seconds=%e node-maxRSS-KiB=%M host-exit=%x'`, and guest command:

```sh
tcc -run /tmp/return42.c; echo return42=$?; tcc -run /tmp/hello.c; echo hello=$?
```

Both compiles find `runmain.o` and resolve the libraries, but execution faults (139):

```text
[akuma] pid 2: segfault (Exec) at 0x100000d1ac (signal 11) pc=0x100000d1ac
Segmentation fault
return42=139
[akuma] pid 3: segfault (Exec) at 0x10000971b8 (signal 11) pc=0x10000971b8
Segmentation fault
hello=139
```

Full timed log: `/tmp/codex-tcc/runmain-timed-test.log`; **4.91 s wall**, **142,004 KiB** host max RSS, Node/shell exit 0. Its kernel summary reports 3,244 ms guest elapsed. The earlier untimed diagnostic is retained as `runmain-test.log`. TinyCC allocates run memory from malloc (`tinycc/tccrun.c:145–147`), then calls `protect_pages` (`:428`, `:490`). The Akuma port's `userspace/tcc/src/main.rs:252–255` **returns success without applying mprotect**, so the code stays non-executable.

In the existing throwaway compiler copy under `/tmp/codex-tcc/userspace/tcc`, replaced only that function's body/signature with a syscall forwarder:

```rust
pub unsafe extern "C" fn mprotect(addr: *mut c_void, len: usize, prot: c_int) -> c_int {
    libakuma::syscall(226, addr as u64, len as u64, prot as u64, 0, 0, 0) as c_int
}
```

The scratch copy also received the now-initialized TinyCC sources, the supplied APK cache, and the r7 URL correction for provenance; its pre-existing moved libakuma manifest points at this checkout's `akuma-boot` crate. Exact successful rebuild command (`build-scratch.sh`, log `rebuild-mprotect-final.log`, exit 0; Cargo reports 2m 07s):

```sh
CC_aarch64_unknown_none=clang \
CFLAGS_aarch64_unknown_none=--target=aarch64-unknown-none \
AR_aarch64_unknown_none=/usr/lib/llvm-14/bin/llvm-ar \
CARGO_TARGET_DIR=/tmp/codex-tcc/tcc-target \
CARGO_ENCODED_RUSTFLAGS=$'-C\x1frelocation-model=static\x1f-C\x1flink-arg=-T/tmp/codex-tcc/userspace/linker.ld\x1f-C\x1flink-arg=-z\x1f-C\x1flink-arg=max-page-size=0x1000' \
cargo build --offline --release --target aarch64-unknown-none \
  --manifest-path /tmp/codex-tcc/userspace/tcc/Cargo.toml
```

An earlier attempt with bare `llvm-ar` failed because this host only exposes it at the explicit path above. The rebuilt compiler is still **229,864 bytes**. Copied the runmain stage to `rootfs-tcc-fixed`, replaced `/bin/tcc` with `/tmp/codex-tcc/tcc-target/aarch64-unknown-none/release/tcc`, and repacked. Exact proof command:

```sh
/usr/bin/time -f 'wall-seconds=%e node-maxRSS-KiB=%M host-exit=%x' \
  node ../live.akuma.sh/site/run-node.mjs \
  --site ../unkernel/vendor/build/akuma-poc/site \
  --rootfs rootfs-tcc-fixed.tar --net none --verbose \
  --sh 'tcc -run /tmp/return42.c; echo return42=$?; tcc -run /tmp/hello.c; echo hello=$?'
```

After normal successful runtime-library open diagnostics:

```text
return42=42
Hello, Akuma!
hello=0
[akuma] exit=0 instret=11988923 time=2745ms syscalls=836 faults=635 forks=2 execs=2 frames=95
wall-seconds=4.32 node-maxRSS-KiB=146060 host-exit=0
```

Full log: `mprotect-fixed-test.log`. Thus **adding the 3,752-byte runmain.o and forwarding mprotect proves native `-run` for these programs without changing the kernel**. The diagnostic fixed tar is 20,500,480 bytes (also contains the 28-byte return42 source); the main full/trimmed cost table deliberately measures the supplied compiler/runtime, not the patched variant. General libc initialization, TLS, larger programs and repeated self-modifying code are not established by this hello test. This is a proof fix, not a production errno-wrapper implementation.


### Executable-memory control experiment

To test the suspected kernel limitation independently of the missing compiler, built `/tmp/codex-tcc/execprobe.c`:

```c
#include <sys/mman.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
int main(int argc, char **argv) {
 int prot = argc>1 ? PROT_READ|PROT_WRITE : PROT_READ|PROT_WRITE|PROT_EXEC;
 uint32_t *p=mmap(0,4096,prot,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
 if(p==MAP_FAILED) {perror("mmap");return 1;}
 p[0]=0x52800540; p[1]=0xd65f03c0; /* mov w0,#42; ret */
 if(argc>1 && strcmp(argv[1],"stub")) {
   if(mprotect(p,4096,PROT_READ|PROT_EXEC)) {perror("mprotect");return 2;}
 }
 fflush(stdout);
 int result=((int(*)(void))p)();
 printf("execprobe: %s result=%d\n",argc>1?argv[1]:"rwx",result);
 return result==42?0:3;
}
```

Exact build/run commands, from the Akuma checkout:

```sh
ZIG_GLOBAL_CACHE_DIR=/tmp/codex-tcc/zig-cache \
  ../unkernel/vendor/toolchain/zig-dl/*/zig cc \
  -target aarch64-linux-musl -O2 -static \
  -o /tmp/codex-tcc/execprobe.elf /tmp/codex-tcc/execprobe.c
cp /tmp/codex-tcc/execprobe.elf ../unkernel/vendor/build/akuma-poc/site/
node ../unkernel/vendor/build/akuma-poc/site/run-node.mjs --net none execprobe.elf
node ../unkernel/vendor/build/akuma-poc/site/run-node.mjs --net none execprobe.elf protect
node ../unkernel/vendor/build/akuma-poc/site/run-node.mjs --net none --verbose execprobe.elf stub
```

The first two exited 0:

```text
execprobe: rwx result=42
execprobe: protect result=42
```

The third exited 139:

```text
[akuma] pid 1: segfault (Exec) at 0x1000000000 (signal 11) pc=0x1000000000
[akuma] exit=139 instret=1519 time=460ms syscalls=2 faults=14 forks=0 execs=0 frames=95
```

The probe writes fresh machine code and calls it without an explicit cache-flush operation. This proves initial execution of that code works in this setup; it does not establish invalidation correctness when rewriting already JIT-compiled guest code.

### Runtime-memory measurement

The existing scratch `/tmp/codex-tcc/instrumented-site/` copies of the site host/runner print wasm linear-memory sizes and Node max RSS. For this follow-up, the scratch runner also timestamps `MARK_` output using `performance.now()`; no tracked host file changed. Run:

```sh
/usr/bin/time -f 'wall-seconds=%e node-maxRSS-KiB=%M host-exit=%x' \
  node /tmp/codex-tcc/instrumented-site/run-node.mjs --net none \
  --rootfs rootfs-tcc-full.tar --sh \
  'echo MARK_COMPILE_BEGIN; tcc -static -o /tmp/hello /tmp/hello.c; s=$?; echo MARK_COMPILE_END=$s; echo MARK_RUN_BEGIN; /tmp/hello; s=$?; echo MARK_RUN_END=$s; cat /proc/meminfo'
```

`full-memory-timing-real.log` records initial/boot/final linear memory **93,061,120 / 361,496,576 / 361,496,576 bytes**. Compilation and execution both returned 0. Host-output timestamps bracket compile at **2301.816–4791.551 ms (2.490 s)** and program execution at **4793.485–4821.564 ms (28.079 ms)**. These intervals include shell fork/exec/status reporting; they are not compiler-internal CPU time. This was one fresh boot with JIT enabled, compiler pages cold, and shell/boot code already executed; it is not a statistical benchmark or browser measurement.

Whole-process wall time was **5.46 s**, max RSS **142,204 KiB** (138.87 MiB). The host's pre-exit sample was 141,428 KiB. `/proc/meminfo` after compilation and execution reported 262,144 KiB total and 260,604 KiB free: **1,540 KiB frames used at that snapshot, not peak compiler memory**. No OOM occurred. Linear capacity remains **344.75 MiB**, including fixed 256 MiB guest RAM; host RSS reflects lazy page commitment and also includes V8/JIT and tar buffers. No guest working-set high-water counter was added, so a compiler peak is still unmeasured.

An attempted BusyBox `time` wrapper returned `time: vfork: Function not implemented` without launching TinyCC; the marker run above replaced it. Do not interpret that auxiliary timing-tool failure as a compiler failure.

## Costs (table)

These are whole uncompressed ustar archives and whole-archive recompressions (Node `node:zlib`, gzip level 9, Brotli quality 6). They are local measurements, not observed HTTP transfers. Every before/after archive was packed with the same ownership/ustar options; baseline raw/compressed bytes match the first pass. MB uses decimal units.

| Artifact | Raw bytes (MB) | gzip-9 bytes (MB) | Brotli-6 bytes (MB) |
| --- | ---: | ---: | ---: |
| Basic PoC before | 8,366,080 (8.366) | 4,095,783 (4.096) | 3,666,778 (3.667) |
| Full TinyCC + musl headers after | 20,490,240 (20.490) | 6,782,872 (6.783) | 5,841,616 (5.842) |
| Hello-header trim after | 19,875,840 (19.876) | 6,667,440 (6.667) | 5,729,606 (5.730) |
| **Full increment** | 12,124,160 (12.124) | 2,687,089 (2.687) | 2,174,838 (2.175) |
| **Trim increment** | 11,509,760 (11.510) | 2,571,657 (2.572) | 2,062,828 (2.063) |
| PoC kernel (unchanged, first-pass build) | 1,057,856 (1.058) | 260,462 (0.260) | 229,837 (0.230) |
| Separate BusyBox boot ELF | 1,116,408 (1.116) | 673,325 (0.673) | 647,771 (0.648) |
| Local public rootfs (Nov 29, first-pass measurement) | 18,677,760 (18.678) | 9,116,703 (9.117) | 8,131,964 (8.132) |

The full PoC boot assets (kernel + compiler rootfs + separately loaded BusyBox) total **22,664,504 raw / 7,716,659 gzip / 6,719,224 Brotli bytes**. HTML/JS/CSS/fonts and source/license downloads are excluded. No page-rootfs merge or production server Content-Encoding measurement was performed. The wasm binary need not grow to deliver these files as a separate rootfs asset.

Payload accounting: base 38 regular files / 8,270,101 bytes; full 271 / 20,207,042; trim 58 / 19,758,138. The full tar has 406 entries (trim: 187); boot reports 411 filesystem entries / 414 inodes including devices, safely below `crates/akuma-rootfs/src/lib.rs:26`'s 4096-inode limit. Full tar overhead grows by 187,219 bytes beyond the 11,936,941 added payload bytes. The largest added file, libc.a, is 11,182,236 bytes; the generated hello is only 11,411 bytes and fits the 16 MiB executable scratch limit (`crates/akuma-kernel-wasm-core/src/lib.rs:39`).

**ROOTFS_MAX stays 48 MiB = 50,331,648 bytes** (`crates/akuma-kernel-wasm-core/src/rootfs.rs:16`, rejection at `:47`). The full 20,490,240-byte tar leaves **29,841,408 bytes** headroom. Compression has no effect on this cap. Read-only tar files are borrowed from the archive buffer until written (`crates/akuma-rootfs/src/archive.rs:95`); loading this larger archive does not itself enlarge wasm linear capacity. Host download/decoded buffers and touched pages do increase host memory use.

Reproduce all measurements with:

```sh
python3 /tmp/codex-tcc/measure-followup.py
node /tmp/codex-tcc/quick-sizes.mjs \
  /tmp/codex-tcc/rootfs-tcc-base.tar \
  /tmp/codex-tcc/rootfs-tcc-full.tar \
  /tmp/codex-tcc/rootfs-tcc-trim.tar
```

The compressor is:

```js
import {readFileSync} from "node:fs";
import {gzipSync,brotliCompressSync,constants} from "node:zlib";
for (const path of process.argv.slice(2)) {
  const b = readFileSync(path);
  console.log(path, b.length, gzipSync(b,{level:9}).length,
    brotliCompressSync(b,{params:{[constants.BROTLI_PARAM_QUALITY]:6}}).length);
}
```

## What blocks it / changes needed (with file:line)

| Finding | Measured evidence / exact cause | Required change |
| --- | --- | --- |
| Static compile and execute **works** | Supplied compiler; full and trimmed rootfs; hello exits 0 | Stage measured files; use `tcc -static`. No kernel change. |
| Build-input blocker resolved | Initialized TinyCC plus supplied compiler, runtime and aarch64 musl-dev r7 | For future builds, correct stale r2 pin (`userspace/tcc/build.rs:20`) and use target clang/llvm-ar and userspace linker flags. The tracked pin was not edited here. |
| Plain compile succeeds, output faults 139 | Empty `CONFIG_TCC_ELFINTERP` (`src/config.h:10`); dynamic sections emitted (`tinycc/tccelf.c:3047`); null interpreter ignored (`crates/akuma-elf-exec/src/lib.rs:216`); pending GOT relocations | Use `-static`, or configure a valid musl interpreter. The `-Wl,-dynamic-linker=/lib/ld-musl-aarch64.so.1` control runs successfully with no source edit. |
| Stock `-run` fails 1 | `tinycc/tccrun.c:239` requests runmain.o, missing from `build.rs:263` runtime packaging | Build/ship checkout-matching runmain.o (3,752-byte diagnostic object tested). |
| With runmain.o alone, `-run` faults 139 on Exec | No-op `src/main.rs:252` mprotect; TinyCC's permission change at `tinycc/tccrun.c:490` never reaches the kernel | Scratch syscall-226 forwarding fixes both return42 and hello. Kernel syscall/mapping support already exists (`crates/akuma-kernel-wasm-core/src/syscall.rs:180`, `crates/akuma-mmu/src/sv48.rs:189`). |
| No rootfs, inode, ELF-size or OOM blocker observed | Full tar 20.490 MB, mount 414 inodes; hello 11,411 bytes; successful compile | Retain present limits. PMM working-set high-water still needs separate measurement for capacity tuning. |
| BusyBox time cannot launch the command | Its vfork path returns ENOSYS | Use host timing/output markers as above; this does not block TinyCC. |

The static compile-to-file workflow needs no executable compiler heap; ELF output receives executable segment mappings in `crates/akuma-kernel-wasm-core/src/process.rs:207`. The actual `-run` experiment confirms that adding the support object and fixing the user-space permission shim suffices for these demos. Cache helper stubs and dlopen/dlsym shims were not changed; no broader symbol/TLS/cache correctness claim follows from hello.

## The button (sketch)

No button implementation was made. The validated static workflow can use the existing host contract with a BusyBox noninteractive shell and a compiler-equipped rootfs. Fetch the wasm, BusyBox ELF and that rootfs (optionally lazy-load a separate compiler-demo rootfs on first use), then call the existing `run({wasm, elf, rootfs, argv, envp, write, ...})` API (`../live.akuma.sh/site/host.js:43`). The host already copies the tar with `akuma_rootfs_buf`, copies NUL-separated argv/environment into `akuma_args_buf`, starts the guest with `akuma_start`, and drives `akuma_step` (host.js:145–181).

For a fixed hello demo, send argv:

```js
["/bin/busybox", "sh", "-c", `cat >/tmp/hello.c <<'AKUMA_C_SOURCE'
#include <stdio.h>
int main(void) { puts("Hello, Akuma!"); return 0; }
AKUMA_C_SOURCE
/bin/tcc -static -B /usr/lib/tcc -o /tmp/hello /tmp/hello.c && /tmp/hello`]
```

Capture fd 1/2 through `write`, show compilation errors/exit status, and disable duplicate launches while it runs. This writes and compiles **inside the guest**; no server-side compiler or network relay is needed once assets are downloaded. The `&&` ensures a failed compilation cannot run an earlier output. For editable C, encode the input as base64 using host JS and have BusyBox decode it to the source path; never interpolate arbitrary editor contents into shell syntax or a fixed-delimiter heredoc. A worker would allow the page to terminate an infinite-loop program and release its wasm instance.

The current `run` function owns the instance and runs until init exits; it exposes terminal attachment, not a general live file-upload/exec API. A fresh compiler-demo instance therefore requires no new kernel ABI. Reusing the existing interactive shell would need page-side coordination through its TTY (e.g. an encoded shell command), or a deliberately added upload/exec host interface. Do not assume a call to `run()` injects a process into an already running instance.

## Open questions

- Measure compiler PMM/guest working-set peak, beyond the post-exit frame snapshot and host RSS measured here; then tune browser capacity if needed.
- Test Chrome/browser performance and memory, a real button, cancellation, and larger editable demos. Only Node acceptance is established.
- If shipping `-run`, integrate runmain.o packaging and a proper syscall/errno mprotect wrapper in a separately authorized implementation change; test libc/TLS/constructors and repeated code execution.
- If supporting flagless output, choose a valid interpreter configuration or a deliberate static default and test that product policy. The explicit interpreter override already works.
- Pin the APK to a stable release/cache and keep compiler/runtime architecture and version aligned; `latest-stable` plus a package revision is not a durable lock.
- Measure deployed HTTP Content-Encoding and transfer bytes. The compressed figures here use explicit local gzip/Brotli settings.

## Background

- [Low-memory TinyCC: binary size, musl payload and native compilation floor](TCC_LOW_MEMORY.md)
- [Musl compatibility and the current runtime packaging model](MUSL_COMPATIBILITY.md)
- [Wasm filesystem and crate reuse](AKUMA_WASM_CRATE_REUSE.md)
- [Wasm syscall I/O and exec reuse](AKUMA_WASM_IO_AND_EXEC_REUSE.md)
- [Wasm runtime and descriptor seams](AKUMA_WASM_RUNTIME_SEAM_AND_PORTS.md)
- [Wasm socket table and earlier runtime analysis](AKUMA_WASM_SOCKET_TABLE.md)
