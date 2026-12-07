# Firefox never finished shutting down: `pipe2(O_NONBLOCK)` and `shutdown(SHUT_RD)` (2026-12-07)

**Status:** fixed. Firefox 161 (Alpine) under KVM on the amd64 kernel now renders `--screenshot` and exits 0, with its
sandboxes on, in about 60–100 s. It previously ran until its own watchdog killed it at `XPCOMShutdownFinal`.

## Symptom

Every `firefox --headless --screenshot` wrote its PNG and then hung on the way out, under KVM and on the yoga7
metal alike:

```text
RunWatchdog: Shutdown hanging at step XPCOMShutdownFinal.
Segmentation fault
```

With `toolkit.asyncshutdown.log` the earlier runs named every built-in extension as an `AsyncShutdown` blocker,
stuck at `asyncEmitManifestEntry("background")`. That was the same hang seen from another side.

## How it was found

The new `/proc/<pid>/syscall` (below) showed, during the hang:
- The parent's `IPC I/O Parent` thread blocked in `read(fd 42, buf, 32)`. Fd 42 was a pipe private to the parent.
- The RDD and WebExtensions children were **zombies** under Firefox's fork server, which sat in `recvmsg` waiting
  for a request.

Firefox's source (`process_watcher_posix_sigchld.cc`, `ForkServer.cpp`) explains the design:
- The parent creates its `SIGCHLD` self-pipe with `pipe2(O_NONBLOCK | O_CLOEXEC)`. On wakeup its IPC I/O thread
  drains it with `read` until `read` stops returning bytes, then asks the fork server to `waitpid` each dead child
  (`Msg_WaitPid`).
- The fork server reaps only on request.

## Cause 1: `pipe2` dropped `O_NONBLOCK`

glue's `sys_pipe2` applied `O_CLOEXEC` and ignored `O_NONBLOCK`; `docs/reference/subsystems/syscalls/pipe.md` even
described the gap. The drain's last `read` on the now-empty pipe therefore blocked forever. The I/O thread never
sent `Msg_WaitPid`, the children stayed zombies, and the parent's shutdown waited for them.

**Fix:** `sys_pipe2` sets `O_NONBLOCK` on both ends.

## Cause 2: `shutdown(SHUT_RD)` did not wake a blocked `recvmsg`

With cause 1 fixed, the I/O thread went back to `epoll_pwait` and WebExtensions was reaped. Shutdown still hung:
- The main thread was in `futex(addr, FUTEX_WAIT_PRIVATE, 2)` on an address at the top of the `SandboxReporter`
  thread's stack mapping. In musl that is `pthread_join` waiting on a joinable thread's `detach_state`.
- `SandboxReporter` was still blocked in `recvmsg` on its socket.

Firefox stops that thread by shutting down the socket's read side and then joins it. Akuma recorded `SHUT_RD`, and
a *later* `recv` reported EOF, but nothing woke a receiver that was already parked. The receive loop had also read
the flag once before it started.

**Fix:**
- `akuma_pipes::PipeTable::wake_all` wakes every waiter on a pipe without changing it. glue's
  `unixsock::sys_shutdown` calls it on the socket's receive pipe for `SHUT_RD`.
- The receive loop re-reads the flag after registering as a waiter, so a shutdown that lands between its check and
  its park is seen either way.

## Verified

- Host tests:
  - `akuma-pipes`: `wake_all_wakes_a_parked_reader_and_leaves_the_pipe_alone`, 25 passed.
  - `akuma-exec` and `akuma-threading`: pass.
- amd64 boot suite under KVM: 512 passed. The 3 failures are the disk tests, as on the baseline (no disk attached).
- Firefox under KVM (4 vCPUs, sandboxes on): three consecutive runs exited 0 in 97, 64 and 58 s.
  - Before: every run ended at the watchdog.
  - With cause 1 fixed alone: still hung (cause 2).
- The repeated runs also exposed a kernel freeze, fixed separately: `FD_TABLE_SHOOTDOWN_DEADLOCK.md`.

## Diagnostic added: `/proc/<pid>/syscall`

Linux's format, number and six arguments, or `running`:
- The amd64 syscall entry records them per thread (`akuma_threading::note_syscall_entry`), and the exit clears them.
- The format is `akuma_procfs::render_syscall`, with host tests.
- The user `sp`/`pc` fields read `0x0`.
- AArch64 does not record entries, and the file is absent there.

It answers "where is every thread parked?" from userspace with no tracing kernel and no reboot. Every finding above
came from reading it.

## Still open

- `/proc/<pid>/comm` reads empty, and `/proc/<pid>/status`'s `Tgid` is the thread's own pid rather than its group's.
- AArch64 has no `/proc/<pid>/syscall`.
- `pipe2` ignores undefined flag bits instead of answering `EINVAL`. `O_DIRECT` is spelled differently on the two
  architectures, so a check needs the caller's ABI.

## Background

- `FIREFOX_MEMFD_SEALS.md`: the earlier Firefox fixes (seals, `TSYNC`) and this hang's first analysis.
- `TOKIO_PIPE_EPOLL_HANG.md`: the 2026-08-17 change that made `read` honour the pipe's flag once it was set.
- `DUP_LOST_O_NONBLOCK.md`: the same shape. `dup` dropped the non-blocking bit, and tokio's drain read of its
  signal socketpair parked forever.
- `UNIX_SOCKET_IMPROVEMENTS.md`: the earlier `SHUT_RD` fix, under which buffered bytes are still read before EOF.
  This change keeps that order: the woken reader returns EOF only from an empty buffer.
- `NGINX_MISSING_SYSCALLS.md`: `SHUT_RD` on the AF_INET side.
