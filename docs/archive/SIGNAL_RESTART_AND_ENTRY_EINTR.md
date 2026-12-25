# SA_RESTART restarts, and only waits answer EINTR at entry (2026-12-25)

Closes `proposals/FUTURE_WORK.md` Y9, E1 and E2. Both main kernels (amd64 and AArch64); the tokio kernels
(Taoxichuan, Shanghai, Denver) are unaffected: they run with `pthread_kill_eintr_enabled = false`, so they never
consult the changed helper, and their syscall return paths were not touched.

The spec for every decision below is the `signal(7)` man page, section "Interruption of system calls and library
functions by signal handlers", and `nanosleep(2)`. No kernel source was read.

## Symptoms

1. **An `SA_RESTART` handler never ran while its thread was blocked.** `signal(3)` installs handlers with
   `SA_RESTART`, so `alarm(1); read(pipe)` with a handler hung forever: the wait loops treated a pending `SA_RESTART`
   signal as "not an interrupt" and went on waiting, and the handler was deferred to the syscall's own return.
   Repro: `userspace/probes/forktest/c_stress/sigrestart.c` case 1 hangs on the old kernel, amd64 and AArch64.
2. **Any non-blocking call could fail with `EINTR`.** glue's dispatch prologue answered `EINTR` to every syscall
   *not* on a hand-kept list while the thread's interrupt bit was up, and consumed the bit. Each miss cost a program
   (`CLOCK_GETTIME_EINTR_ON_SIGNAL.md`, `HX_MMAP_EINTR_ALLOC_ABORT.md`, `SIGNAL_FATAL_DEFAULT_LINUX.md`); `close`,
   `fstat`, `lseek`, `dup`, `fcntl(F_GETFL)` and dozens more were still exposed.
3. **AArch64's own `SA_RESTART` rewind re-ran the call on its result.** `deliver_signal_frame` moved ELR back onto
   the `svc` for an `EINTR` return but left `-4` in `x0`. It rarely fired while (1) held; once `SA_RESTART`
   signals interrupt waits it turned `nanosleep(&ts)` into `nanosleep(-4)`, which the libakuma raw-seconds ABI reads
   as a near-infinite sleep. It also fired on the `rt_sigreturn` path, rewinding a *restored* context.
4. **`nanosleep`/`clock_nanosleep` never wrote `rem`.** musl's `sleep(3)` returns `rem.tv_sec`, so an interrupted
   `sleep(5)` returned whatever was on the caller's stack (56 in the probe). The code comment claimed Linux does not
   fill it either; `nanosleep(2)` says it does.

## Fix

- **Two decisions, one table** — `akuma_syscalls::interrupt`, host-tested:
  - `interruptible_at_entry(nr, arg1)`: the calls that wait (read/write families, socket calls, `wait4`/`waitid`,
    `flock`, `fcntl(F_SETLKW/F_OFD_SETLKW)`, `futex` wait ops, and the never-restarted waits `epoll_pwait`,
    `ppoll`, `pselect6`, `nanosleep`, `clock_nanosleep`, `msgrcv`/`msgsnd`, `io_getevents`). Not `ioctl`, `openat`,
    `getrandom` (almost never block here), and not `rt_sigsuspend`/`rt_sigtimedwait` (an entry `EINTR` would
    return before the suspend mask is installed). glue's prologue now answers `EINTR` only for these, and a call off
    the list leaves the bit up for a wait or the handler frame (`signal_frame_installed`) to clear.
  - `restarts_after_handler(nr, arg1, sa_restart)`: `signal(7)`'s restartable list, `SA_RESTART` required.
- **The rewind is at the syscall return, once per kernel**, where the call's number and arguments are still known:
  amd64 `signal::deliver_pending` takes a `Restartable` (raw number, asm-generic number, second argument) and, for
  an `EINTR` result entering an `SA_RESTART` handler on the list, builds the frame from the register file moved back
  two bytes onto `syscall` with the number in `rax`; AArch64's post-`handle_syscall` delivery moves ELR back four
  bytes and puts the first argument back in `x0`, and undoes both if no handler is entered. The rewind inside
  `deliver_signal_frame` is gone; `syscall_is_non_restartable` is a view of the shared table for the boot suite.
