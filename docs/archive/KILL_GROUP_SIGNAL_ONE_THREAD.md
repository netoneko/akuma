# A caught process-directed signal ran its handler on every thread

## Symptom

On the yoga7 (amd64, `llama-perf` 18e8a60d), `llama-server` answered requests
normally and then never exited after one `SIGTERM`. Its log repeated "Received
second interrupt, terminating immediately" 18 to 23 times, and it had to be
killed with `SIGKILL`. llama-server's handler treats a second call as an
escalation and exits from inside the handler.

## Cause

`kill(pid, sig)` reaches `akuma_exec::process::pend_signal_to_group`. That
function pended the signal on **every** thread of the group and raised every
thread's interrupt bit. That is right for `SIGKILL` and for fatal defaults,
which end the whole group anyway. For a signal with a user handler it is
wrong: POSIX delivers a process-directed signal to **one** thread that does
not block it. So each thread ran the handler once, and every thread parked in
a syscall woke with a spurious `EINTR`. llama-server's handler then ran a
dozen times, and that many threads called `exit` concurrently.

Reproduction (`sigone`, a static musl C program): 8 workers in `nanosleep`, a
counting `SIGTERM` handler, one `kill(getpid(), SIGTERM)`.

| Kernel | handler runs | worker `EINTR`s |
|---|---:|---:|
| Linux (this workstation) | 1 | 0 |
| Akuma before (KVM, SMP=4, 3 runs) | 9 | 8 |
| Akuma after (KVM, SMP=4, 3 runs) | 1 | 0 |

## Fix

A new pure function, `akuma_syscalls_signal::group_handler_thread(masks,
sig)`, picks the thread:

1. the signalled pid's own thread, if it does not block `sig`;
2. otherwise the first sibling that does not;
3. if every thread blocks it, the target's own thread, where the signal waits
   until that thread unblocks it. A per-thread pending set has no shared
   process queue, so this is the closest equivalent.

`pend_signal_to_group` uses it when the disposition is a user handler, and
only then. It interrupts and pends only that thread. `SIGKILL`, `SIGSTOP`,
default and ignored dispositions keep the group-wide pend. `akuma-exec` now
depends on `akuma-syscalls-signal`, which has no dependencies.

Every kernel shares this path through glue's `sys_kill` and `pidfd_send_signal`:
- the AArch64 and amd64 Akuma kernels;
- Taoxichuan, Shanghai and Denver.

It also covers the amd64 kernel's own `pend_signal_to_group` callers:
`signal.rs` and `exec_runtime.rs`.

## Verified

- Host tests: `akuma-syscalls-signal` (new
  `group_handler_thread_prefers_the_target_then_the_first_unblocking_sibling`)
  and `akuma-exec`'s signal tests pass.
- `sigone` under KVM, before and after: the table above.

## Open

- A signal that every thread blocks waits on the target's own thread. If
  another thread unblocks it first, Linux would deliver it there, and Akuma
  will not.
- llama-server on the yoga has not yet been rerun on the fixed kernel.
