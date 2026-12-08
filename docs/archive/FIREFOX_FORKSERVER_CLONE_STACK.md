# Firefox's fork server: `clone` without `CLONE_VM` ignored its stack (2026-12-08)

**Status:** fixed in the shared clone decode, verified against Linux and on the yoga7. Firefox still crashes, now on
the process-table ceiling (below).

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

## Still open

- **Thread creation fails: the process table is full at about 240 entries.** Every thread is a `Process`
  (`akuma-exec` `process::table::MAX_PROCESSES` = 256), while amd64 has 512 thread slots. A probe stops at 239
  threads on Akuma (2000 on Linux), and two processes share the ceiling (128 + 109). Firefox's `pthread_create`
  returns `EAGAIN` (the kernel logs `clone_thread failed: Process table full`). `OpenAsyncDatabase` then calls
  `Dispatch` on a null event target and the parent crashes. Raising the table needs the `MAX_PROCESSES` arrays on
  the kernel stack reworked first (`signal.rs`: 24-byte entries, 12 KiB at 512 on a 32 KiB stack).
- amd64's `/proc/<pid>/maps` has no path column, and `/proc/<pid>/status` reports `Threads: 1`.
- `gfxtest` (Firefox's graphics probe) reads address 0 in a library it does not `dlopen`.

## Background

- `GLYCIN_FD0_SO_PEERPIDFD.md`: the fd-0 crash fixed just before this.
- `FIREFOX_KIOSK_PIPE_LEAKS.md`: the kiosk runs.