- **`current_thread_has_pending_interrupt`** reports a pending `SA_RESTART` signal as an interrupt, so the wait
  returns `EINTR` and the return path runs the handler and re-issues the call. A signal only in the *delivered*
  record keeps the old rule: its handler already ran, nothing is left to deliver, and `EINTR` would reach the
  program with no handler entered.
- **`sleep_until`** in `akuma-syscalls-time` writes the time left into `rem` on `EINTR` (relative sleeps only for
  `clock_nanosleep`).

Data is never sent twice by a restart: every blocking read/write/send loop checked (glue `fs.rs` pipes,
`unixsock.rs`, `pty.rs`) returns the partial count when anything moved and `EINTR` only with nothing transferred.

## Verification

`userspace/probes/forktest/c_stress/sigrestart.c` (Linux is the reference; all cases pass there):

| case | Linux | old Akuma | new amd64 (KVM, SMP=12) | new AArch64 (TCG, SMP=4) |
|---|---|---|---|---|
| pipe `read` + `SA_RESTART`, handler supplies data | restarts, n=1 | hangs | restarts | restarts |
| pipe `read`, no `SA_RESTART` | `EINTR` | `EINTR` | `EINTR` | `EINTR` |
| `recv` + `SA_RESTART` | restarts | hangs | restarts | restarts |
| `nanosleep` + `SA_RESTART` | `EINTR`, rem=1 s | no interrupt | `EINTR`, rem=1 s | `EINTR`, rem=1 s (when the itimer fires, below) |
| `sleep(4)` interrupted at 1 s | 2 | garbage | 2 | 2 |
| `waitpid` across `SIGCHLD` (x20) | 20/20 handler first | | 20/20 | 2/20 (also 2/20 on the old kernel, below) |
| 2 s `SA_RESTART` storm vs `dup`/`close`/`fstat`/`lseek`/`mmap`/`fcntl`/`umask` | 0 `EINTR` | | 0 of 2.0 M calls | 0 of 57 k |
| blocking `read` under the storm | data | | data | data |

Also: `pthread_kill_eintr.c` passes both phases, and its `SA_RESTART` handler now runs once per signal during the
blocked read (100 of 100, as on Linux; 0 before). `sigmany` and `sigone` pass. amd64 boot suite 858/0, AArch64 boot
suite 302 passed with no failures (same as the base commit). busybox `sh`: `wait` for two background jobs, `kill
-TERM` of a job (143), pipelines.

## Still open

- **AArch64 `ITIMER_REAL` can miss while every thread sleeps**: under TCG a 100 ms timer did not fire during a 2 s
  `nanosleep`, and a 1 s alarm did not fire during `sleep(4)`, on the base commit as well as this one; `check_itimers`
  runs from the tick and an idle core arms no deadline for it. (amd64 under KVM: never missed.)
- **AArch64 posts `SIGCHLD` after the parent's wait has woken**: the handler ran before `waitpid` returned in 2 of 20
  runs (base commit too); Linux 20 of 20, amd64 20 of 20.
- **A restarted call starts over**: a restarted `futex` wait with a relative timeout waits its full timeout again
  (Linux adjusts it). Sockets with `SO_RCVTIMEO`/`SO_SNDTIMEO`, which `signal(7)` never restarts, are restarted.
- The ICMP `SIGALRM` exception (`akuma_syscalls_net::icmp_alarm_interrupt`, busybox `ping -W`) was left in place.
- The interrupt bit is raised for a caught signal on the thread chosen to take it even when every thread blocks it
  (`HandlerPick`'s fallback), so that thread's next *waiting* call still answers `EINTR` with no handler entered.
