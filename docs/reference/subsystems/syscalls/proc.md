# proc syscalls

fork / clone / vfork / execve / wait / exit, plus the credential queries.
Source: `src/syscall/proc.rs`. For signal delivery see
[`signal.md`](signal.md); for CoW mechanics see [`../memory.md`](../memory.md).

> **Stability: A (stable).** The Go forktest + rustc bring-up cohort
> (Mar–May 2026) is resolved and dormant. The recurring lesson: **a Linux
> process lifecycle has exactly one reaper** — `exit()`/`kill()` make zombies,
> **only** `wait4`/`waitid`/`waitpid` reap them, and CLONE_THREAD siblings are
> auto-reaped (never zombie).

## clone / fork / vfork

`sys_clone` (`src/syscall/proc.rs`) routes on the flags:

| Flags | Path | Behaviour |
|---|---|---|
| `CLONE_VFORK \| CLONE_VM` | `vfork_process` (`VFORK_FASTPATH_ENABLED`) | child shares parent page tables (`new_shared`), no CoW copy, no parent TLB flush; parent blocks on `VFORK_WAITERS` until child `execve`/`_exit` |
| `CLONE_VM \| CLONE_THREAD` | `clone_thread` | new thread, shared fd table + address space, same `tgid` |
| `SIGCHLD` (low byte 0x11) / bare fork | `fork_process` (`COW_FORK_ENABLED`) | full CoW fork, new `tgid`, deep-copied fd table (pipe refs bumped, EpollFd stripped) |
| anything else | `ENOSYS` | garbage-flag guard below |

**A fork's child starts on `child_stack` when one is given** (`akuma_syscalls_proc::clone::Kind::Fork { child_stack }`,
every kernel), on its copy of the parent's stack when it is 0, as on Linux. Firefox's sandboxed launch is
`clone(CLONE_NEW*|SIGCHLD, small stack)` whose child runs a callee there and `longjmp`s back; amd64 and the tokio
kernels dropped the stack, the child ran the parent's frames, and Firefox's fork server died on `MOZ_CRASH(failed to
fork)` ([`FIREFOX_FORKSERVER_CLONE_STACK.md`](../../../archive/FIREFOX_FORKSERVER_CLONE_STACK.md)).

**The process table holds every thread, so it is as large as the thread slots**
(`akuma_exec::process::table::MAX_PROCESSES` = `akuma_primitives::preempt::MAX_THREADS`: 512 on amd64, 256 elsewhere).
A full table is `EAGAIN` from `clone`/`fork` ("Process table full" in the log). Its arrays on a 32 KiB kernel stack stay
near 6 KiB at 512 (parallel arrays, `u32` tids), and the `collect_*` helpers reserve a `Vec` before the scan instead of
using one; keep it that way before raising the size again.

**Garbage-flag guard:** Go's `rawVforkSyscall` leaks register state into x0.
The guard rejects `flags >> 32 != 0` (catches `-38`/`-11`/`-22` leaked as
flags) with `ENOSYS` before any routing.

`fork_process` shares the **whole thread group's** address space (code+brk,
stack, the 2 MB interp window at `0x3000_0000`, every sibling's
`mmap_regions`, tgid-keyed lazy regions). **PROCESS_INFO_ADDR (`0x1000`) must
be re-mapped to the child's own frame after `cow_share_range`** — Go ARM64
binaries have `code_start = 0x1000`, so the parent's PTE is otherwise shared
in.

For the CoW share/demote/fault mechanics and invariants, see
[`../memory.md`](../memory.md) "CoW fork" — do not duplicate here.

### TID vs PID — the two id namespaces

A `CLONE_THREAD` child gets **two** unrelated ids, from two different counters:

| id | Where it comes from | What it indexes |
|---|---|---|
| **TID** (kernel thread slot) | `threading::spawn_user_thread_initializing` | every per-thread array: pending signals, signal masks, sigaltstacks, wakers, saved contexts |
| **PID** | `allocate_pid()`, stored as `Process::pid` | the process table, fd tables, CHILD_CHANNELS, `wait4` |

`Process::thread_id` maps PID → TID; `THREAD_PID_MAP` maps TID → PID.

**Everything userspace sees as a "tid" must be the TID.** Three syscalls
publish one, and all three must agree:

- `gettid()` → `threading::current_thread_id()`
- `clone(CLONE_PARENT_SETTID)` → the word written at `parent_tid`, **and**
  clone's return value (`clone_thread`)
