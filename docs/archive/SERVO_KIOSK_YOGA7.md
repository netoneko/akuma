# Servo on the yoga7 panel, and `linux-tid`

2026-12-14. The official Servo nightly (`servo-x86_64-linux-gnu`, 2026-12-13, Servo 0.9.0-4f6d8c08f) runs
live.akuma.sh on the yoga7 under Akuma, in a window under `/bin/kiosk`: the page boots its own wasm Akuma to a
shell prompt, and a pointer click on the page's "uname" example runs the command in the guest. That needed one
kernel change, the `linux-tid` feature.

## Running a glibc Servo on a musl root

Akuma's root on p5 is Alpine. `overlays/yoga7/servo-bundle.sh` packs the nightly with the workstation's glibc
loader and every library `ldd` reports for servoshell, Mesa's software EGL (`libEGL_mesa`, `swrast_dri.so`) and
xkbcommon: 80 files, 374 MB, as `/root/servo-root`. servoshell's interpreter and RUNPATH point into the bundle
(patchelf); `kiosk-servo` sets `LD_LIBRARY_PATH` for what Mesa and winit `dlopen`, so the glibc loader never
reaches Akuma's musl `/usr/lib`. Headless (`-z`) it ran on the first try: the page booted and answered `uname -a`.

## Symptom 1: the window never opened

Under kiosk the client died 0.1 s after start, SIGSEGV, after winit's "Initializing the event loop outside of the
main thread". winit tests `gettid() == getpid()` with raw syscalls (rustix), so no preload can change the answer.
On Akuma a tid was the kernel thread slot (a python main thread: pid 24383, tid 100). That was a deliberate design
(`docs/reference/subsystems/syscalls/proc.md` § "TID vs PID"), so the fix went behind a feature, `linux-tid`,
off by default and enabled only in the yoga7 image (`overlays/yoga7/build.sh`).

`akuma_exec::process::user_tid` decides the user tid: the slot without the feature, the thread's own
`Process::pid` with it. `gettid`, `set_tid_address`, `clone`'s return and `*_SETTID` writes and the PI-futex owner
word publish through it; `tkill`/`tgkill` resolve through `user_tid::slot` (`table::thread_for_pid`).
`/proc/<pid>/task/` already listed threads by pid.

## Two wrong turns on the way

- **The feature did not reach the amd64 build.** The root manifest's `akuma-syscalls-glue` dependency is in the
  AArch64 target table; on amd64, glue comes in through `akuma-kernel-amd64`, so the root feature forwards to
  both (as `sound` does). The first yoga boot still had `gettid() != getpid()`. Check with
  `cargo tree -p akuma --target x86_64-unknown-none --features linux-tid -e features -i akuma-exec`.
- **`read_current_pid()` is the group id.** The first version built the user tid from it, so every thread's tid
  was the group's pid: winit passed, but SpiderMonkey takes its main-thread stack bounds on the same test, and
  Servo's script thread died with "Over recursed" and SIGSEGV. The thread's own pid is `current_pid()`. The same
  measurement showed `getpid()` already returns the group id on every thread, which corrected a stale "known
  residual divergence" in the proc doc.

## Verified

On the yoga7 (entry 7, kernel `no-tests,vfat,ext4,linux-tid`): a python main thread `pid 26 tid 26`, a second
thread `pid 26 tid 27`, `/proc/self/task` = `26 27`, `raise` and `pthread_kill` both delivered; `kiosk-servo`
showed live.akuma.sh at the `akuma:~#` prompt (`running · offline`) and a `KIOSK_CTL` click on "02 / uname"
printed `Akuma akuma 0.0.10 098e8fb6 aarch64 Linux` and the package list.

## Open

- `linux-tid` is not in any default image; before it is, run `scripts/gate.py` and the thread/signal probes
  (`userspace/probes/forktest/c_stress/{tidflags,abortsig,spawnalias}.c`) with it on.
- A tid from userspace for a thread with no process (a kernel thread) no longer resolves under `linux-tid`; only
  the host root could signal one before.
- `busybox httpd -p 127.0.0.1:18765 -h DIR` on the yoga7 did not daemonize and used 1:26 of CPU before it was
  killed; not investigated.
- Servo logs `uncaught exception: undefined` at `:0:1` on every load, on Linux too; harmless so far.

2026-12-15: the same bundle and `kiosk-servo` run our Boa build of Servo (no SpiderMonkey); see
`docs/archive/SERVO_ON_BOA_AKUMA.md`.
