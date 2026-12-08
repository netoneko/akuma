# Firefox's fork server and thread ceiling: `clone` ignored its stack, the process table held 240 threads (2026-12-08)

**Status:** two fixes. With them (and `GLYCIN_FD0_SO_PEERPIDFD.md`) the Firefox kiosk on the yoga7 renders akuma.sh
with no crash.

## Symptom

With the glycin fd-0 bug fixed (`GLYCIN_FD0_SO_PEERPIDFD.md`), the Firefox kiosk on the yoga7 still died about 10 s
in: content processes and then the parent took `SIGSEGV` at address 0. Firefox writes to address 0 on purpose in
`MOZ_CRASH`.

## Finding the assertion

amd64's `/proc/<pid>/maps` has no path column, so an `LD_PRELOAD` shim logged each library's load address
(`dl_iterate_phdr` at start, `dlinfo` after every `dlopen`). The yoga's `libxul.so` has the same build ID as
Alpine's current `firefox-161.0.1-r0`, so `firefox-dbg` symbolized it. The fork server's crash is
`mozilla::ipc::ForkServer::RunForkServer`, with `MOZ_CRASH(failed to fork)` (`ipc/glue/ForkServer.cpp:270`).

## Cause

The fork server forks through `SandboxLaunch::Fork`, which calls `clone(flags | SIGCHLD, stack)` on a 4 KiB stack
with namespace flags and no `CLONE_VM`. The child runs `CloneCallee` there and `longjmp`s back to the parent's
frame (`security/sandbox/linux/launch/SandboxLaunch.cpp`, `ForkWithFlags`).

`akuma_syscalls_proc::clone::decode` returned `Kind::Fork` without the stack ("the child resumes on the parent's
stack"), and amd64 and `akuma-tokio-kernel-core` forked with stack 0. The child therefore never ran the callee: it
returned through the parent's frames. A probe (`clone(fn, stack, flags|SIGCHLD)` for nine flag sets, child exits 7)
shows it: on Linux every child exits 7, on Akuma every child exits 0 and runs the rest of `main` again. The decode's own
test pinned the wrong answer (`decode(SIGCHLD, 0x1234) == Fork`). AArch64's glue path already passed the stack.

## Fix

`Kind::Fork { child_stack }`. amd64's `sys_fork_into` and the tokio kernels' `clone` pass it to the fork (`0` keeps
the parent's stack); the x86-only `fork`/`vfork` pass 0.

## Verified

- The probe matches Linux under KVM and on the yoga7: every child exits 7.
- `cargo test -p akuma-syscalls-proc` (5).
- amd64 boot suite: 769 passed, 0 failed.
- The fork server no longer reports `failed to fork`.

## 2. The process table held about 240 threads

With the fork server working, the parent still crashed: `storage::Service::OpenAsyncDatabase` called `Dispatch` on a
null event target, because the thread behind it was never created. An `LD_PRELOAD` hook on `pthread_create` logged
`EAGAIN` from `libnspr4` in the parent and in every content process, and the kernel logged
`clone_thread failed: Process table full`.

Every thread is a `Process` in `akuma-exec`'s table, which was a fixed 256 while amd64 has 512 thread slots. A probe
creating idle threads stopped at 239 on Akuma (2000 on Linux, where it stopped by choice), and two processes split
the same ceiling (128 + 109). Firefox on one page on Linux: 5 processes, 133 threads; the kiosk adds a GPU path,
glycin loaders, the compositor and Akuma's services.

**Fix:** `MAX_PROCESSES = MAX_THREADS` (512 on amd64; 256 elsewhere, unchanged). The arrays sized by it on the 32 KiB
kernel stack were kept near their old size: `pend_signal_to_group` uses parallel `[Pid]`/`[ThreadRef]` arrays (6 KiB,
was 24-byte tuples), `for_each_live_group_thread` stores `u32` tids, and `collect_pids`/`collect_process_info`
reserve their `Vec` before the scan and push within capacity (no stack buffer, no allocation under the scan).

**Verified:** the probe reaches 504 under KVM and 488 on the yoga7 (other services hold the rest), and again on a
second run; amd64 boot suite 773/0; `cargo test -p akuma-exec` (118); all 9 premerge builds; the kiosk on the yoga7
showed akuma.sh and stayed up with no `[sig!]` or `[Fault]` line.

## Still open

- amd64's `/proc/<pid>/maps` has no path column, `/proc/<pid>/status` reports `Threads: 1`, and a process's `comm`
  is its full path (`pgrep -x kiosk` never matches).
- `gfxtest` (Firefox's graphics probe) reads address 0 in a library it does not `dlopen`.
- ~~glycin's loaders spend about 600 ms in each `memfd_create`~~ A misreading: amd64 `[PSTATS]` named x86_64 281
  (`epoll_pwait`) `memfd_create` (`MEMFD_FTRUNCATE_SPARSE.md` fix 3, 2026-12-08).

## Aside

The yoga7's `libxul.so` matched Alpine's `firefox-dbg` by build ID, so the crash addresses symbolized against a
641 MB debug file. The user's note on seeing it again: libxul brings back memories.

## Background

- `GLYCIN_FD0_SO_PEERPIDFD.md`: the fd-0 crash fixed just before this.
- `FIREFOX_KIOSK_PIPE_LEAKS.md`: the kiosk runs.