- `set_tid_address()` → its return value (`sys_set_tid_address`)

They publish it through `akuma_exec::process::user_tid` (`current`, `of`), and
`tkill`/`tgkill` resolve one through `user_tid::slot`; the PI-futex owner word
holds the same value. That module is the only place the user tid is decided.
**With the `linux-tid` feature** (off by default; the yoga7 image has it) the
user tid is the thread's own `Process::pid` instead of its slot, so the main
thread has `gettid() == getpid()` as on Linux — winit refuses to start an event
loop otherwise, and SpiderMonkey picks a thread's stack bounds on the same test.
Note `current_pid()` is the thread's own pid and `read_current_pid()` its
**group's**: a user tid built from the latter makes every thread look like the
main one ([`../../../archive/SERVO_KIOSK_YOGA7.md`](../../../archive/SERVO_KIOSK_YOGA7.md)).
A new syscall that hands a tid out or takes one in goes through `user_tid` too.

### The three tid flags are not interchangeable

They differ in *which* pointer, *what value*, and *when* — and the "when" is
what bites:

| flag | pointer | value | when |
|---|---|---|---|
| `CLONE_PARENT_SETTID` (`0x0010_0000`) | `parent_tid` | child tid | at clone, in the parent |
| `CLONE_CHILD_SETTID` (`0x0100_0000`) | `child_tid` | child tid | when the child first runs, **in the child's context** — so a parent reading it right after `clone` returns sees the old value, on Linux too |
| `CLONE_CHILD_CLEARTID` (`0x0020_0000`) | `child_tid` | **zero** | at child **exit**, followed by a futex wake |

`CLEARTID` says nothing about clone time. Until 2026-08-06 `clone_thread`
wrote `child_tid` unconditionally, i.e. it treated `CLEARTID` as if it also
implied `CHILD_SETTID`. musl's `pthread_create` passes `CLEARTID` *without*
`CHILD_SETTID` and the pointer it passes is `&__thread_list_lock` — a global
mutex word — so every thread spawn stamped a live tid into musl's thread-list
lock, and `__tl_lock`'s `if (val == tid) { tl_lock_count++; return; }`
recursion fast path then handed the lock to the newborn child. It unlinked
itself from the thread list with no lock held and died writing to `0x8`. Full
diagnosis in
[`../../../archive/THREAD_SPAWN_SEGV_INVESTIGATION.md`](../../../archive/THREAD_SPAWN_SEGV_INVESTIGATION.md)
§2e; regression probe `userspace/probes/forktest/c_stress/tidflags.c`.

The general lesson, and the reason this sits in a stability-A doc: **writing an
output pointer the caller did not ask for is a memory-corruption bug**, not a
harmless extra. Userspace is entitled to keep something else in that word.

`tkill`/`tgkill` take that value straight to `pend_signal_for_thread` and
`thread_signal_mask_of`, which are slot-indexed. Publishing a PID instead
therefore aims every self-signal at whatever unrelated thread happens to sit
in that slot — `clone_thread` and `set_tid_address` both did, which is why
`abort()` never worked on a spawned thread (see
[`signal.md`](signal.md) "Default action for pended signals" and
`archive/SELFHOST_DEVBOX_SMOLTCP.md` "SIGABRT delivery").

`getpid()` is `read_current_pid()`, which resolves to the thread-group id, so
every thread in a group sees the same value, as on Linux (corrected 2026-12-14:
this paragraph said each thread saw its own `Process::pid`; measured on the
yoga7, a second Python thread's `getpid()` returned the main thread's pid).

## execve

**One `execve` for both Akuma kernels**: `akuma_syscalls_glue::execve::run`
over a per-kernel `ExecArch`. **True in-place image replacement** (preserves
PID + open fds; strips O_CLOEXEC fds); not spawn-as-exec.

- `read_request` (shared with Taoxichuan): path against `cwd`, argv/envp under
  an `akuma_syscalls_proc::exec::Budget` — `MAX_ARG_STRLEN` per string, argv
  *and* envp; NULL/empty argv becomes `[path]`.
  Akuma's `spawn` (301) reads its arguments through the same function on both
  kernels, and both make the child through glue's `spawn_request`
  (`akuma_exec::process::spawn_process_named`). amd64 passes
  `own_terminal = true`, so every 301 child gets its own `TerminalState`.
  **Init and amd64's `SPAWN_FLAG_CONSOLE` children use the same spawn**, with
  `Attach`: the child's I/O channel and `TerminalState` are the console's (and,
  for init, its pid is 1) instead of fresh ones. The spawn's own fresh channel
  stays the child's *exit* identity in both cases. `Attach` is applied before
  the child is published, so the child cannot write before it is attached, and
  everything init needs from the console (size, pump, keyboard) is set up
  before the spawn, not after it.
- `run` (shared): execute permission on the symlink-resolved path, the
  `ETXTBSY` pin, the `#!` hop, `ExecArch::{read, load}`, then — past the point
  of no return — `stop_siblings`, the `MAP_SHARED` write-back, and inside
  `with_target`: `install`, `set_text`, `execve::commit` (`/proc` exe/comm/
  cmdline, close-on-exec sweep, caught handlers to `SIG_DFL`),
  `vfork_complete`, `enter`. Everything before `stop_siblings` returns an errno
  with the caller's image untouched.
- `ExecArch` is what differs. AArch64 (`NativeExec`, glue `proc.rs`): reads a
  small binary whole (BKL-dropped window) and loads it from memory, loads a
  large one from its path (`FsError::Internal` → `load_exec_path`,
  demand-paged), kills siblings with `Process::kill_exec_siblings`, installs on
  the caller's own process under `with_own_process_exclusive`, and `enter`
  `eret`s. amd64 (`Amd64Exec`, `crates/akuma-kernel-amd64/src/usermode.rs`): reads the head,
  maps every segment as it loads, `thread::drain`s siblings, installs on the
  thread-group leader, and `enter` arms `exec_pending` and returns 0.
- **`enter` may not return (AArch64)**, so nothing in `run`'s frames owns heap
  when it is called: the shebang hop and the install closure drop every buffer
  first ([`../thread-lifecycle.md`](../thread-lifecycle.md) §4 rule 1).

**Argument size on Taoxichuan.** The initial stack's argv/envp/auxv block is
sized by what it holds (`akuma_ring3_amd64::stack_block_len`); there is no fixed
block and no string-address table. The exec caps (`child.rs`) bound kernel work
only: 32768 argv and 8192 envp entries, 128 KiB per string (Linux's
`MAX_ARG_STRLEN`), 1 MiB in all; beyond them `E2BIG`. A cap derived from a fixed
table is how a 570-argument `rustc` line failed
([`TAOXICHUAN_EXEC_ARGV_LIMIT.md`](../../../archive/TAOXICHUAN_EXEC_ARGV_LIMIT.md)).

### `#!` scripts

Both `execve` **and** `spawn` resolve them, through one shared parser
(`akuma_exec::process::{parse_shebang, shebang_hop}`): `execve::run`
(`crates/akuma-syscalls-glue/src/execve.rs`) for the exec path, `resolve_shebang_chain`
(`crates/akuma-exec/src/process/spawn.rs`) for the SPAWN abi, and
Taoxichuan's `exec_real_task` (`crates/akuma-tokio-kernel-amd64/src/child.rs`),
which had no `#!` support until 2026-11-03
([`TAOXICHUAN_EXEC_SHEBANG.md`](../../../archive/TAOXICHUAN_EXEC_SHEBANG.md)). A
new exec path calls the same pair; it does not grow its own. Up to 4 hops,
matching Linux's `BINPRM_MAX_RECURSION`; at most one argument after the
interpreter, **not** split on whitespace (`#!/usr/bin/env -S a b` passes
`-S a b` as one argv entry).

Two rules that are easy to get wrong and were both wrong here until 2026-08-16:

- **`argv[0]` is the interpreter as *written* in the `#!` line, never its
  symlink-resolved target.** The resolved path is for loading the image only.
  The exec path used to shadow one with the other, which is fatal rather than
  cosmetic on a busybox system: busybox dispatches entirely on `argv[0]`, so
  `#!/bin/sh` ran `/bin/busybox` with `argv[0]="/bin/busybox"` and busybox never
  knew it was meant to be a shell.
- **Spawn resolves the chain inside the namespace override**, because a
  container's `/bin/sh` exists only in its own mount table; reading the shebang
  from box 0's view finds the wrong interpreter or none. `spawn` had no shebang
  support at all before, so nothing on the SPAWN abi — herd's services, all of
  `box run` — could start a script, and every official OCI image's Entrypoint
  is one.

Tests: `shebang_tests` (host, in `spawn.rs`) for parsing and argv construction;
`spawn_resolves_a_shebang_script` (boot suite) against the real VFS.

## Credentials

There are none. Every process is root and there is no per-process identity to
change:

| Syscall | nr | Behaviour |
|---|---|---|
| `getuid` / `geteuid` / `getgid` / `getegid` | 174-177 | always `0` |
| `getresuid` / `getresgid` | 148 / 150 | write `0` to all three ids; `NULL` pointer → `EFAULT` |
| `getgroups` | 158 | `0` groups; negative size → `EINVAL` |
| `capget` | 90 | full-root set, with real version negotiation |
| `capset`, `setuid`, `setgid`, `setresuid`, `setresgid`, `setgroups` | 91, 146, 144, 147, 149, 159 | accepting no-ops |

**Read the setters' success as "not implemented", not "it worked."** A caller
that asks to become an unprivileged user stays root, silently. That is the same
fiction `getuid` already tells; making them fail instead would not add safety,
only break callers. The real cost is documented under
[`../containers.md`](../containers.md) "Not implemented": a privilege-dropping
entrypoint that re-execs itself loops forever, because the child sees uid 0
again.

`capget` is the one with real logic, and it matters: Linux answers an unknown
`hdr.version` by writing back the version it *does* support and returning
`EINVAL` — a negotiation, which libcap-ng performs by calling `capget` with
version 0 to learn the layout. The old stub returned success for any input,
so every later call used a layout the kernel never agreed to. Whether the
unknown-version call *fails* depends on `data`, as in Linux's `sys_capget`:
with a NULL `data` it is the pure "which version?" probe and answers 0 (the
version still written back); with a `data` pointer it is `EINVAL`. Until
2026-10-08 both forms answered `EINVAL`; `capprobe.c` measured the NULL form
on Linux. Note that libcap-ng reads the *capabilities themselves* from
`/proc/self/status`, not from this syscall — see [`../vfs.md`](../vfs.md)
"procfs". The set a program *drops* with `capset` is not what it reads back:
`capget` reports root's full set regardless, which is the pinned divergence
Chromium's zygote child (`capset` to nothing, then no `capget`) never
notices.

### `PR_SET_PDEATHSIG` is delivered at the parent's process exit

`prctl(PR_SET_PDEATHSIG, sig)` stores `sig` (0..=64, else `EINVAL`) in `Process::pdeathsig`; `PR_GET_PDEATHSIG` writes
it back. A `fork` child starts at 0 and `execve` keeps it. `akuma_exec::process::reparent_children_to`, the one place
both kernels move an exiting process's children to init, pends it to each moved child like `kill(2)`, after the move
(a handler's `getppid` reads 1). It fires when the parent **process** exits, not when the creating thread does: glue
reparents a whole thread group at `exit_group`. `bwrap --die-with-parent` depends on it
([`PDEATHSIG_IGNORED.md`](../../../archive/PDEATHSIG_IGNORED.md)).

### The capability *number* is bounded, even though the capability *set* is full

`prctl(PR_CAPBSET_READ, cap)` answers 1 for every capability that exists and
`EINVAL` above `CAP_LAST_CAP` (40 — the same bound as the `000001ffffffffff` set
`capget` and `/proc/<pid>/status` report). `prctl(PR_CAP_AMBIENT,
PR_CAP_AMBIENT_IS_SET, cap)` follows the same range rule.

**That rejection is load-bearing, and it is the non-obvious half.** With
`/proc/sys/kernel/cap_last_cap` unreadable — it does not exist on this kernel —
util-linux's `cap_last_cap()` falls back to probing `PR_CAPBSET_READ`. A
kernel that answers every integer makes it conclude `CAP_LAST_CAP` is
`INT_MAX`, and `setpriv --dump` then walks ~2.1 billion capability indices per
set at roughly 0.4 us each: ~13 minutes per set, which presents as a hang, not
as a slow command.

What that hung was `redis:alpine`'s entrypoint, whose privilege-drop gate is
`has_cap() { setpriv -d | grep -q 'Capability bounding set:.*\bsetuid\b'; }` —
so `box run redis:alpine` parked before it ever reached the credential wall
below. Fixed 2026-08-20; boot-suite check `test_prctl_capbset_is_bounded`
(`crates/akuma-kernel-tests-aarch64/src/process_tests.rs`). The general shape: **an accepting no-op is only safe
for a setter. For a query that a caller uses to discover a bound, "yes" to
everything is an infinite loop.**

## SPAWN_EXT and the size-negotiated options struct

`SPAWN_EXT` (315) takes `(path, options_ptr, options_len)`. `options_len` is the
caller's `sizeof(SpawnOptions)`; **0 means the original 72-byte layout**, which
is what every binary built before the argument was used passes.

This matters because `/bin/box` and `/bin/herd` are separate build artifacts
from the kernel and live on the same disk image, so a userspace binary older
than the kernel is routine rather than exotic. Reading the current struct size
out of a caller that wrote fewer bytes hands the kernel whatever followed the
caller's struct on its stack — and since the newest field is `env_ptr`, the
kernel would then walk that as a `char *envp[]`.

Two rules follow, and neither is optional:

- **Append, never insert.** `env_ptr`/`env_len` sit after `box_id`, so every
  earlier offset is untouched. Both sides assert the offsets — the kernel with a
  `const _` block beside its own copy, userspace with
  `sys::tests::matches_the_kernels_abi` — so a reordering fails a build rather
  than landing `box_id` where the kernel reads `stdin_len`.
- **Every new field's zero value must mean "unset".** The struct is zeroed and
  filled only as far as the caller wrote, so an old caller's missing fields read
  as 0. `env_ptr == 0` therefore means "use the kernel's default environment",
  which is exactly what such a caller expects.

`options_len` below 72 is `EINVAL`; above the kernel's own size it is clamped, so
a *newer* userspace against an older kernel loses the fields that kernel does not
know rather than corrupting the ones it does.

## exit / exit_group

`sys_exit` (93) / `sys_exit_group` (94) (`src/syscall/proc.rs`):

1. `proc.fds.close_all()` **before** terminating the thread (else
   `SharedFdTable::drop` runs in scheduler context and deadlocks).
2. Mark `proc.exited = true`, set exit code.
3. `notify_child_channel_exited(pid, code)` (+ the tgid leader's channel if
   `tgid != pid`, so `wait4(tgid)` unblocks regardless of which thread exited).
4. **Do NOT `unregister_process`** — the process stays as a zombie for
   `wait4` to reap (Linux lifecycle).
5. Terminate the calling thread (`mark_thread_terminated` + yield loop).

`return_to_kernel` (crash path) does **not** group-kill on goroutine crashes
(`exit_code < 0 && tgid != pid`) — a goroutine crash only affects that one
goroutine; the leader and siblings keep running. Group-kill from a crash was
removed because it raced the leader still running on its page tables.

## wait4 / waitid / waitpid

**Blocking, poller-based** — never `yield_now()` busy-spin (the busy-spin
version starved the 32-slot thread pool under Go's 50-worker goroutine pools).

- `pid > 0` / `P_PID` / `P_PIDFD`: register the waiter as a poller on the
  specific child's `ChildChannel` **before** the `has_exited` double-check
  (closes the missed-wakeup race), then `schedule_blocking(u64::MAX)`.
- `pid == -1` / `P_ALL`: `add_poller_to_all_children(current_pid)` — any
  child's `set_exited()` wakes the parent immediately (no 10 ms poll).
- `EINTR` on `is_current_interrupted()`.

Akuma's own `waitpid` (303) is **non-blocking** (sshd's bridge and herd poll
it) and answers only the caller's own children: `ECHILD` unless
`is_child_of_group(pid, caller tgid)`, the check `wait4`/`waitid` use. A
caller with no process is tgid 0, the spawner `spawn_request` records for a
kernel-started child. It is `wait4(pid, status, WNOHANG)`, with `0` and
`-1` meaning any child, on both kernels; amd64 adds only `after_reap` (its
`SPAWN`-row sweep and a reclaim drain), as it does after `wait4`/`waitid`.

`wait4`/`waitid`/`waitpid` **reap** the zombie through one helper,
`reap_exited`: status first (a failed copy is `EFAULT` and leaves the child
reapable), then `clear_lazy_regions(pid) + unregister_process(pid) +
reap_child_channel(pid)` (the only paths that remove a zombie from the
table). "Exited" is the child channel's `has_exited()`, which both kernels
set after the child's descriptors are closed
([`AKUMA_MULTIARCH_ATTEMPT_0.md`](../../../archive/AKUMA_MULTIARCH_ATTEMPT_0.md), "One waitpid"). Linux wait-status encoding (`encode_wait_status`): normal exit
`(code & 0xFF) << 8`; signal death `(-code) & 0x7F`.

## kill / tkill

`signal::sys_kill` (glue; Linux 129, Akuma 302, x86_64 62), one copy for every kernel:

- **Every signal, SIGKILL included, is pended** with `pend_signal_to_group` on
  each thread of the target group, and each thread takes it at its own return
  to user mode. SIGKILL/SIGSTOP bypass the signal mask in `take_pending_signal`.
  There is no hard kill from the caller's core
  ([`signal.md`](signal.md) "`kill`, `tkill` and `tgkill`: one copy, and SIGKILL is a pend").
- `pend_signal_to_group` **sets every `interrupt_thread` flag first, then
  pends**; the reverse order races (wake before flag → thread re-blocks).
- Groups (`0`, `-pgid`, `-1`) walk the table once into a fixed array, leaders
  only, then filter by `check_signal_pid` outside the IRQ-off callback.

## reboot

`sys_reboot` (`REBOOT` 142, `src/syscall/reboot.rs`) — **`sc-reboot`**, in
`default` since 2026-08-25 (the rump devbox re-adds it explicitly — see
[`../config-flags.md`](../config-flags.md)). Gated to box 0:
`caller_may_reboot` returns `EPERM` for any caller with `box_id != 0`, checked
before the magic/cmd decode — a PSCI reset/off takes every box down with it,
the same reasoning `mount`/`umount` already apply (`caller_may_mount`,
`src/syscall/container.rs`). Past that gate, ABI decode (magic1/magic2/cmd →
`Action`) is pure and host-tested in `crates/akuma-boot`, not here — this
function has no decision logic of its own beyond the box check, just `args[]`
unpacking and a dispatch:

| `Action` | Effect |
|---|---|
| `Restart` (`CMD_RESTART`/`CMD_RESTART2`) | `smp_shared::system_reset()` — PSCI `SYSTEM_RESET`, diverges (`-> !`) |
| `PowerOff` (`CMD_POWER_OFF`) | `smp_shared::system_off()` — PSCI `SYSTEM_OFF`, diverges |
| `Noop` (`CMD_HALT`/`CMD_CAD_ON`/`CMD_CAD_OFF`) | Returns `0` — no ACPI/watchdog/CAD state exists to act on |
| bad magic, or an unrecognized `cmd` with good magics | `EINVAL` |
| caller's `box_id != 0` | `EPERM` |

Both PSCI calls reuse `smp_shared`'s existing `psci_call` helper and `USE_HVC`
conduit state — the same ones `bringup_secondaries`'s `CPU_ON` already uses —
so there remains exactly one PSCI call site in the kernel. `SYSTEM_RESET` is a
real hardware reset: QEMU tears every core and device back to the same clean
state the very first boot starts from, so this needs none of a self-hosted
kexec's SMP park/quiesce or cache/MMU teardown machinery (that design was
considered and rejected). Full writeup, including why `-kernel` needs pairing
with `KERNEL_DROPOFF`/`-action reboot=shutdown` to actually pick up a rebuilt
kernel: [`../../../archive/AKUMA_BOOT_EXTRACTION.md`](../../../archive/AKUMA_BOOT_EXTRACTION.md).

## Background

- `archive/ON_DEMAND_ELF_LOADER.md`, `archive/PROPER_EXECVE_PLAN.md`.
- `archive/GO_FORK_EXEC_FIXES.md` — the full Go forktest lifecycle (37 bugs).
- `archive/FORK_MMAP_AND_WAIT_STATUS_FIX.md` — mmap copy on fork +
  wait-status encoding.
- `archive/COW_OPTIMIZATIONS.md` — vfork fast path + frame-teardown O(n²) fix.
- `archive/SIGNAL_DELIVERY.md` — wait/signal interaction, tgid sibling wake.
- `archive/REDIS_END_TO_END.md` §3-§4 — where the `#!` and credential gaps
  above were found, and why two plausible fixes for the capability failure
  each changed nothing.
- `archive/AKUMA_BOOT_EXTRACTION.md` — `reboot`'s design, why kexec was
  rejected, and the `KERNEL_DROPOFF` self-host iteration loop it exists for.
