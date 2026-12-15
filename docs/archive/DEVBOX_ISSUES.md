# Devbox-smoltcp issues log

Running log of issues found while dogfooding the devbox-smoltcp image
(`overlays/devbox/`). One entry per issue; each stands alone.

## Re-test sweep 2026-08-16 — read this before trusting a per-issue Status line

All rows measured the same day on `devbox.img`, `MEMORY=8192 SMP=4`,
`devbox-smoltcp`. **Four of the per-issue Status lines below are now wrong**;
they are left in place (this is an archive log) and corrected here.

| # | Status line says | Measured 2026-08-16 | |
|---|---|---|---|
| 1 | Did not reproduce (08-11) | **not re-tested** — avoided entirely; `devbox.img` ships `/root/akuma` pre-cloned, so nothing needs an in-guest clone | |
| 2 | FIXED | **not re-tested** — reproducing it means wedging the VM | |
| 3 | **FIXED 2026-08-11** | **STILL BROKEN** — see below. ⚠️ | ✗ |
| 4 | OPEN | **confirmed OPEN** — `cat /proc/cores` → `read error: No such file or directory`, while `cores` *is* listed in `/proc` | |
| 5 | FIXED | **confirmed FIXED** — 11/11 applets present (`wc head ps tail sort uniq grep sed awk du df`) | |
| 6 | OPEN | **not re-tested** — needs an interactive `^C` | |
| 7 | OPEN | **premise retired** — `/bin/bash` (GNU bash 5.3.9, a real 866 KB ELF) is installed. Re-test whether the original failure was bash syntax or Issue 8's shebang bug | ✗ |
| 8 | OPEN, "busybox's own trigger" | **ROOT-CAUSED, and misattributed** — a kernel `execve` `argv[0]` bug; the busybox trigger runs clean. See the entry | ✗ |
| 9 | OPEN (no IPv6, cargo can't reach crates.io) | **RESOLVED for cargo** — `cargo search` and `cargo fetch` both work in-guest; a full dep set (14.2 MB) downloaded. Whether IPv6 itself exists was not tested — cargo simply no longer needs it | ✗ |
| 10 | FIXED | **not re-tested** — rump image, different build | |
| 11 | OPEN (three lines every `SMP>1` boot) | **confirmed OPEN, unchanged** — exactly 3 lines at SMP=4 | |
| 12 | OPEN (stdin hangs at 1 MiB) | **confirmed OPEN** — 4 MiB over ssh stdin → `rc=255`, no output. The image-staleness fix in that entry has not been applied to this `devbox.img` | |
| 13 | OPEN (`pwritev2` ENOSYS spam under build load) | **not observed** — a full `-j4` kernel build logged **0** × `nr=287` (only `nr=71` ×6). Either the spam is gone or this workload does not provoke it | ✗ |

### ⚠️ Issue 3 is not fixed — cross-core console interleaving still tears lines

Its Status line reads "FIXED (shipped, default-on in `release`), 2026-08-11".
Measured 2026-08-16 on a `devbox-smoltcp` boot at SMP=4, `[herd] Started sshd
(pid= 2)` came out of the console **split across two lines**, with the prefix
separated from its tail:

```
[herd] Starting service: sshd
sshd (pid= 2)
```

This is not cosmetic. Any harness that waits on a console string can miss a
perfectly healthy boot: it cost a 12-minute self-host trial that scored
`BOOT_FAIL` against a VM where herd was PID 1, sshd was PID 2 accepting at 640
syscalls/s, and a session handler had already forked at PID 3. The repo's own
gate had the same latent false-negative — `scripts/verify_trim.py`'s
`wait_for_marker` matched only `Started sshd|sshd started`, now widened to accept
the surviving tail `sshd (pid=`.

**Rule for anyone writing a harness: never assume a console string arrives
contiguously at `SMP>1`. Gate on an ssh round-trip, which no other core's printf
can tear.** Written up in
[`../runbooks/verify-trim-fat-change.md`](../runbooks/verify-trim-fat-change.md)
§ "Before calling anything a regression" item 4.

Whether the 08-11 fix regressed or only ever narrowed the window is not
established here — this sweep observed the symptom, it did not re-audit the lock.

## Issue 1: `git clone` over HTTPS deadlocks — pipe fills, nobody drains it

**Status: Did not reproduce, 2026-08-11 — likely superseded.** Revisited
2026-08-11 to verify a shallow clone of Akuma's own repo over HTTPS with real
git on `devbox-smoltcp`. The exact symptom described below (permanent hang,
zero CPU, missing sideband thread) never reproduced across dozens of clone
attempts. Two different, real bugs did — both in the kernel's `ITIMER_REAL`
implementation, unrelated to the sideband-thread theory below — root-caused,
fixed, tested, and verified (15/15 then 10/10 clean clones):
[`GIT_CLONE_STALE_ITIMER_SIGALRM.md`](GIT_CLONE_STALE_ITIMER_SIGALRM.md).
Leaving the original write-up below for the historical record; it's very
likely this was already superseded by whatever fixed Issues 12–14 in
`GIT_MISSING_SYSCALLS.md`, not by the itimer fixes.

Found 2026-08-10 running `git clone
https://github.com/madebyaris/native-cli-ai.git` inside a devbox-smoltcp VM
(real `apk`-installed git 2.54.0, not `scratch`).

### Symptom

`git clone` hangs forever with zero progress output and zero CPU usage. No
error, no timeout — it just never returns.

### Diagnosis

No gdbstub was attached to this VM (booted without `-s -S`), so this was
diagnosed entirely from the kernel's always-on deadlock diagnostics
(`DEADLOCK_THREAD_DUMP_ENABLED`, `[THR-DUMP]`/`[PIPE-DUMP]`/`[PSTATS]`,
`src/config.rs:221`) plus `/proc` inspection over SSH — no gdb needed.

Process tree:

```
pid 29  /usr/bin/git                         "git clone <url>"
  └─ pid 30  /usr/bin/git                    "git remote-https origin <url>"
       └─ pid 31  /usr/libexec/git-core/git-remote-http  "origin <url>"
```

`[PIPE-DUMP]` showed one pipe completely full:

```
pipe=13 bytes=65536 readers=1 writers=2 pollers=1
  poller tid=13
```

`[THR-DUMP]` showed all three processes parked, none of them reading it:

```
tid=13 pid=31  sc=64  tsc=64   a0=0x1  a1=0x30c910ac   # write(fd=1, ...) — blocked, pipe full
tid=12 pid=30  sc=260 tsc=260  a0=0x1f a1=0x203ffffb24  # wait4(pid=31, ...) — not reading
tid=11 pid=29  sc=93  tsc=260  a0=0x1e a1=0x0           # tsc (authoritative) = wait4(pid=30, ...) — not reading
```

(`sc` is the process-level `current_syscall`, which the code itself documents
as capable of going stale across thread-slot reuse — `crates/akuma-exec/src/threading/mod.rs:944-951`.
`tsc` is the exact per-thread value and is authoritative; pid 29's `sc=93`
disagreeing with its own `tsc=260` is exactly that known staleness, not a
second syscall in flight.)

Two `[THR-DUMP]`/`[PSTATS]` snapshots 30 seconds apart showed **byte-for-byte
identical** syscall counts for all three PIDs (`pid 31`: `write=921`,
`pselect6=56`, `recvfrom=447`, `connect=3`, ... unchanged) — this is a
permanent deadlock, not a slow network.

`/proc/29/fd` confirmed pid 29 holds the *read* end of the stuck pipe at fd 5
(`pipe:[13]`) — it is the intended reader. `/proc/30/fd` showed pid 30 *also*
still has the pipe's write end open at fd 1, alongside pid 31's own copy
(explaining `[PIPE-DUMP]`'s `writers=2`) — a dangling fd pid 30 never closed
after spawning pid 31, though this is secondary to the actual deadlock, not
its cause.

### Root cause (best evidence, not fully nailed down)

`docs/archive/GIT_MISSING_SYSCALLS.md` (Issues 12-14) already documents this
exact shape of problem from an earlier round: git's fetch-pack process is
supposed to run a second, `pthread_create`/`CLONE_THREAD`-spawned "sideband
demux" thread (via `start_async`) that continuously drains the remote
helper's output pipe *while the main thread blocks in `wait4()`* on the
subprocess tree. That's the only way both halves — draining the pipe and
reaping children — happen concurrently in one process.

`/proc/29/status` and `/proc/30/status` both report **`Threads: 1`**. That
demux thread does not exist right now. Either it was never spawned for this
particular negotiation path, or it was spawned and exited/died silently —
this VM had no gdbstub and there's no retroactive syscall-history trace, so
telling those two apart needs a fresh repro with `GDB=1` or temporary
`clone()`/`pthread_create` logging around this code path.

### Reproducing

```bash
scripts/build_devbox_smoltcp.sh
overlays/devbox/run-smoltcp.sh
ssh -o StrictHostKeyChecking=no -p 2222 root@localhost \
    'git clone https://github.com/madebyaris/native-cli-ai.git'
```

Any sufficiently large/slow HTTPS clone should reproduce it — the pipe only
backs up once the remote helper has more buffered output than the (missing)
demux thread would have drained.

### While debugging, unrelated finding: `devbox.img` had broken core symlinks

The `devbox.img` in use when this was found had `ps`, `head`, `tail`, and
other busybox applets returning `not found` despite `/bin/busybox` itself
working — stale/broken symlinks. Root cause not investigated (the fix was
just to rebuild the image via `overlays/devbox/bootstrap.sh`, which recreates
`/bin`'s busybox applet symlinks from scratch — see step 4 of that script).
Worth a closer look if a future devbox.img shows the same symptom, since a
rebuild papering over it once doesn't rule out a `populate_disk.sh` or
`bootstrap.sh` step that produces it non-deterministically.

## Issue 2: Interactive TUI session wedges the whole VM — BKL stuck, core-pinned

**Status: FIXED 2026-08-11.** Root-caused and fixed in the "fix terminal
locks" pass: `sys_poll_input_event`/`sys_read`'s Stdin arm took
`term_state_lock` with preemption disabled but IRQs enabled, and the post-wake
re-acquire could sit in that state long enough under SMP contention for the
watchdog to declare the VM stuck — unbounded regardless of who the holder was.
Deep-dive, the fix, and its verification:
[`TERM_POLL_INPUT_PREEMPTION_FIX.md`](TERM_POLL_INPUT_PREEMPTION_FIX.md)
(§9-§11). One piece is incomplete: the dedicated kernel regression test has
its own bug and is currently disabled (§11) — worth picking up separately.

Found 2026-08-10, same devbox-smoltcp VM as Issue 1, later the same session —
while `meow` was running interactively in TUI mode (idle-polling for keyboard
input, no command in flight). No gdbstub attached this time either.

### Symptom

The VM stops responding entirely — SSH connections hang and time out, the
running interactive `meow` session stops updating. `qemu-system-aarch64`
pegs at ~199% CPU (both `SMP=2` cores spinning). No panic, no crash — the
kernel's own log just keeps printing, forever, with zero forward progress.

### Diagnosis

```
[BKL] stuck: owner=2 waiter=1 tag=511 (aff0+1)
[WATCHDOG] Preemption disabled for 1113ms at step 6 tid=11
[WATCHDOG] disabled at src/syscall/term.rs:432
...
[WATCHDOG] Thread 11 preemption disabled 94132ms (critical)
```

`owner=`/`waiter=` in `[BKL] stuck` are **core IDs**, not PIDs or TIDs —
confirmed against the print site (`crates/akuma-exec/src/sync.rs:845`) and
`KernelLock::held_by` (`sync.rs:819`, `owner == core_id + 1`, matching the
`(aff0+1)` in the log line). So `owner=2 waiter=1` reads as: **core 1 holds
the Big Kernel Lock, core 0 is stuck spinning for it.** (`tag=511` is always
meaningless unless the profiler is on — read `owner=` instead, per
`log_kernel_lock_stuck`'s own comment at `sync.rs:833-835` and the ticket/barge
history in [`BKL_PHASE7_AUDIT.md`](BKL_PHASE7_AUDIT.md).)

The watchdog names the stuck thread precisely: `tid=11`, which the
surrounding `[THR-DUMP]`/`[PSTATS]` identify as `pid=15` = `/bin/meow` (the
interactive TUI session itself), `last_core=0` — consistent with `waiter=1`
(core 0). It's stuck inside the kernel's blocking-stdin-read-with-timeout
loop, `src/syscall/term.rs:405-437` — specifically line 432:

```rust
akuma_exec::threading::disable_preemption();
let term_state = term_state_lock.lock();   // <-- watchdog fires here
term_state.input_waker.lock().take();
akuma_exec::threading::enable_preemption();
```

Preemption is disabled, then it tries to acquire `term_state_lock` — and the
watchdog counter climbs past 94 seconds with no progress. That's the shape of
a self-inflicted stall: a thread spinning for a lock *with preemption off* on
one core, while whatever holds the lock (or the BKL blocking this thread's
own forward progress) is on the other core and never gets to run long enough
to release it — each side effectively starves the other.

**Who's actually on core 1 holding the BKL is not proven**, only
circumstantial: the `[THR-DUMP]` snapshot taken just before the stall storm
began shows `tid=9` / `pid=2,tgid=2` (`/bin/sshd`) as the only real
(non-idle, non-watched) process attributed to `last_core=1`, and its
`[PSTATS]` line shows nearly all of its runtime (`477378ms` of `479090ms`
`in_kernel`) spent in `nanosleep` — i.e. a poll loop. That matches
`userspace/sshd/docs/OPTIONAL_PARALLELISM.md`'s description of `sshd` as a
**single-process, single-threaded, cooperative-scheduling** server that polls
across sessions rather than blocking per-session — exactly the kind of
architecture where a long-held lock inside one poll iteration has no sibling
thread to hand off to. That doc is about a *different* problem (core
utilization / fault isolation across SSH sessions, not this wedge), but the
underlying property it documents — sshd never yields to a peer thread because
it doesn't have one — is the same shape of constraint that would make "core 1
is busy and never lets go" plausible without being certain sshd itself is the
`term_state_lock`/BKL holder in this specific stall.

> **That circumstantial link no longer holds as stated (2026-08-10).** `sshd`
> is now process-per-session by default
> (`userspace/sshd/docs/PROCESS_PER_SESSION.md`): sessions are separate
> processes on the real scheduler, so "sshd has no sibling to hand off to" is
> false on any current build. This does **not** mean the issue is fixed — it
> means the reasoning above cannot be used to explain a fresh occurrence, and a
> repro on a current image would be evidence the wedge was never about sshd's
> architecture. Worth re-running before spending time here: the `[PSTATS]`
> `nanosleep`-dominated poll loop that pointed at sshd will now be spread
> across one listener process plus N session processes, so the attribution
> looks different even if the underlying stall is identical. A single point-in-time
snapshot can't prove who held the lock for the whole 94-second window; that
would need the watchdog (or a fresh repro) to also capture the *owner* core's
thread identity at the moment it entered the critical section, not just the
waiter's.

### Not caused by this session's meow/kernel changes

Nothing touched in this session modified `src/syscall/term.rs`,
`crates/akuma-exec/src/sync.rs`, or `/bin/sshd` — every kernel-adjacent file
here was read-only. All source changes this session were confined to
`userspace/meow/src` (tool-call parsing, allocation cleanup, one UI color).
This is a pre-existing kernel bug, first observed under ordinary interactive
use, not a regression from anything fixed alongside it.

### Reproducing

Not yet reliably reproducible on demand — this surfaced during ordinary idle
TUI polling, not a specific command. Best current lead: run `meow` (no `-c`,
i.e. interactive TUI) for an extended idle period on a devbox-smoltcp VM
while `sshd` is otherwise busy (e.g. other SSH sessions cycling), and watch
`[BKL] stuck`/`[WATCHDOG]` output in the kernel log for `disabled at
src/syscall/term.rs:432`.

### Next step, if picked up

Attach gdbstub (`GDB=1`) on a fresh boot and reproduce interactively, or add
temporary logging around `term_state_lock`'s acquire/release to capture which
core (and which thread) actually holds it during a stuck window — the
`[THR-DUMP]` snapshot cadence (every ~30s heartbeat) is too coarse to catch
the moment of entry into the critical section.

## Issue 3: UART console output can interleave across cores — no cross-core lock

**Status: FIXED (shipped, default-on in `release`), 2026-08-11.** Fixed in the
"fix console serialization issue" pass: `console::emit` now takes a
`Spinlock<()>` + owner-core-ID reentrancy guard around the UART write loop
when `kernel_console_lock` is set, closing the cross-core interleave window.
Default ON for the `release` profile (anything with `OPT_LEVEL != "z"`); the
`size`/`extreme-size` profiles are single-core targets where the lock is pure
overhead, so it stays off there unless `CONSOLE_LOCK=1` forces it on. Verified
under `SMP=4` + `cargo build -j4` self-host load. Deep-dive and verification:
[`UART_SMP_INTERLEAVE_FIX.md`](UART_SMP_INTERLEAVE_FIX.md).

Noticed 2026-08-10 while reading `src/console.rs` during the multikernel
removal pass (docs/archive/TRIM_FAT_MULTIKERNEL.md), not from a specific
repro — this was a code-reading finding, not confirmed against a live
garbled-log capture until the fix's own verification pass.

### The race

`console::emit` (the single chokepoint every `print`/`safe_print!`/`tprint!`
call funnels through) does:

```rust
fn emit(bytes: &[u8]) {
    crate::irq::with_irqs_disabled(|| {
        for &b in bytes {
            UART.write(b);
        }
    });
}
```

`with_irqs_disabled` only masks IRQs on the **current core** — it is not a
lock. Under `smp-shared` (real multi-core, the default since 2026-08-10), two
threads on two different cores can both be inside `emit()`'s loop at the same
time, each writing to the same PL011 data register
(`akuma_exec::mmu::DEV_UART_VA`) with nothing serializing the two byte
streams. The result would be byte-level interleaving of otherwise-unrelated
log lines from different cores — exactly the kind of garbled console output
that's easy to misattribute to something else (a formatting bug, a corrupted
string) rather than a genuine missing cross-core lock.

### Why this wasn't caught earlier

Single-core builds (and the old multikernel build, which routed secondary
output through a per-core ring drained serially by the BSP — see the removed
`smp::console_emit`/`console::print_bytes`, docs/archive/TRIM_FAT_MULTIKERNEL.md)
never had two cores hitting the same `UART.write` concurrently. `smp-shared`
becoming the default is what opened this window.

### Next step, if picked up

Wrap the loop body in `emit()` with a small spinlock (cheap: console output
is not a hot path) so the whole per-call byte sequence is atomic across
cores, not just IRQ-safe on one. Confirm with a `SMP=4` boot under concurrent
load (e.g. the fork-hammer / BitTorrent-swarm regimens already used for other
SMP races) and grep the log for any line that doesn't parse as one coherent
message.

## Issue 4: `/proc/cores` is unreadable — `read_at` never forwards it to `read_file`

**Status: FIXED 2026-08-20.** The one-line whitelist addition below was made
(`src/vfs/proc.rs`), with a boot-suite regression that drives `openat` + `read`
rather than `read_file` — testing the renderer directly is what let this hide.
`read_file` recognizes exactly `boxes`, `cores`, `net/tcp`, `net/udp` and
`sysvipc/msg`, and `read_at`'s list now covers all five, so the audit the
"Next step" section below asks for is done for the current set.

**Status (original): OPEN.** Found 2026-08-10 while boot-verifying the multikernel removal
(docs/archive/TRIM_FAT_MULTIKERNEL.md) against an isolated devbox-smoltcp copy.
Pre-existing — confirmed via `git show HEAD:src/vfs/proc.rs` that the bug
predates this session's changes; not a regression from the removal.

### Symptom

```
$ cat /proc/cores
cat: read error: No such file or directory
```

`/proc/boxes` and `/proc/net/*` read fine on the same image; only `/proc/cores`
fails.

### Root cause

`ProcFilesystem::read_at` (`src/vfs/proc.rs`) hardcodes which virtual paths get
forwarded to `read_file` (the function that actually knows how to render
`cores`, `boxes`, `net/tcp`, etc.):

```rust
if path == "boxes" || path.starts_with("net/") || path == "sysvipc/msg" {
    let data = self.read_file(path)?;
    ...
}
```

`"cores"` was never in that list, so a `read()` on the fd falls through to the
rest of `read_at` and ultimately `Err(FsError::NotFound)` — even though
`read_file` has a working `if path == "cores"` branch, and `metadata`/
`list_dir` both know the file exists (`src/vfs/proc.rs:250,694,771`). `open()`
+ `stat()` succeed; only the actual `read()` 404s, matching busybox's "read
error" (as opposed to "can't open") phrasing.

### Next step, if picked up

One-line fix: add `|| path == "cores"` to the `read_at` whitelist above.

More broadly: this is a class of bug — a virtual path known to `read_file`/
`metadata`/`list_dir` but missing from `read_at`'s separate whitelist — that
could recur any time a new `/proc/*` virtual file is added without updating
all four spots in lockstep. Worth a dedicated audit later: enumerate every
path `read_file` (and `metadata`) recognizes and confirm each one is also
reachable through `read_at`, rather than relying on catching each gap by hand
like this one.

## Issue 5: devbox images ship with missing busybox applet symlinks (`wc`, `head`, `ps`, …)

**Status: FIXED.** Both image-build paths now lay down a correct,
relative-target applet symlink set:

- `scripts/populate_disk.sh:252-284` — the essential-symlinks block runs by
  default (whenever `OVERLAY_DIR` is empty) and installs the **full** applet
  set, not just `--full-busybox`. Driven by `busybox --list` so the binary's
  own applet roster is the source of truth.
- `overlays/devbox/bootstrap.sh:128-154` — step 4 does the same for the
  devbox rootfs.

The historical bug (documented in the comment at `populate_disk.sh:257-263`)
was `busybox --install -s` pointing every link at the path busybox was
*invoked* as — `/mnt/disk/bin/busybox`, the mount-container path — which does
not exist in the guest where the image is mounted at `/`, leaving ~295
applet links dangling while the handful written by a bare `ln -sf busybox`
loop kept working. The fix uses relative `ln -sf $BB` targets throughout and
never clobbers a real (non-symlink) binary the image ships
(`git`→scratch, `vi`→neatvi, `tcc`, `meow`, `curl`, …).

**Verified 2026-08-12** on the running `release-smp-shared` devbox image:
`readlink /bin/{wc,head,tail,ps,sleep,sed,awk,grep,ls,cat,sh}` → `busybox`
(relative) for all; zero dangling symlinks under `/bin`; every Issue 5
applet invoked by its `/bin/<applet>` path (`wc -l`, `head -1`, `ps -e`,
`sleep`, `sed`, `awk`, `grep`) returns rc=0 with correct output. Leaving the
original write-up below for the historical record.

**Found** 2026-08-11 during the UART SMP-interleave
verification (`docs/archive/UART_SMP_INTERLEAVE_FIX.md`), which boots
`disk_selfhost.img` and drives an in-VM `cargo build`. Pre-existing —
same symptom as Issue 1's "while debugging" note about `devbox.img`, just
re-confirmed on a different image.

### Symptom

Over SSH on a freshly-built or freshly-refreshed image, basic busybox
applets return "not found" even though `/bin/busybox` itself works:

```
$ wc -l Cargo.toml
/bin/sh: wc: not found
$ ps
/bin/sh: ps: not found
```

`/bin/busybox wc -l Cargo.toml` works as a workaround, so the binary is
there; only the per-applet symlinks in `/bin` are missing.

### Root cause

The image-build paths that lay down `/bin` sometimes skip the busybox
applet symlink step. `scripts/populate_disk.sh` *does* have the logic
(`SYMLINK_CMD`, lines ~230-285, with a "Full applet set by default (not
just `--full-busybox`)" comment explaining why this is the default), and
`overlays/devbox/bootstrap.sh` step 4 lays the same set down for the
devbox rootfs. But neither catches every image-build path:
`disk_selfhost.img` (built per `docs/archive/ACCEPTANCE_10_SELFHOST_COMPILE_AKUMA.md`,
which calls `populate_disk.sh --with-rust-toolchain` and a separate
Docker-based `git clone`) shipped with the applet set missing until a
manual `DISK=disk_selfhost.img scripts/populate_disk.sh --bin-only
--full-busybox` re-pass fixed it mid-investigation.

The Issue 1 note already flagged this same shape against `devbox.img`
and papered it over with a `bootstrap.sh` rebuild. This issue is the same
bug, different image, fix path that doesn't depend on the devbox overlay.

### Next step, if picked up

Two layers, both worth doing:

1. **Make the symlink step idempotent + cheap**, then call it from every
   image-build path that touches `/bin`. The step is already idempotent
   (it skips non-symlinks and uses `ln -sf`); the gap is *invocation*
   coverage, not logic. Specifically:
   - `docs/archive/ACCEPTANCE_10_SELFHOST_COMPILE_AKUMA.md`'s prep sequence (steps
     1-3) should call `populate_disk.sh --bin-only --full-busybox` after
     the toolchain install and source clone, the same way a devbox
     rebuild runs through `bootstrap.sh` step 4.
   - Any new image-build script that writes to `/bin` should be audited
     for the same gap rather than discovering it one "X: not found" at a
     time over SSH.
2. **Add a smoke check** to the boot-time self-test suite (or
     `acceptance/` regimens) that spawns one busybox applet by its
     `/bin/<applet>` path (e.g. `/bin/wc -l /Cargo.toml` from inside the
     VM, or `/bin/wc` via the boot self-tests against a fixture) and
     fails loud if it returns `ENOENT`. That converts "missing symlink"
     from an over-SSH papercut to a CI-visible regression.

## Issue 6: `tail -f` ignores `^C` over SSH — signal doesn't break the blocking read

**Status: FIXED 2026-08-24.** Found 2026-08-11 during the same self-host
session as Issue 5 (`docs/archive/UART_SMP_INTERLEAVE_FIX.md`). All three
"likely shape" theories below were wrong — this was never an `EINTR`/
`SA_RESTART`/signal-masking bug in `sys_read`. Real cause: Akuma had no tty
line discipline at all, so Ctrl-C's `0x03` byte was never translated into a
delivered `SIGINT` in the first place — it just got forwarded as ordinary
stdin data (which `tail -f` never reads). Full root-cause + fix:
[`CTRL_C_SIGINT_DELIVERY.md`](CTRL_C_SIGINT_DELIVERY.md). Verified
interactively (`ssh -tt`, real pty) on `devbox-smoltcp`: prompt returns
immediately on `^C`, and a second SSH session confirms `tail` is actually
gone, not just detached.

### Symptom

Over SSH inside the devbox:

```
$ tail -f /tmp/cargo-build.log
…output…
^C^C^C
…output keeps printing, session does not return to the prompt…
```

`^C` (SIGINT) does not interrupt the running `tail -f`. The only way out
is `kill -9 tail_pid` from a second SSH session, or closing the
connection. Plain `tail` (without `-f`) exits normally on its own and
`^C` works against any other busybox applet tried (`sleep 30`, `wc` over
a pipe) — the bug is specific to the blocking-read loop in `-f` mode.

### Likely shape of the bug

Busybox `tail -f` is a tight `read(fd, buf, sz)` loop on the file's fd
that is supposed to be interrupted by `SIGINT`'s default disposition
(term the process) — but in Akuma that read either:

- isn't returning `EINTR` when SIGINT is delivered mid-syscall (signal
  handler install path setting `SA_RESTART` unconditionally, or the read
  returning to user without checking the signal mask), or
- the signal is being delivered but the busybox loop is structured
  around `read` returning `EINTR` and we're not surfacing it, or
- the signal is being masked/pended indefinitely on this thread and
  never delivered at all.

`docs/archive/GIT_MISSING_SYSCALLS.md` documents signal-delivery bugs of
related shape (Issues 12-14 around `CLONE_THREAD`/`wait4` visibility);
worth checking whether `tail -f`'s read-loop is hitting a related gap
in `pselect6`/`ppoll`/`read` signal-interrupt semantics before assuming
this is its own thing.

### Reproducing

```bash
scripts/build_devbox_smoltcp.sh
overlays/devbox/run-smoltcp.sh
ssh -o StrictHostKeyChecking=no -p 2222 root@localhost \
    'cd /tmp; echo hello > x; tail -f x'   # then mash ^C
```

### Next step, if picked up

Attach `GDB=1` on a fresh boot and reproduce, breakpoint
`sys_read`/`sys_rt_sigaction`/`sys_rt_sigreturn` to confirm which of the
three shapes above is the actual cause. The fix is small once the shape
is known — `EINTR` propagation in `sys_read`, or unsetting `SA_RESTART`
for the busybox install path, or wiring the pending-signal drain on
read-return — but each points at a different file.

## Issue 7: `userspace/build.sh` needs bash — busybox `sh` can't run it

**Status: OPEN.** Found 2026-08-12 running the in-guest self-host/devbox
userspace build (`docs/runbooks/selfhost-kernel-build.md`): `sh build.sh`
(the guest's `/bin/sh`, busybox ash) fails immediately, and `apk add bash`
was needed just to get the build running at all.

### Symptom

Inside the guest, `/bin/sh build.sh` (or a plain `./build.sh` when `sh` is
the default interpreter) fails at the array assignments near the top of the
script; only `bash build.sh` works.

### Root cause

`userspace/build.sh` uses bash indexed-array syntax (`NAME=(...)` /
`"${NAME[@]}"`) throughout — the rustflags lists (`MEOW_SIZE_FLAGS`,
`EXTERNAL_RUSTFLAGS`, `MEOW_RUSTFLAGS`), the member lists (`EXTERNAL_MEMBERS`,
`NO_BIN_MEMBERS`, `MEMBERS`, `BINARIES`), and several more further down. Arrays
are not part of POSIX `sh` and busybox `ash` doesn't implement them, so the
script hard-requires bash. The guest devbox image doesn't ship bash by
default (it ships busybox `sh`), so building userspace in-guest currently
means `apk add bash` first — an extra ~dependency pull just to run a build
script, on an image that otherwise gets by on busybox applets.

### Reproducing

```bash
overlays/devbox/run-smoltcp.sh   # or run-devbox / self-host disk
ssh -o StrictHostKeyChecking=no -p 2222 root@localhost \
    'cd /root/akuma/userspace && sh build.sh'   # fails: array syntax
```

### Next step, if picked up

Rewrite `build.sh` to avoid bash arrays so it runs under busybox `sh`/dash —
e.g. newline- or space-separated values in a plain variable consumed with a
`for` loop / `set --`, or `printf '%s\n' "$LIST" | while read -r item`. The
harder parts are the rustflags lists, which get joined with `\x1f` via
`encode_rustflags()` (a bash-array-friendly helper) for
`CARGO_ENCODED_RUSTFLAGS` — that join needs to keep working with a
plain-variable/positional-params representation instead of `"${ARR[@]}"`.
Worth auditing the rest of the script for other bashisms (`[[`, `local -a`,
`${var//pattern/repl}`, etc.) in the same pass rather than fixing arrays and
hitting the next bashism on a later run.

## Issue 8: `apk add`/`apk fix` reports "1 error" from busybox's own trigger even on a clean install

**Status: ROOT-CAUSED 2026-08-16 — it is a kernel `execve` bug, and the title
above misattributes it.** The busybox trigger now runs clean; the surviving "1
error" is a `#!/bin/sh` package script failing to start at all:

```
* bash-5.3.9-r1.post-upgrade: applet not found
ERROR: lib/apk/exec/bash-5.3.9-r1.post-upgrade: exited with error 127
(2/2) Reinstalling redis (8.8.0-r0)
Executing busybox-1.37.0-r31.trigger        <- this part is fine now
1 error; 697.4 MiB in 58 packages
```

**Cause: `exec_shebang` puts the *symlink-resolved* interpreter in `argv[0]`.**
`src/syscall/proc.rs` (`let interpreter = crate::vfs::resolve_symlinks(interpreter);`
shadows the as-written string, which is then pushed as `argv[0]`). `/bin/sh` is a
symlink to `/bin/busybox`, so a `#!/bin/sh` script execs busybox with
`argv[0] = /bin/busybox` and `argv[1] = <script>`. Busybox invoked *as* `busybox`
treats its first argument as an **applet name**, finds no applet by that name, and
exits 127. Linux passes the interpreter **exactly as written in the shebang** as
`argv[0]`, resolving the path only to load the image.

This breaks **every `#!/bin/sh` script**, not just apk's. Measured in-guest
2026-08-16 — the last two rows are the decisive control, identical but for `argv[0]`:

| invocation | result |
|---|---|
| `#!/bin/sh` script | `rc=127  a.sh: applet not found` |
| `#!/bin/busybox sh` script | `rc=0  OK` |
| `#!/bin/bash` script | `rc=0  OK` (real ELF; ignores `argv[0]`) |
| `busybox /tmp/a.sh` — what the kernel builds | `rc=127  a.sh: applet not found` |
| `busybox sh /tmp/a.sh` | `rc=0  OK` |

**`spawn.rs::resolve_shebang_chain` already gets this right** — it pushes the
unresolved interpreter into the argv prefix and resolves separately into
`elf_path`, and says so in its doc comment ("a shell must see the name it was
asked to run, not the symlink target"). So this is two implementations of one
rule that disagree; fix `exec_shebang` to keep the as-written string for
`argv[0]` and the resolved path for loading, and prefer sharing one
implementation. Issue 7 (`build.sh` "needs bash") is worth re-testing afterwards
— it may be the same bug rather than bash-specific syntax.

Original 2026-08-12 finding follows, kept because the reproduction is still the
fastest way to see it.

**Status (original): OPEN.** Found 2026-08-12, same session as Issue 7, while installing
packages (`xz`, then reproduced against `busybox` directly) inside a running
devbox-smoltcp guest over SSH.

### Symptom

```
$ apk add --no-cache xz
(1/1) Installing xz (5.8.3-r0)
Executing busybox-1.37.0-r31.trigger
1 error; 693.2 MiB in 57 packages

$ apk fix busybox
(1/1) Reinstalling busybox (1.37.0-r31)
  Executing busybox-1.37.0-r31.post-upgrade
Executing busybox-1.37.0-r31.trigger
1 error; 57 packages, 156 dirs, 2923 files, 693.2 MiB
$ echo $?
1
```

`apk` exits non-zero and prints "1 error" every time *any* package install
triggers busybox's own post-install trigger script — but nothing else looks
broken: `xz` itself works (`xz --version` succeeds right after), and
`/bin/sh -> /bin/busybox` resolves correctly (`readlink -f /bin/sh` →
`/bin/busybox`), so this is not a recurrence of Issue 5's dangling-symlink
bug (that one leaves `/bin/<applet>` pointing at a path that doesn't exist in
the guest; here the symlinks are fine).

### Not yet root-caused

`apk`/`apk fix` at default and `-v` verbosity both swallow whatever the
trigger script itself printed to produce "1 error" — neither run surfaced
the underlying failure over SSH, only the terse summary line. The user
flagged that this is inconsistent with prior sessions where `apk add`
returned a clean `OK: ...` with no error (e.g. `apk add git` earlier the same
session installed 687.7 MiB / 49 packages with `OK`, no trigger error), so
this looks like a real, if currently cosmetic, regression or environment
difference rather than an always-present property of this image.

### Reproducing

```bash
overlays/devbox/run-smoltcp.sh
ssh -o StrictHostKeyChecking=no -p 2222 root@localhost 'apk fix busybox'
```

### Next step, if picked up

SSH-level `apk -v` doesn't show the trigger's own stderr — needs either the
serial console (the trigger may be writing to a fd that doesn't survive the
ssh session) or extracting `busybox`'s trigger script from
`/lib/apk/db/scripts.tar.gz` and running it by hand to see what syscall or
condition it's hitting. Given the pattern of other Issue entries here
(missing `/proc` forwarding, unimplemented syscalls), a reasonable first
guess is the trigger calling something Akuma's syscall surface doesn't
support yet — but that's a guess, not a finding; confirm before acting on it.

## Issue 9: no IPv6 in the stack — `cargo` cannot reach crates.io, though `curl` can

**Status: OPEN, and it is a missing feature rather than a defect.** Found
2026-08-13 while trying to run a self-host kernel build on devbox-smoltcp.

### Symptom

`cargo build` / `cargo fetch` inside the VM never gets past the registry
fetch, failing every attempt in ~300 ms:

```
warning: spurious network error (16 tries remaining): [7] Could not connect to
server (Failed to connect to index.crates.io:443 after 289 ms: Could not
connect to server)
```

It exhausts all retries (`CARGO_NET_RETRY=20` was tried) and exits `101`
before compiling a single crate. `CARGO_HTTP_MULTIPLEXING=false` and
`CARGO_HTTP_TIMEOUT=120` do not help.

### Why it is confusing

The network is demonstrably fine, and `curl` reaches **the same host**:

```
$ curl -sS https://index.crates.io/config.json -o /dev/null -w '%{http_code} %{time_total}'
200 0.253642
$ curl -4 ... https://index.crates.io/config.json     ipv4=200
$ curl -6 ... https://index.crates.io/config.json     could not resolve host
```

So HTTPS, DNS and TLS all work — an in-VM `git clone --depth 1` of this repo
over HTTPS succeeds too (19 MB, rc=0), as does `apk add redis`.

### Cause

**The stack has no IPv6 at all, and never has.** `crates/akuma-net/Cargo.toml`
builds smoltcp with `proto-ipv4` only — no `proto-ipv6` — and there is not a
single `Ipv6`/`ipv6` identifier anywhere in `crates/akuma-net/src/`. It is an
unimplemented feature, not a regression.

`index.crates.io` is Fastly-hosted and its DNS answer is IPv6-heavy
(`nslookup` returns `2a04:4e42:600::649`, `2a04:4e42:200::649`, …). Standalone
`curl` recovers because its happy-eyeballs falls back to the A record; cargo's
bundled libcurl evidently attempts the AAAA addresses and gives up rather than
falling back, which is exactly the ~300 ms connect failure above.

### Consequence

**In-VM `cargo` builds against a live crates.io are blocked**, which blocks the
network path of the self-host flow (`../runbooks/selfhost-kernel-build.md`).
The runbook's `--offline` route with vendored deps is unaffected and remains
the way to self-host — that is what §2's `cargo vendor` step is for.

### Fix options, cheapest first

1. **Vendor the deps** and build `--offline`. No kernel work; already the
   documented self-host recipe.
2. **Suppress AAAA in the guest resolver** so cargo only ever sees A records.
3. **Implement `proto-ipv6`** in `akuma-net`. The real fix, and much the
   largest — it is a new address family through smoltcp, the socket layer and
   the syscall surface, not a feature-flag flip.

### Note for whoever picks this up

Do not diagnose this from `cargo`'s error text — "Could not connect to server"
reads like a routing or firewall problem and sends you looking at QEMU's user
networking. The decisive probe is `curl -4` vs `curl -6` against the failing
host, which separates "no route" from "no address family" in one command.

## Issue 10: rump devbox — ssh sessions reset at kex, no rump DHCP lease

**Status: FIXED 2026-08-13 —
[`RUMP_SSHD_FORKED_SESSION_CLOSES_SOCKET.md`](RUMP_SSHD_FORKED_SESSION_CLOSES_SOCKET.md).**
The "Where to look" conclusion below is **wrong** and is left as written for the
record. DHCP was never broken: `rump_server` logs to
`/var/log/box/0/rump_server.log` inside the image, not the console, and that file
shows the lease being taken (`dhcp: virt0: adding IP address 10.0.2.15/24`) on
every one of these boots. The missing console line is a logging destination.

The real cause was in sshd's direction after all: `RumpSocket` was the only fd
family `SharedFdTable::clone_deep_for_fork` did not take a reference on, so the
parent's post-`fork` `drop(stream)` sent a real NetBSD `close` and destroyed the
socket its own session child was about to speak SSH over. Fixed with a
`(box_id, rump_fd)` reference count in `rump_proxy`.

**Original report follows. Pre-existing — A/B-confirmed 2026-08-13, NOT a
regression** (that part was correct).
Found while verifying the `akuma-virtio` crate extraction (Phase 3 of
[`TRIM_FAT_EMBARASSING_DUPLICATIONS.md`](TRIM_FAT_EMBARASSING_DUPLICATIONS.md)),
which is why the A/B below exists — the extraction was the initial suspect and
was cleared.

### Symptom

`overlays/devbox/run.sh` (rump devbox, `RUMP_NIC=1`, ssh on host `:2223`) boots
fine, but every ssh attempt dies before authentication:

```
$ ssh -p 2223 root@localhost uname -a
kex_exchange_identification: read: Connection reset by peer
```

Reproduced on three attempts spanning ~90 s after boot.

### What is working

Everything up to the network:

```
[rump] /dev/net/tap0 bound to NIC1 (bus.4), MAC 52:54:00:12:34:57
[RUMP-SP] rump-default: rump_server tid=8 registered as network
[herd] Started sshd (pid= 3)
```

`rump_server` is alive and busy (36,183 syscalls in 30 s), and sshd is in a
healthy idle accept loop — `accept=798` paired with `nanosleep=796` over 30 s is
the non-blocking poll cadence, not a spin. `[FUTEX-DUMP] table empty`, no
`PANIC`, no `[WILD-DA]`. The virtio drivers all come up
(`virtio-blk` slot 1 / 6144 MB, `virtio-rng` slot 2).

### The actual lead

**There is no rump DHCP lease in the log.** `run.sh` itself says to wait for one
("Once you see the rump DHCP lease + userspace sshd listening…"), and no lease
line ever appears — the only rump networking line is the tap0 bind above. Host
`:2223` forwards to *rump*:22, so with no address on the rump interface the
forwarded connection has nowhere coherent to land, which is consistent with a
reset at kex rather than a refusal.

So the suspicion is the **rump DHCP path**, not sshd. sshd resetting at kex is
the downstream symptom.

### A/B: it is pre-existing

Both arms were rebuilt from source and booted against the same `devbox.img`:

| arm | tree | ssh `-p 2223` |
|---|---|---|
| **new** | `9e22ea2` (akuma-virtio extracted) | `kex_exchange_identification: read: Connection reset by peer` |
| **clean** | `f09de7d` (parent; no `crates/akuma-virtio`, `src/virtio_hal.rs` still present) | **identical reset**, 3/3 attempts |

Both arms also produce the identical rump line set — `tap0 bound to NIC1
(bus.4)`, same MAC — and neither logs a DHCP lease. So the extraction is
cleared, and the fault predates it.

Corroborating: the *smoltcp* sibling is fully healthy on the **new** tree — ssh,
`curl` HTTP **and** HTTPS, `apk add`, an in-VM `git clone --depth 1`, and a
512 MB redis memtest all pass — so the shared virtio layer both stacks now use is
demonstrably fine. The fault is specific to the rump path.

CLAUDE.md lists the rump devbox as **deferred**, so this is not a routinely
exercised path and plausibly broke some time ago unnoticed. Nobody has bisected
it, so the breaking commit and date are unknown.

### Where to look

The rump DHCP path, not sshd. `rump_server` runs and sshd's accept loop is
healthy, but the rump interface never gets an address, and host `:2223` forwards
to *rump*:22.

## Issue 11: three spurious `[STACK-OVERFLOW]` lines on every `SMP=N>1` boot

**Status: FIXED, 2026-08-16** — via the first fix option below (paint the canary
in `adopt_current_as_core_idle`). Verified on devbox-smoltcp `SMP=4`: secondaries
online as idle tid 1/2/3, zero `[STACK-OVERFLOW]` lines. Full record, including
why `fill_stack_sentinel` must *not* be painted alongside it:
[`SMP_SECONDARY_IDLE_STACK_CANARY.md`](SMP_SECONDARY_IDLE_STACK_CANARY.md).

The investigation also turned up a second, independent bug in the same area —
`threading::init` trampling the slots secondaries had already adopted, which is
why the `spurious=0` row in the table below was passing for the wrong reason:
[`SMP_ADOPTED_IDLE_SLOT_CLOBBER.md`](SMP_ADOPTED_IDLE_SLOT_CLOBBER.md).

Original analysis follows, unchanged.

Not a devbox bug specifically — it fires on any `smp-shared`
boot with secondaries — but the devbox is where you meet it, because it is the
default multi-core image and it builds `no-tests` (so the self-test that would
have shown `spurious=0` isn't there to reassure you).

Every `SMP=4` boot prints, right after `[herd] Started sshd`:

```
[STACK-OVERFLOW] tid=1 ran off its 64KB kernel stack (base=0x402b5160) — kernel memory below it was corrupted
[STACK-OVERFLOW] tid=2 ran off its 64KB kernel stack (base=0x402c5160) — kernel memory below it was corrupted
[STACK-OVERFLOW] tid=3 ran off its 64KB kernel stack (base=0x402d5160) — kernel memory below it was corrupted
```

**All three are false.** The count is exactly `SMP - 1`, and the tids are exactly
the per-core idle slots.

### Why

`threading::adopt_current_as_core_idle` takes over a secondary's **boot stack** as
that core's idle thread. It registers the stack —
`pool.stacks[slot] = StackInfo::new(stack_base, stack_size)`, so
`stack.is_allocated()` is true — but it never **paints a canary**, because the
stack already existed and was never handed out by the allocating paths that paint.

`report_overrun_stack_canaries` then walks every allocated stack and reports any
whose canary is not intact. An unpainted canary is indistinguishable from a
smashed one, so each adopted idle slot reports once. Secondaries claim slots via
`claim_free_slot(1, MAX_THREADS)`, i.e. from 1 upward — hence tid 1..SMP-1.

Confirmed both directions:

| build | secondaries | result |
|---|---|---|
| `--release`, `SMP=1`, tests on | 0 | `spurious=0` from `test_stack_canary_overrun_is_reported` |
| devbox-smoltcp, `SMP=4`, `no-tests` | 3 | exactly 3 lines, tid=1,2,3 |

A/B-confirmed **pre-existing** at `79a18cd` vs `069f1f0` (the `akuma-primitives`
extraction): 3 lines on both, same tids, only the stack addresses differing.
The check itself is new — it arrived with
[`EXTREME_SSHD_KERNEL_STACK_OVERFLOW.md`](EXTREME_SSHD_KERNEL_STACK_OVERFLOW.md),
which gave a long-painted-but-never-checked canary its first caller — so this has
simply never been looked at on a multi-core boot.

### Why it is worth fixing rather than living with

1. **It is the loudest message the kernel has** ("kernel memory below it was
   corrupted"), on a clean boot, three times. That trains people to ignore it —
   which is the opposite of what a corruption detector is for.
2. **It masks real overruns on exactly those slots.** The reporter latches:
   `if CANARY_REPORTED_BASE[i].swap(stack.base) == stack.base { continue }`. The
   spurious report stores the base, so a *genuine* later overrun on the same
   per-core idle stack is silently skipped. The three cores' idle stacks are
   currently un-monitorable.

### Fix options

- **Paint the canary in `adopt_current_as_core_idle`.** Correct and small; the
  boot stack's base is already known there (`stack_base`), and it then gets real
  overrun coverage. Needs care that the painted words sit below anything the
  boot/trampoline context has already pushed.
- **Or exempt adopted slots** from the sweep with an explicit flag, which is
  honest but leaves three stacks unchecked.

The first is preferable — the whole point of the extreme-size autopsy was that a
kernel stack overrun is a real, live class in this tree.

## Issue 12: rump devbox — SSH stdin hangs at exactly 1 MiB (stale `/bin/sshd` on `devbox.img`)

**Status: OPEN, and it is an image-staleness bug, not a code bug.** The kernel is
fine and the fix already exists in `userspace/sshd`; `devbox.img` is carrying a
`/bin/sshd` built before it. Repopulate the image — do not go looking in
`rump_proxy.rs`.

**Pre-existing — A/B-confirmed 2026-08-13, NOT a regression.** Found while
verifying the `NoMem`/`DiscardMem` merge (§8 item 7 of
[`TRIM_FAT_EMBARASSING_DUPLICATIONS.md`](TRIM_FAT_EMBARASSING_DUPLICATIONS.md)),
which was the initial suspect because it touches `src/rump_proxy.rs`'s
`ClientMem` impls, and was cleared.

### Symptom

On `overlays/devbox/run.sh` (rump devbox, `RUMP_NIC=1`, ssh on host `:2223`),
piping stdin into a remote command works up to 256 KiB and **hangs at 1 MiB**.
The client never returns; the remote command receives nothing at all (`wc -c`
prints an empty line, not a short count):

```
stdin    1024 B: OK
stdin   65536 B: OK
stdin  262144 B: OK
stdin 1048576 B: TIMEOUT, wc -c -> b''
```

Everything else on the same connection is healthy — 4 MiB **stdout** is
byte-for-byte correct, five sequential sessions connect cleanly, and the
sysproxy path itself is fine (`[RUMP-SP] box=0 proxy ready`). It is inbound
stdin only.

### Cause

[`SSHD_CHANNEL_WINDOW_NEVER_ADJUSTED.md`](SSHD_CHANNEL_WINDOW_NEVER_ADJUSTED.md):
sshd advertises a 1 MiB initial inbound channel window in
`SSH_MSG_CHANNEL_OPEN_CONFIRMATION` and never sends
`SSH_MSG_CHANNEL_WINDOW_ADJUST`, so the client correctly transmits exactly the
advertised 1 MiB and then waits forever. That was fixed in `userspace/sshd` —
but the fix ships as a **binary on the image**, and `devbox.img` has an older
`/bin/sshd` than `disk.img` does.

The same test on `disk.img` (`cargo run --release`, smoltcp) passes at 4 MiB.
Same kernel, same day, different image: that difference *is* the diagnosis.

### A/B, because "pre-existing" needs proving

`ddbfc55` (the `NoMem` merge) against its parent, both rebuilt and rebooted
through `overlays/devbox/run.sh`:

| build | stdin 256 KiB | stdin 1 MiB | stdout 1 MiB |
|---|---|---|---|
| `ddbfc55` (merge) | ok | **TIMEOUT** | md5 ok |
| `ddbfc55^` (before) | ok | **TIMEOUT** | md5 ok |

Identical. The merge is exonerated.

### Fix

Repopulate `devbox.img` so it carries the current `userspace/sshd`
(`overlays/devbox/bootstrap.sh`, or stage the rebuilt binary into the image).
Nothing in the kernel needs changing.

### The general trap

**`devbox.img` and `disk.img` carry independent copies of every userspace
binary, and they drift.** A userspace fix verified on one image is not present
on the other until that image is rebuilt, so the same test can pass on
`disk.img` and fail on `devbox.img` with no code difference at all. When a
userspace-shaped symptom appears on only one image, check the binary's age
before reading any kernel source.

This is also why the wrong VM got used in the first place: `src/rump_proxy.rs`
is only *executed* under `RUMP_NIC=1` on `overlays/devbox/run.sh`. A default
`cargo run --release` boot compiles it (`rump` is in the default feature set)
and then prints `[rump] BSP tap not available: tap: transport init failed (run
QEMU with RUMP_NIC=1)` — the code never runs, and a boot that looks completely
clean has verified nothing about it.

## Issue 13: `pwritev2` (nr 287) unimplemented — high-frequency `[ENOSYS]` console spam under build load

**Status: FIXED 2026-08-20.** All four of `preadv`/`pwritev` (69/70) and
`preadv2`/`pwritev2` (286/287) now dispatch to one entry point,
`fs::sys_pvec2`. **All four were needed, not just 287**: musl only issues the
`2` variants when `flags` is nonzero, rewriting a flagless call to
`p{read,write}v`, or to plain `{read,write}v` at offset -1 — so implementing
only 286/287 would have left the common path still hitting the catch-all. Rules
as sketched below: offset -1 delegates to `readv`/`writev`, a real offset walks
the iovecs advancing by what was actually transferred, nonzero `RWF_*` →
`EOPNOTSUPP`. `pos_h` is ignored, which is what Linux effectively does on a
64-bit kernel. Boot-suite regression `test_pvec2`.

**Status (original): OPEN.** Found 2026-08-15 during the mapped-page premature-free
verification runs (`MAPPED_PAGE_PREMATURE_FREE_FIX.md`). Not investigated
beyond decoding the syscall — adding here so it doesn't get lost.

### Symptom

The console fills with lines like:

```
[ENOSYS] nr=287 pid=54 args=[0x4, 0x203fff9490, 0x1]
```

repeating at high frequency while a build workload runs. nr 287 on the
aarch64 Linux ABI is `pwritev2(fd, iov, iovcnt, pos_lo, pos_hi, flags)` —
here `fd=4, iovcnt=1` (the offset/flags args fall outside the 3-arg print;
the common calling pattern is `pos=-1, flags=0`, i.e. "plain `writev`, just
probing for the newer syscall"). The dispatcher's catch-all
(`src/syscall/mod.rs`, the `_ =>` arm) returns `-ENOSYS` and prints one line
per attempt.

### Why it (mostly) doesn't matter — and why it still does

Nothing is broken: every libc/runtime that issues `pwritev2` falls back to
`writev` (nr 66, implemented) on `ENOSYS`, so the writes succeed. But this
caller is **not caching the ENOSYS** — it re-probes on every write, so each
write pays a wasted syscall round-trip plus a console print, and under load
the print is the expensive half (console output is serialized and not free
on this kernel). The spam also buries real diagnostics in the log.

### Next step, if picked up

1. Identify the caller: grep the console log for the pid's `execve` line
   (the syscall trace prints binary + argv per spawn).
2. If warranted, add a `PWRITEV2` dispatcher arm: `flags == 0 && pos == -1`
   → forward to `fs::sys_writev`; `flags == 0 && pos >= 0` → a positional
   variant; nonzero flags → `-EOPNOTSUPP` (Linux's own convention for
   unsupported `RWF_*` flags). Same treatment for `preadv2` (286) if it
   surfaces. Per repo convention, the syscall change needs a boot-suite
   self-test in `src/process_tests.rs`.

## Issue 14: `sys_spawn` could not run `#!` scripts — every OCI image's Entrypoint is one

**Status: FIXED 2026-08-16.** Found running the official `redis:alpine` image
in a box.

### Symptom

```
~ # box run --rm -d redis:alpine redis-server --port 4444
box: running '/usr/local/bin/docker-entrypoint.sh' in redis-alpine-53265326 (7 layers, ...)
box run: failed to spawn /usr/local/bin/docker-entrypoint.sh
```

The file exists in the overlay, is executable, and `--entrypoint
/usr/local/bin/redis-server` on the same image works — so it is not the image,
the pull, or the overlay.

### Cause

`do_execve` has always handled `#!` (`exec_shebang`, `src/syscall/proc.rs`).
**`spawn_process_with_channel_ext` never did.** Everything that goes through
Akuma's SPAWN abi rather than exec — herd's services and all of `box run` —
could therefore only start real ELF binaries.

That is not a corner case: `redis`, `postgres`, `mysql` and `nginx` all ship a
`docker-entrypoint.sh` as their Entrypoint, so *no* official image could run
under its own entrypoint.

### Fix

`resolve_shebang_chain` in `crates/akuma-exec/src/process/spawn.rs`, called
after path resolution and **inside** the namespace override — a container's
`/bin/sh` lives in the image's layers, so reading the shebang from box 0's view
would find the wrong interpreter or none. Follows up to 4 hops, like Linux.

Two things came out of writing it:

- **`exec_shebang` had an `argv[0]` bug**, found independently by another agent
  and fixed in the same pass: it shadowed the interpreter-as-written with its
  symlink-resolved target and used the *resolved* path as `argv[0]`. Linux uses
  the name from the `#!` line. On a busybox system that is fatal rather than
  cosmetic — busybox dispatches entirely on `argv[0]`, so `#!/bin/sh` ran
  `/bin/busybox` with `argv[0]="/bin/busybox"` and busybox never knew it was
  meant to be a shell. The decisive experiment was `busybox /tmp/a.sh` vs
  `busybox sh /tmp/a.sh`: same binary, same script, differing only in `argv[0]`.
- Both paths now share one parser (`parse_shebang`) and one argv rule
  (`shebang_hop`). Two implementations of one rule is how they diverged.

Tests: `shebang_tests` (host, in `spawn.rs`) for the parsing and argv
construction; `spawn_resolves_a_shebang_script` (boot suite,
`src/process_tests.rs`) against the real VFS.

## Issue 15: privilege-dropping entrypoints re-exec forever — no per-process credentials

**Status: FIXED 2026-12-02.** `box run -d redis-alpine` with the image's own
entrypoint now starts `redis-server` as uid 999 (verified on amd64, redis
8.12.0, kernel `python-compat`).

### Last blocker, 2026-12-02: `PR_SET_KEEPCAPS` was ignored

Per-process credentials had landed (`akuma_isolation::creds`), so the re-exec
loop below no longer happened. Instead `setpriv` exited 127 with
`setresuid(999)` = 0 followed by `setresgid(999)` = EPERM. util-linux `setpriv`
sets `PR_SET_KEEPCAPS` and changes the uid **before** the gid and the groups;
on Linux the kept `CAP_SETGID` lets those later calls through. Akuma's
`prctl` accepted `PR_SET_KEEPCAPS` and did nothing, and `has_capabilities()`
was `uid == 0`. Fix: `Creds` models keepcaps (a root -> non-root drop with the
flag set keeps capabilities), `execve` clears the flag and the kept
capabilities (`install_image` -> `Creds::on_exec`), `PR_GET_KEEPCAPS` reports
it. Tests: `setpriv_order_with_keepcaps_drops_uid_then_gid_then_groups` and
two neighbours in `creds.rs`.

The history below is kept as it was.

### Correction, 2026-08-20 (redis 8.10.0, `redis:alpine`)

Re-measured against the live image. `box run -d redis-alpine` parks with three
processes, and none of them is in a re-exec loop:

```
  107 {busybox} redis-server              <- the entrypoint shell
  112 /bin/setpriv -d
  113 {busybox} grep -q Capability bounding set:.*\bsetuid\b
```

The 8.x entrypoint gates the privilege drop on a *capability probe that runs
first*, which the version quoted below did not have:

```sh
has_cap() { /bin/setpriv -d | grep -q 'Capability bounding set:.*\b'"$1"'\b'; }
if [ "$IS_REDIS_SERVER" ] && [ -z "$SKIP_DROP_PRIVS" ] && [ "$(id -u)" = '0' ] \
   && has_cap setuid && has_cap setgid; then
```

`setpriv -d` never returns. `/proc/112/syscalls` shows nothing but `nr=167`
(`prctl`) returning `0`, ~0.37 us apart, indefinitely — reproduced in isolation
with `box run --entrypoint /bin/setpriv redis-alpine -d`, so redis is not
involved. Cause: `PR_CAPBSET_READ` answered `1` for every capability number and
`/proc/sys/kernel/cap_last_cap` does not exist, so util-linux's `cap_last_cap()`
probe concluded `CAP_LAST_CAP` was `INT_MAX` and `setpriv --dump` walked ~2.1
billion indices per capability set — ~13 minutes each, which presents as a hang.
**Fixed 2026-08-20** (`sys_prctl` bounds both `PR_CAPBSET_READ` and
`PR_CAP_AMBIENT`'s `IS_SET` at `CAP_LAST_CAP` = 40; regression
`test_prctl_capbset_is_bounded`).

So there were two blockers stacked, and the outer one wore the inner one's
costume. The credential wall below is real and is what remains: past the probe,
the script `exec`s `setpriv --reuid redis`, `id -u` still answers 0, and it
re-execs forever. **The end-to-end "redis runs under its own entrypoint" claim
has not been re-measured since the prctl fix** — that needs a VM booted on a
kernel carrying it.

Note also that 8.x offers `SKIP_DROP_PRIVS=1` as a supported escape hatch, which
`box run` cannot currently use: it has no `-e` flag, and the SPAWN abi has no env
field at all.

### Symptom (as filed, against an older `redis:alpine` entrypoint)

`box run --rm -d redis:alpine redis-server --port 4444` starts, prints
`Started PID 8`, and then nothing happens at all: no listener, no log output,
no exit. `box ps` shows the container alive.

### Cause

`docker-entrypoint.sh`:

```sh
if [ "$1" = 'redis-server' -a "$(id -u)" = '0' ]; then
	find . \! -user redis -exec chown redis '{}' +
	exec setpriv --reuid=redis --regid=redis --clear-groups -- "$0" "$@"
fi
exec "$@"
```

`setpriv` now succeeds (see the chain below), but Akuma has **no per-process
credentials**: `setresuid` is an accepting no-op and `getuid`/`geteuid` hardcode
0. So the re-exec'd script sees `id -u` = 0 *again*, takes the same branch, and
re-execs itself under `setpriv` forever. It never reaches `exec "$@"`.

This is the general trap of a silently-succeeding credential syscall, not a
Redis quirk — "drop privileges and re-exec" is the standard entrypoint shape.

### What it took to get this far

Four separate gaps, each of which had to be closed before the next was visible:

| Failure | Cause | Fix |
|---|---|---|
| `exec: line 184: redis-server: not found` | `DEFAULT_ENV`'s `PATH` was `/usr/bin:/bin`; images install under `/usr/local/bin` | Full Linux search order in `crates/akuma-exec/src/process/types.rs` |
| `setpriv: getresuid failed: Function not implemented` | `getresuid`/`getresgid`/`getgroups` undispatched | Implemented — everything is root, so all report 0 |
| `setpriv: activate capabilities: No error information` | `/proc/self/<anything>` did not resolve — the VFS never chased the `self` symlink, so procfs saw the literal string `self/status`. Same gap that blocked Redis from starting at all in `LONG_ROAD_TO_REDIS.md` | `resolve_self` in `src/vfs/proc.rs`; `Cap*` lines added to `/proc/<pid>/status` |
| *same message, still* | `capget` returned success for **any** header version. Linux answers an unknown version by writing back the supported one and returning `EINVAL` — that is a negotiation, and libcap-ng performs it by calling `capget` with version 0 | Real version negotiation + a full-root capability set in `sys_capget` |

`No error information` is musl's `strerror(0)`: the failing call returned -1
without setting errno, i.e. it was **not** a syscall — it was libcap-ng. Two
plausible fixes (stub `capset`, add `Cap*` to procfs) each "should have" fixed
it and neither did. Verify the fix, not the theory.

### Fix

Add `uid`/`gid` to `Process`; have the `get*` family read them and the `set*`
family write them; inherit across fork/exec. **No enforcement is needed** — the
kernel would simply report the identity a process asked for, which is enough to
break the loop. A couple of hours. The risk is second-order: tools that behave
differently as non-root, and file permission checks this kernel does not do.

Until then, `--entrypoint /usr/local/bin/redis-server` skips the script:
[`../runbooks/run-redis.md`](../runbooks/run-redis.md) §3.

## Issue 16: socket budget caps concurrent clients at ~20-50

**Status: OPEN, a sizing limit rather than a defect.** Found benchmarking Redis.

`redis-benchmark -p 4444 -c 50` fails outright:

```
Could not connect to Redis at 127.0.0.1:4444: Can't create socket: No file descriptors available
```

`-c 20` is clean (4000-4500 rps), and back-to-back runs at `-c 20` can hit it
too, so the effective ceiling depends on recent history rather than on the
number alone.

That message is `alloc_socket` returning `None` → `EMFILE`, from two caps:
`akuma_net::socket::MAX_SOCKETS` (128 `KernelSocket` entries) and
`smoltcp_net::MAX_SOCKETS` (256 with `many-sessions`). Every listener
pre-allocates `MAX_BACKLOG` (32 with `many-sessions`) smoltcp sockets at
`TCP_RX_BUFFER_SIZE + TCP_TX_BUFFER_SIZE` = 32 KB each — ~1 MB of heap held for
the listener's whole life — and closed sockets sit in `pending_removal` for a
cooldown before their slots come back, which is why consecutive runs are worse
than a cold one.

Fix would be a lazily-grown backlog (create listening sockets on demand up to
the cap instead of all 32 up front) plus a configurable total. Both caps are
compile-time constants today.

**Refined 2026-08-19 while benchmarking Redis** (`BENCHMARK_PERFORMANCE_ATTEMPT_0.md`).
The ceiling is not really a client count — it is *how recently the last run
ended*. Sweeping `-c 10/16/20/32` against `redis:alpine` in a box, one
`redis-benchmark` invocation per test:

| clients | back-to-back (no gap) | 10 s gap |
|---|---|---|
| 10 | both tests pass | pass |
| 16 | both tests pass | pass |
| 20 | both tests pass | pass |
| 32 | **2nd test fails** | pass |

whereas a *single* invocation carrying two tests (`-t set,get`) fails on the
second test at `-c 20`, because redis-benchmark tears down and rebuilds its
whole client pool between tests with no pause. So `-c 32` is reachable with a
cooldown, and `-c 20` is not reachable without one. Throughput was flat at
~3,000 rps across all four client counts, which says the pool limit is not what
caps throughput — see the benchmark doc.

Two things make this worse than it needs to be for anyone measuring:

- **`redis-benchmark` exits 0 after printing the message.** The affected tests
  simply do not appear in the `--csv` output, so a harness that trusts the exit
  status records a clean run that is missing half its cells.
  `scripts/benchmarks/bench_redis.py` now greps stdout for
  `No file descriptors available` and has `--per-test` / `--cooldown` for this.
- The message names file descriptors, which sends you to `RLIMIT_NOFILE`. It is
  `alloc_socket` → `EMFILE`, nothing to do with the fd table.

## Issue 17: socket read hangs forever when the response's first byte is delayed

**Status: FIXED 2026-08-17.** Filed with a lost-wakeup suspicion; it was
four separate kernel defects and none of them was a lost wakeup. Dominant one:
a socket still in `SynSent` answers `is_active() && !may_recv()` — the same
pair a peer's FIN produces — so a *connecting* socket was reported
`EPOLLIN`+`EPOLLRDHUP` with `recv() == Ok(0)`, and the client parked forever
without ever sending its request. Also an undeclared 30 s blocking-read cap
(which killed mid-stream reads too, so "first byte" is a misnomer), a silently
dropped `SO_RCVTIMEO`/`SO_SNDTIMEO`, and an `EPOLLET` write edge that was never
re-armed. Full resolution: `SOCKET_DELAYED_FIRST_BYTE_HANG.md` § Resolution.
Procedure + probes: `docs/runbooks/debug-delayed-first-byte.md`. The original
filing below is kept verbatim.

Found dogfooding `nca` (upstream `native-cli-ai`, host-built musl-static,
see `NCA_MISSING_SYSCALLS.md`) against host Ollama at `10.0.2.2:11434`:

- Instant-response model (qwen3.5:0.8b): full round trips — `2+2 → 4`,
  `3+3 → 6`, SSE streaming, clean session completion. Twice.
- Slow-prefill model (gemma4:e4b, ~10 s silent window before first byte):
  connect + send succeed, then the client blocks in read **forever**. 100%
  reproducible.
- **The identical gemma request succeeds through a host-side logging proxy**
  that responds to the initial probe instantly and forwards chunks as they
  arrive — same SLIRP path, same binary. The proxy changes timing, not
  topology: every passing test got first bytes in ~1 s; every failing one
  waited >5 s.

Ruled out: SLIRP/host reachability (`wget` POST to the same endpoint works
during the hang), keep-alive reuse (two sequential requests over one
connection both answered), non-blocking I/O specifically (std nonblocking
probe fine), nca/reqwest (works via proxy). Suspect surface:
`crates/akuma-net/src/socket.rs` rx wake bookkeeping,
`src/syscall/net.rs` blocked recv / `src/syscall/poll.rs` wake registration
and timeout teardown — same race class as the futex "published-WAITING-
before-re-read" hunt (`docs/runbooks/debug-futex-lost-wakeup.md` §4a), on
the socket rx path.

Full write-up incl. the minimal-repro sketch (delayed-reply host listener,
sweep 0.5–30 s, plus a mid-stream-gap variant):
[`SOCKET_DELAYED_FIRST_BYTE_HANG.md`](SOCKET_DELAYED_FIRST_BYTE_HANG.md).

## Issue 18: `box pull` fails at the first blob fetch — `config fetch failed: IoError`

**Status: does not reproduce as of 2026-08-20.** `box pull alpine:latest` and
`box pull redis:alpine` both complete on a `devbox-smoltcp` VM running a kernel
built from the same day, config fetch included. Not root-caused — no fix was
aimed at this, so it was presumably carried by the networking work landed
between 08-19 and 08-20. Re-open with a fresh kernel id if it returns.

**Status (original): OPEN, found 2026-08-19.** Blocks `docs/runbooks/run-redis.md` §3 (the
"official image in a box" demo) on kernel `3f7a33de-release-smp-shared`; the
runbook's own verification was 2026-08-16, so this is a regression window of
three days.

```
~ # box pull redis:alpine
box: pulling registry-1.docker.io/library/redis:alpine
  Fetching auth token...
  Fetching manifest...
  Fetching platform manifest...
  Config: sha256:fbe100e8c73fa3ceb2cb5c357c390d5b8c898591fc693590aa68dac219ae8ae1
  Layers:  7
  Fetching config...
box pull: config fetch failed: IoError
```

Not image-specific — `box pull alpine:latest` (1 layer) fails identically at the
same step. Everything before it succeeds, so this is not auth, DNS, TLS setup or
manifest parsing.

What is different about the step that fails: the three successful fetches are
`https_get` (`oci.rs:55,74`), which returns the body in memory from
`registry-1.docker.io`. `fetch_config` (`oci.rs:82`) is the first
`download_file_with_headers` — a **blob** URL, which Docker Hub answers with a
307 to `production.cloudflare.docker.com`, and it **writes to a file**
(`/tmp/oci-config.json`). So the suspects are redirect handling, the second
host, or the file write — in that order, and none of them is confirmed yet.

Guest-side networking is *not* the problem: `wget -O /dev/null
https://production.cloudflare.docker.com/` returns cleanly from the same shell,
and `apk update` fetches both APKINDEXes over TLS.

The file-write suspect is worth checking first, because `apk` on the same image
fails at *its* write step too — `ERROR: System state may be inconsistent:
failed to write database: Is a directory` — which suggests something is wrong
with path resolution or file creation on this rootfs independently of `box`.

**Workaround used for the benchmark** — populate the box's root from the host
instead of pulling. This runs the genuine `redis:alpine` binaries, so it is a
real substitute for §3, not an approximation:

```bash
docker export akuma-redis-bench | gzip -1 > redis_rootfs.tar.gz
# stream it in over ssh (from Python; the ssh CLI is blocked by policy)
#   ssh ... 'mkdir -p /root/redisimg && busybox tar -xzf - -C /root/redisimg'
```
```
~ # box open redisbox --root /root/redisimg -d \
      /usr/local/bin/redis-server --port 4444 --protected-mode no --save ''
~ # box use redisbox -i /usr/local/bin/redis-cli -p 4444 ping
PONG
```

`box use <name> -i <cmd>` is the `docker exec` equivalent, and **`-i` is what
makes it relay stdout** — without it the command runs and you get only
`Injected PID 110`.

### Sub-issue: `/bin/tar` cannot read a gzipped tarball, or stdin

Note the `busybox tar` above. Akuma's own `/bin/tar` (`userspace/tar`, 41 KB)
rejects that invocation:

```
~ # ... | tar xf - -C /root/redisimg
tar: only extraction (-x) is supported for now.
~ # tar --help
tar: invalid option -- '-'
```

The error is misleading twice over: the command *was* an extraction, and the
real gaps are no `-z` (gzip) and no `-f -` (stdin). It also has no `--help`.

**Deferred patch, recorded here rather than made** (2026-08-19, by request):

1. Teach `/bin/tar` `-z` and `-f -`, or make it say which flag it actually
   refused instead of "only extraction is supported".
2. Ship a tar that can do this in the base image via
   `overlays/devbox/bootstrap.sh`, so moving a tarball into a devbox does not
   depend on knowing that `busybox tar` is the one that works.

Note that **`box` itself does not shell out to `tar`** — `userspace/box`
links `akuma-tar` in deliberately (`Cargo.toml:25`, `oci.rs:119`), because
`/bin/tar` was once a busybox applet symlink whose hardlink handling inflated a
1.9 MB layer to 467 MB (`BOX_DOCKER_COMPAT.md`). So "make `box` check that tar
exists" has no call site to attach to; the fix belongs in `/bin/tar` and the
overlay, as above.

## Issue 19: long-running `ssh <host> <cmd>` dies at ~300 s with `rc=255`

**Status: OPEN, observed 2026-08-19, mechanism NOT attributed.** Found
running `llama-bench` over ssh for the benchmark in
`BENCHMARK_PERFORMANCE_ATTEMPT_0.md`.

**Update 2026-08-24 — a real, adjacent bug was found and fixed, but it does
not close this issue.** sshd never replied to `SSH_MSG_GLOBAL_REQUEST` (e.g.
OpenSSH's `keepalive@openssh.com`), which would eventually drop a session
with the client-side message `Timeout, server X not responding` once
`ServerAliveCountMax` probes went unanswered
(`userspace/sshd/docs/SSH_KEEPALIVE_TIMEOUT_FIX.md`). It can't be what
killed *this* session: the fix only matters when the client is actually
sending those probes (`ServerAliveInterval` set), and this issue's own
repro explicitly had `ServerAliveInterval=0` (disabled) — consistent with
"the folklore explanation is wrong" below, not a contradiction of it.
Discriminating test 2 (`-o ServerAliveInterval=30`) is now more informative
than when it was written: before the fix, setting that flag would have
introduced a *second*, unrelated way to drop the connection (probes sent,
never acknowledged) on top of whatever this issue's real cause is; now it
isolates the one variable the test was meant to isolate.

```
ssh -p 2222 root@localhost 'llama-bench -m /root/qwen3.5-0.8b-q4.gguf ...'
  -> rc=255 after 303 s, stdout truncated mid-run
```

`255` is ssh's own "connection error" exit, not the remote command's status, and
the CSV came back with 3 of 8 rows. Timeline matters: rows 1-3 were emitted
within the first ~90 s; row 4 (`tg128 -t 4`) is a cell that takes **over ten
minutes** on this kernel, so **the channel had been carrying no data for
roughly four minutes when it died**. That points at an *idle*-data cap around
300 s, not a cap on total session duration — but that distinction is untested.

**The folklore explanation is wrong, so do not repeat it.** "sshd's keepalive
kills a long-lived exec channel" has been passed along in handoff notes; it is
not supported by the source. `userspace/sshd/src/` (`main.rs`, `protocol.rs`,
`wire.rs`, `config.rs`, `auth.rs`, `crypto.rs`, `keys.rs`, `lib.rs`) contains
**no keepalive, idle-timeout, or deadline logic at all** — grepping the whole
directory for `timeout|keepalive|deadline|SO_RCVTIMEO` returns nothing. Whatever
drops the connection is not in sshd.

Remaining suspects, none checked: the macOS client (though nothing was passed
that would arm `ServerAliveInterval`, whose default is 0/disabled), the kernel
socket layer, or QEMU SLIRP. Note that Issue 17 turned up "an undeclared 30 s
blocking-read cap" in the socket path as one of four defects; a second,
longer-lived cap of the same family is the most economical hypothesis and the
first place to look.

### Confirmed on the way past: `SO_KEEPALIVE` is a dead flag

**FIXED 2026-08-20** — `set_socket_keepalive` now calls smoltcp's
`set_keep_alive` at `KEEPALIVE_IDLE_SECS` (7200 s, Linux's
`tcp_keepalive_time`), arming a listener's whole pooled backlog so an accepted
connection inherits the option. Regression `test_so_keepalive_arms_smoltcp`
asserts against smoltcp's own `keep_alive()`, not the local flag — a test
against the flag passes in the broken case, which is the same trap the original
defect is. **The 300 s drop itself remains OPEN and unattributed**; the
distinction in the paragraph below still holds, so do not read this as a fix
for the issue's headline symptom. The three discriminating tests are still the
next step.

The original finding:

```rust
// crates/akuma-net/src/socket.rs:447
pub fn set_socket_keepalive(idx: usize, enabled: bool) {
    ...
            sock.keepalive = enabled;      // line 450 — the only write
```

`sock.keepalive` is **written and never read**. Grepping `crates/akuma-net` and
`src/` for `.keepalive` returns exactly that one assignment, and smoltcp's own
`set_keep_alive` — the call that would actually arm the socket's
`keep_alive_at` timer (`smoltcp-0.12.0/src/socket/tcp.rs:256,278-310`) — is
never called anywhere in the crate. So `setsockopt(SO_KEEPALIVE)` succeeds,
stores a bool, and does nothing. Akuma never emits a TCP keepalive probe.

**This does not by itself explain the 300 s drop**, and the distinction matters:
keepalive probes exist to let *this* side notice a dead peer, so their absence
means Akuma fails to detect a vanished client — not that Akuma's own connection
gets torn down. An inbound probe from the other side should still be answered by
smoltcp's ordinary duplicate-ACK path without `set_keep_alive` being armed. And
nothing in the default OpenSSH client fires at 300 s: `ServerAliveInterval`
defaults to 0, and `TCPKeepAlive yes` inherits macOS's ~2 h idle.

So: a genuine bug worth fixing on its own (`set_socket_keepalive` should call
through to smoltcp), and still an open question as to what closes the channel at
300 s. The test list below is unchanged.

**Discriminating test, in this order:**

1. `ssh -p 2222 root@localhost 'sleep 600; echo alive'`. If it dies at ~300 s,
   the cap is about idleness and reproduces without any workload. If it
   survives, the trigger involves the running command, not the quiet channel.
2. Repeat with `-o ServerAliveInterval=30`. If client-driven traffic keeps it
   alive, the cap is an idle-data timeout on the guest side and Issue 17's
   `SOCKET_DELAYED_FIRST_BYTE_HANG.md` is the map.
3. Watch `/proc/net/tcp` in a second session across the 300 s mark to see which
   side tears the connection down.

**Workaround — detach and poll, do not hold the channel open.** This is the
pattern the benchmark used:

```
ssh ... "nohup sh -c 'cd /root && llama-bench ... > /root/out.csv 2>/root/out.err; \
                      echo DONE > /root/out.done' >/dev/null 2>&1 & echo launched"
# then poll /root/out.done from short-lived ssh calls
```

The failure is worth knowing precisely because of how it presents: a truncated
result file plus a client-side timeout reads exactly like a wedged VM, and the
VM is fine — the work keeps running if it was detached, and is lost if it was
not.

## Issue 20: `apk add` installs the files but fails every database write — "Is a directory"

**Status: FIXED 2026-08-19.** The `apk` failure Issue 18 recorded as an aside
(`ERROR: System state may be inconsistent: failed to write database: Is a
directory`, seen with `apk add tar` the same day) and the prerequisite the
llama.cpp benchmark flagged. **Not the post-install scripts** — those run
clean (see Issue 8 for the earlier, genuinely-script-related "1 error");
this is apk-tools 3's *atomic writes*: `__apk_ostream_to_file` prefers
`openat(dirfd, ".", O_RDWR|O_TMPFILE)` whenever `/proc/self/fd` resolves
(which it has since the 2026-08-16 `resolve_self` fix), and `sys_openat`
neither implemented nor rejected `O_TMPFILE` — it returned a **writable fd on
the directory itself**, and every later `write()` died `EISDIR`, so
`apk update` reported `2 unavailable` and `apk add` left no database while
installing the files.

Fix: `O_TMPFILE` → `EINVAL` (what pre-tmpfile Linux returned; apk falls back
to `.tmp` + `renameat`, which works), and write-mode opens of an existing
directory → `EISDIR` at open() time (Linux `may_open`). One trap on the way:
arm64 keeps the **32-bit ARM fcntl values** (`O_TMPFILE = 0o20040000`), not
the asm-generic ones — a mask check written against the x86 numbers never
matches a real musl binary. Regression: `test_openat` cases 9-10 (boot suite).
Full investigation + in-guest probe:
[`APK_OTMPFILE_DIR_FD.md`](APK_OTMPFILE_DIR_FD.md).

## Issue 21: procfs cannot distinguish a thread from a process

**Status: OPEN, found 2026-08-19** while benchmarking `llama-bench`
(`BENCHMARK_PERFORMANCE_ATTEMPT_0.md`). Three related procfs defects; the
consequence of the set is worse than any one of them.

Exactly **one** `llama-bench` was launched, from a `busybox sh` at pid 18. `ps`
shows eight entries:

```
   20 llama-bench -m /root/qwen3.5-0.8b-q4.gguf ...     <- the real process
   21 llama-bench ...   22 llama-bench ...   23 llama-bench ...
   35 llama-bench ...   36 llama-bench ...   37 llama-bench ...
   18 {busybox} sh -c cd /root && llama-bench ...
```

`PPid` gives the game away — 21, 22, 23, 35, 36 and 37 all report `PPid: 20`, so
they are threads of the single process 20. But `/proc/<pid>/status` insists
otherwise:

| field | reported | Linux would report |
|---|---|---|
| `Tgid` | the thread's **own** pid (21, 22, 23, 35 …) | `20` for every thread |
| `Threads:` | `1`, on every entry | `7` |
| `/proc/<pid>/task/` | **empty** | one entry per thread |

So the thread-group relationship is not exposed anywhere: `Tgid` is wrong,
`Threads` is a constant, and the `task/` directory that is the canonical way to
enumerate a thread group has no contents.

**Why it matters beyond cosmetics.** `ps ax` reports N threads as N processes,
so any human or script counting processes over-counts by the thread factor —
seven-to-one for `llama-bench`. During this benchmark that directly caused a
misdiagnosis: a stale run and a fresh run appeared as fourteen `llama-bench`
"processes", and distinguishing "two processes with seven threads each" from
"fourteen runaway processes" was only possible by noticing that some pids were
lower than the shell that had launched the newer run. Anything that walks
`/proc/*/task` to find threads — a debugger, a profiler, a supervisor deciding
what to kill — sees nothing at all.

It also makes the orphan class in Issue 19 much harder to spot, which is how the
first set of llama.cpp numbers got contaminated: a run whose ssh channel had
died was still executing, and `ps` output offered no way to separate it from the
replacement run at a glance.

**Fix sketch**: `Tgid` should report the thread-group leader (the value
`CLONE_THREAD` already tracks internally — see `GIT_MISSING_SYSCALLS.md` for the
thread-group bookkeeping that exists), `Threads` should count the group, and
`/proc/<pid>/task/` should enumerate it. The first is the cheapest and fixes the
`ps` over-count on its own.

## Issue 22: cross-box memory isolation has never been verified

**Status: OPEN (verification task), filed 2026-08-19** during the same-TTBR0
context-switch work (the SGI switch now skips the `msr ttbr0_el1` +
`tlbi vmalle1` when the incoming thread's tables are already live —
`crates/akuma-exec/src/threading/mod.rs`).

Nobody has demonstrated that a process inside one box **cannot** read or write
memory belonging to a process in another box (or on the host side of the VM).
Isolation is assumed from the per-process page-table design — every process gets
its own L0 and user PTEs are `nG` — but there is no test that attacks it:

- probe another process's known VA ranges from a box and assert `SIGSEGV`, not
  data;
- fork/exec churn while probing, to catch stale-TLB windows (the exact class the
  switch-path change touches: all address spaces share ASID 0, so a *missed*
  flush on a cross-AS switch would surface as exactly this leak);
- shared-page edges: file-page-cache pages (`is_shareable_mapping`), CoW frames
  after fork, and `MAP_SHARED` mappings must only ever be shared by design,
  never by accident of frame reuse (see the PMM-poison / premature-free class in
  `COW_PILE_AUDIT.md`).

**Why filed now**: the switch fast path narrows the flush to cross-AS
transitions only. The safety argument (an equal TTBR0 is provably the same
address space, because the live-TTBR0 free gate blocks L0 reuse) is written down
at the skip site, but an adversarial in-VM test is the right way to pin it —
and no such test exists for the *old* behavior either.

## Issue 23: `sendfile(2)` is undispatched — nginx serves headers, then drops the connection

**Status: OPEN, found 2026-08-20** running the official `nginx:alpine` image in
a box while checking what `box run` does with real image entrypoints.

The good news first: `box run -d nginx-alpine` **works**. `/docker-entrypoint.sh`
runs, `exec "$@"` lands on `nginx -g daemon off;`, the master forks four workers,
and requests get logged. It is the response body that never arrives.

### Symptom

```
# wget -qO- http://127.0.0.1/
wget: connection closed prematurely
```

while the access log records a perfectly happy request:

```
10.0.2.15 - - [20/Aug/2026:19:07:08 +0000] "GET / HTTP/1.1" 200 0 "-" "Wget" "-"
                                                              ^ 200, zero bytes
```

and the error log says exactly what happened:

```
[alert] 81#15: *1 sendfile() failed (38: Function not implemented) while sending
        response to client, request: "GET / HTTP/1.1"
```

### Cause

`sendfile` (aarch64 nr 71) has no constant and no dispatcher arm — the whole
family is absent, so it falls to the `-ENOSYS` catch-all. nginx's stock config
has `sendfile on;`, so every static file gets its headers written and then the
connection dropped.

Note this is the *same syscall number* the Issue 13 re-test sweep saw
(`nr=71` x6 during a kernel build) and dismissed as background noise.

### Confirmed by A/B

One nginx, one file, one request, two server blocks differing only in the
directive:

| | result |
|---|---|
| `sendfile on;` (port 8080) | `wget: connection closed prematurely` |
| `sendfile off;` (port 8081) | `<!DOCTYPE html>` — serves fine |

A `location / { return 200 "..."; }` inline body also serves fine, so the
request path, the overlay root and the worker are all healthy.

### Next step, if picked up

A read/write loop between the two fds is enough — there is no zero-copy path to
preserve here. Linux's contract worth matching: the input fd must be seekable
(a regular file), the output fd may be a socket, `offset` non-NULL means read
from there and write the new position back *without* moving the input fd's file
position, and a short write is reported rather than retried. Per repo
convention the syscall change needs a boot-suite self-test in
`src/process_tests.rs`.

### Two smaller things found in the same session

- **`recvmsg() returned invalid ancillary data level 0 or type 0`**, logged by
  every nginx worker at startup. nginx's master<->worker channel passes fds over
  a socketpair with `SCM_RIGHTS`; Akuma produces no cmsg. nginx logs it as
  `[alert]` and carries on, so this is noise rather than breakage — but it means
  channel fd-passing does not work, and something that *depends* on it would
  fail silently.
- **`box run -d` leaks a zombie per container, and `box close` does not kill the
  container's primary process.** After `box close`, the entrypoint pid survives
  as `State: Z` with `PPid: 0`: `box run -d`'s parent has exited and nothing
  reparents orphans to init to reap them. No CPU is burned, but `ps` accumulates
  corpses, which compounds Issue 21's thread/process confusion.

## Issue 24: procfs leaked other boxes' processes — `ls /proc` and `/proc/<pid>/syscalls`

**Status: FIXED 2026-08-20.** Found while checking a report that `/proc/boxes`
did not respect the box namespace. It does — the report was wrong, and chasing
it is what turned this up.

### What was actually fine

From inside a container, `/proc/boxes` and `/proc/cores` are absent from the
listing and refuse to open, and `/proc/<host-pid>/status` is refused. Those
paths carried the box check in all four `ProcFilesystem` methods.

### What was not

```
# box run --rm --entrypoint /bin/sh nginx-alpine -c 'ls /proc; cat /proc/2/syscalls'
1  107  112  199  2  220  230  245  ...        <- every host pid
# pid=2                                        <- sshd's syscall trace, from a container
# TIMESTAMP_US       NR  DUR_US  RESULT
          17453936239  202       0  18446744073709551605
```

`/proc/1/syscalls` read the same way. Two independent defects, both around the
retained-syscall-log feature (`PROC_SYSCALL_LOG_ENABLED`):

1. **`read_dir` appended every pid with a retained log after its own box filter
   had already run.** The live-pid filter above it was correct, which is what
   made this hard to see — and `ps` looked right, because busybox enumerates and
   then reads each `stat`, and the foreign ones are refused, so it discarded them
   for the wrong reason.
2. **`<pid>/syscalls` is reachable through four methods and only one applied the
   rule** — `read_file`, which is the one a `read()` never reaches (reads land in
   `read_at`). `exists` and `metadata` had no check either, so `open()` and
   `stat()` also succeeded.

Underneath both, `process_exists` was a bare "is there such a pid" used at eight
sites as though it also answered "and may I see it", so `ls /proc/<host-pid>`
listed a host process's `fd`/`cmdline`/`status`/`stat` entries.

### Why the one check that existed still would not have been enough

It consulted the process table:

```rust
if current_box_id != 0
    && let Some(proc) = process::lookup_process_shared(pid)
        && proc.box_id != current_box_id { return Err(FsError::NotFound); }
```

A **retained log outlives its process** — that is the entire point of the
feature — so `lookup_process_shared` returns `None` for exactly the pids the
feature exists to serve, and the condition falls open. The fix records `box_id`
in the log entry itself (`src/syscall/log.rs`) and has `get_formatted` /
`list_pids_with_logs` take the viewer's box, so visibility is decided in one
place instead of four. `record` also resets an entry whose `box_id` changes,
so a container handed a recycled pid does not inherit the previous occupant's
trace.

`process_exists` became `process_visible(pid, viewer_box_id)`, which fails
**closed** for a pid the table cannot answer for.

### The general shape

This is the same class as Issue 4, one file over: **a `/proc` path is served by
four independent methods (`read_dir`, `read_at`, `exists`, `metadata`) and each
carries its own copy of every rule.** Issue 4 was a path missing from one of
them; this was a *rule* missing from three. Both were invisible from a host
shell, and both would have been caught by any test that probed from inside a box
— which is what Issue 22 says has never existed. `test_procfs_box_isolation`
(boot suite) is the first one, and it pairs every denial with the same probe run
from box 0, because a test that only asserts "denied" passes against a procfs
that answers nothing at all.

### Also fixed here

- **`box close` does not kill the container's primary process**, and orphans are
  never reaped: after `box close`, the entrypoint pid survives as `State: Z` with
  `PPid: 0`. No CPU is burned, but every `box run -d` leaks a zombie. Still OPEN.

## Issue 25: `fw_cfg`'s base address is a hardcoded VA, not a reading

**Status: OPEN** (raised 2026-08-21). Not a bug today — a design debt the
Firecracker port put a spotlight on. Filed after asking the narrower question
"should `src/fw_cfg.rs` live in `akuma-primitives::mmio` or `akuma-virtio`?",
where the answer turned out to be "neither, and the placement is not the
problem".

### Where it stands

`src/fw_cfg.rs` takes its window from a kernel constant:

```rust
const FW_CFG_BASE: usize = akuma_exec::mmu::DEV_FW_CFG_VA;
const AVAILABLE: bool = crate::platform::machine::FW_CFG_PA.is_some();
```

`FW_CFG_PA` is a per-platform literal — `Some(0x0902_0000)` for QEMU virt,
`None` for Firecracker — and `AVAILABLE` exists because getting it wrong is not
a graceful failure. On the first Firecracker boot `ramfb::init` wrote the
selector register on a machine that maps nothing there and took a data abort,
`EC=0x25` / `FAR=0x8000012008` — the `+0x08` in that address being what
identified it (`AKUMA_FIRECRACKER_KVM.md`). Reading an absent MMIO register
usually returns garbage and the code muddles through; here nothing was mapped at
all.

### Why placement is the wrong fix

- **Not `akuma-primitives::mmio`.** That module's own doc says it is "not an
  abstraction over device protocol" — it is a 132-line `MmioReg` newtype that
  moves one `unsafe` from every register access to a single construction. And
  `akuma-primitives` is the dependency-free leaf: a QEMU-specific driver there
  would push platform knowledge to the bottom of the graph where every crate
  inherits it. `fw_cfg.rs` being a *consumer* of `mmio` is the correct relation.
- **Not `akuma-virtio`.** `fw_cfg` contains zero virtio concepts — no virtqueue,
  no device id, no feature negotiation (grep returns 0). It is a pre-virtio QEMU
  port: write a big-endian `u16` key to `+0x08`, read bytes back from `+0x00`.
  Filing it there would make that crate's stated scope wrong and would drag QEMU
  platform specifics into a crate `akuma-net` also depends on. The one
  similarity — "a device at an MMIO address" — is what `MmioReg` already
  abstracts.
- **It has not earned a crate.** Crates here are "host-testable extracted
  crates"; `fw_cfg` has exactly one consumer (`src/ramfb.rs`), one platform, and
  since 2026-08-21 is compiled out on the other (`kernel_framebuffer`, build.rs).

### What to do instead

1. **Read the address from the FDT.** QEMU virt advertises the device:
   `fw-cfg@9020000`, `compatible = "qemu,fw-cfg-mmio"` — confirmed in the DTB
   dumped at `crates/akuma-firecracker/fixtures/qemu-virt-smp1.dtb`. Firecracker
   emits no such node, which is the same fact `FW_CFG_PA = None` states by hand.
   Reporting it from `crates/akuma-firecracker` makes `AVAILABLE` a consequence
   of the machine description rather than a literal kept in sync with one, which
   is the argument `docs/archive/FIRECRACKER_PORT.md` §5 makes for the GIC.
2. **Host-test the directory walk.** `find_file` reads a big-endian count and
   walks 64-byte entries — offset arithmetic over device-supplied data, the shape
   that most deserves a test. Taking a byte slice instead of reading registers
   directly makes it testable with a synthetic blob, needs no extraction, and is
   the refactor that would later *justify* a crate if one is ever wanted.

Both are small. Neither is urgent while Firecracker compiles the driver out and
QEMU's address has not moved in the lifetime of the project — which is precisely
why this is a note rather than a task.


## Issue 26: `[FUTEX-DUMP] table empty` + a QEMU `unhandled exception ec=0x20`, with no observed effect

**Status: OPEN — observed, not investigated** (reported 2026-08-25). Recorded
so the next person who sees these two lines has a prior, not because anything
was diagnosed. **No repro, no root cause, and no known consequence**: the run
that produced them was not reported as failing, and nothing downstream was
noticed to misbehave.

### What was seen

Two adjacent lines in the log:

```
[T5040.14] [FUTEX-DUMP] table empty
qemu-system-aarch64: 0x401e9dd8: unhandled exception ec=0x20
```

### What each line means

**Line 1 is ours and is benign on its own.** `[FUTEX-DUMP]` comes from
`futex_dump` (`src/syscall/sync.rs:504`), printed by the Thread-0 heartbeat
under `config::DEADLOCK_THREAD_DUMP_ENABLED` (`src/config.rs:269`, **`true` by
default**) once `>= 2` threads are `WAITING`. So the dump firing means only that
the heartbeat's threshold was crossed — a routine condition under build load —
not that anything is stuck.

`table empty` is the specific outcome, and it is the *informative* half. Per
that function's own doc comment, the whole point of the dump is to split a jam
into two cases: a waiter still queued at `(tgid, uaddr)` means no wake was
delivered to that key; a waiter queued **nowhere** means it was dequeued by a
wake that then failed to make it runnable — the defect is in the wake/scheduler
handoff, not the queueing. `table empty` is the strongest form of the second
case: the parked threads the heartbeat counted are not on any futex queue at
all. That is the signature the lost-wakeup work
(`SELFHOST_DEVBOX_SMOLTCP.md` "Open issue #2", and the `-j4` scheduler wakeup
bug fixed 2026-08-05) was chasing. It is equally consistent with the threads
being parked on something that is not a futex, which is why this is not by
itself evidence of a bug.

**Line 2 is QEMU's, not the kernel's.** The string does not appear anywhere in
`src/` or `crates/` (grep: 0 hits), and the `qemu-system-aarch64:` prefix is
QEMU's own `error_report` format. `ec=0x20` decodes per this repo's own table
(`src/exceptions.rs:2870` — "0x24/0x25 = data abort, 0x20/0x21 = instr abort")
as an **instruction abort taken from a lower exception level**, i.e. EL0 branched
somewhere it could not fetch from. `0x401e9dd8` is in the kernel's load range
(QEMU virt puts the image at `0x4000_0000`+), not a user VA — which is the part
that does not obviously fit "EL0 instruction abort" and is the first thing to
pin down.

### Why it is filed rather than fixed

The two lines are adjacent in the log but nothing establishes they are related.
Both are the *shape* of real bugs this repo has hit before — a lost wakeup
(fixed 2026-08-05) and a stale-`Process` entry-point abort (the RELR/N×
`INTERP_BASE` class, fixed 2026-08-06) — which is exactly why a silent
recurrence is worth a note.

### If you see it again

1. **Capture the surrounding `[THR-DUMP]` lines.** `futex_dump` prints next to
   `[THR-DUMP]`/`[PIPE-DUMP]`; the dump alone cannot tell "the waker never ran"
   from "the waker ran and published nothing" — the thread dump is what names
   the parked threads and their resume points.
2. **Resolve `0x401e9dd8` against the running kernel**, not a rebuilt one:
   `aarch64-none-elf-addr2line -f -e target/aarch64-unknown-none/release/akuma
   0x401e9dd8`. A different build's symbols are worse than none here.
3. **Do not treat it as a hang.** Per
   [`../runbooks/recover-wedged-vm.md`](../runbooks/recover-wedged-vm.md) and
   the Issue 3 sweep note above, gate "is it actually stuck" on an ssh
   round-trip rather than on console strings.


## Issue 27: `[Exception] Unknown from EL0 … delivering SIGILL` spam on every `cargo` start

**Status: OPEN — reported 2026-08-31, analysed from the log lines, NOT
reproduced in this session.** Everything below about the *mechanism* is read off
the ESR classes and this tree's own source; the claim that it is harmless is
**not** verified, because nobody has yet reported whether the `cargo clean` that
produced it succeeded. That is the one thing to capture next time.

### Symptom

Four lines, always on `cargo clean`, **even when the cache is empty and there is
nothing to delete**:

```
[Exception] Unknown from EL0: EC=0x0,  ISS=0x0 ELR=0x112b2b30 — delivering SIGILL
[Exception] Unknown from EL0: EC=0x1d, ISS=0x0 ELR=0x112b2b48 — delivering SIGILL
[Exception] Unknown from EL0: EC=0x1d, ISS=0x0 ELR=0x112b2b50 — delivering SIGILL
[Exception] Unknown from EL0: EC=0x0,  ISS=0x0 ELR=0x112b2c44 — delivering SIGILL
```

### Why "even with an empty cache" is the informative half of the report

It is what rules out the clean itself. These fire during **`cargo`'s process
startup**, before any work is chosen — so an empty cache changes nothing, and
the reproducer is really "start `cargo`", not "clean something". Expect the same
lines from any `cargo` subcommand; `cargo clean` is just the cheapest one to run.

### What the two EC values are

- **`EC=0x0`** — undefined instruction. Already understood: this is the class
  [`NIGHTLY_CARGO_HVF_SIGILL.md`](NIGHTLY_CARGO_HVF_SIGILL.md) root-caused as
  OpenSSL's `OPENSSL_cpuid_setup` armcaps probe executing `SM3SS1` (FEAT_SM3),
  which Apple Silicon lacks, at `ELR=0x112ac280`. **These ELRs sit ~27 KB from
  that address in the same load region** — suggestive of the same feature-probe
  machinery, not proof of the same routine.
- **`EC=0x1d`** — `0b011101`, *access to SME functionality trapped*. This EC is
  **not in `src/exceptions.rs`'s `esr` constant table**, so it lands in the `_ =>`
  catch-all and gets the same treatment. It is a second, distinct probe.

The interleaving of the two at strictly increasing ELRs (`b30 → b48 → b50 →
c44`) is the shape of a **probe cascade walking forward through a detection
routine** — which is what it looks like when SIGILL delivery is *working* and
each handler resumes past its instruction.

### This is not the kernel lying about CPU features

Checked, because "userspace executed an SME instruction" would be our bug if we
had advertised SME:

- `AARCH64_HWCAP` (`crates/akuma-elf/src/types.rs`) does **not** include
  `HWCAP_SVE` — the constant is defined but deliberately left out of the set.
- `AT_HWCAP2` is passed as **literal `0`** (`crates/akuma-elf/src/stack.rs:295`),
  and SME is an `AT_HWCAP2` bit.

So nothing we publish claims SME or SVE. Userspace is probing the instruction
directly instead of trusting `HWCAP2`, which is the documented OpenSSL/libgcc
pattern and is *supposed* to fault.

### So what, if anything, is the defect?

Most likely **only the logging**. `src/exceptions.rs`'s catch-all emits an
unconditional `safe_print!` before it even tries `try_deliver_signal`, so a
probe that is working exactly as designed still prints a scary line per probe.
An expected, handled SIGILL should not look like a crash in the console.

But that is the *benign* reading and it is unconfirmed. The alternative is that
one of these probes has **no handler registered**, in which case
`try_deliver_signal` returns false and the process takes a fatal SIGILL — the
pre-2026-08-06 failure mode, re-appearing for `EC=0x1d` instead of `EC=0x0`.
The console lines look identical in both cases, which is precisely why this
cannot be closed from the log alone.

### If you see it again — settle the one open question first

1. **Report whether the command succeeded.** `cargo clean; echo "rc=$?"`. That
   single number decides between "cosmetic log spam" and "Issue 27 is the SM3
   bug again, for SME". Everything else is secondary.
2. If `rc != 0`, this is a real regression of the
   [`NIGHTLY_CARGO_HVF_SIGILL.md`](NIGHTLY_CARGO_HVF_SIGILL.md) fix scoped to a
   different EC, and the fix shape is already known.
3. Resolve the ELRs against the **actual** `cargo` binary in the guest, not a
   host one: `addr2line -f -e $(command -v cargo) 0x112b2b30`, or read
   `/proc/<pid>/maps` to find which mapping `0x112b2xxx` falls in — the
   NIGHTLY doc's value came from exactly that step.
4. Note the accelerator. TCG (`-cpu max`) implements features HVF (`-cpu host`)
   does not, so `HVF=0` changing the line count is itself a datapoint — that
   asymmetry is what cracked the original.

### Fix sketch, if it turns out to be cosmetic

Demote the print: log at the point where delivery **fails**, not on entry, and
leave the successful-probe path silent (or behind a counter, the way
`SYNC_EC_EL0` already buckets EC). A per-probe `safe_print!` on a working path
is also console traffic on every process start.


## Issue 28: `box grab` does not work again

**Status: OPEN — reported by the user 2026-09-07, NOT reproduced in this
session.** Recorded so the next person starts from the right place rather than
rediscovering that it is broken. Nothing below is a measurement: the failure
*mode* has not been captured, so the first job is to get one.

"Again" is the operative word — `box grab` is a feature this tree has had
working before, so this is a regression, not a gap. Nobody has established when
it broke or against which kernel.

### What to capture first

The command prints one of a small set of distinguishable messages, and **which
one decides where to look**. Run it in a box that definitely has a live process
(`box open` something long-running first, then `box ps`):

```
~ # box grab <name>
```

| What it prints | Where the failure is |
|---|---|
| `box grab: target box not found` | `boxes.rs` lookup / `/proc` box enumeration — the userspace half, before any syscall |
| `box grab: no processes found in box` | box→pid enumeration, again userspace: the box exists but `box` cannot see its processes. Compare against Issue 24's procfs box filtering, which is the same question asked of `/proc` |
| `box grab: PID N is already attached` | `reattach_process_ext`'s `grabbed_by` check. A **stale** grabber is meant to self-correct (the check filters on the grabber still being alive), so this appearing on a fresh box means either that liveness filter or `lookup_process_shared` is answering wrong |
| `box grab: failed to reattach` | the syscall returned an error — one of the six `Err(&str)` arms in `reattach_process_ext` |
| `box: grabbing PID N` and then **nothing** | the syscall succeeded and the *channel* is the problem. This is the interesting case, and the most likely one |

That last case is where the machinery actually is. `sys_reattach` does two
things: it points the caller's `delegate_pid` at the target, and it moves the
caller's output `channel` onto the target `Process`. Two loops in the tree
re-resolve that channel on every iteration **specifically because a grab can
repoint it mid-read** — `crates/akuma-syscalls-glue/src/fs.rs:321` and
`crates/akuma-syscalls-glue/src/term.rs:486`, both with comments naming
`box grab`/`sys_reattach`. A grab that succeeds but shows no output is a defect
in that hand-off, and those two comments say where the previous one was.

### Where the code is

- `userspace/box/src/main.rs:285` — `cmd_grab`, including the `-d`/`--detach`
  take-over path and every message in the table above.
- `libakuma::reattach` (`userspace/libakuma/src/lib.rs:1980`) — syscall
  `REATTACH`, `(pid, force)`.
- `crates/akuma-syscalls-glue/src/container.rs:84` — `sys_reattach`, the
  boundary. The doc comment there records that *detaching* an existing grabber
  under `force` is this layer's job, not `reattach_process_ext`'s.
- `crates/akuma-exec/src/process/exec.rs:233` — `reattach_process_ext`: the
  hierarchy permission check, the `grabbed_by` liveness filter, and the
  `delegate_pid` + `channel` assignment.

### The most likely "again"

`box grab` has been broken in exactly this shape once before and the write-up
survives: [`REATTACH_STALE_CHANNEL_HANG.md`](REATTACH_STALE_CHANNEL_HANG.md),
fixed 2026-08-23. There, the grab *succeeded* — the target's output even
streamed through — but anything typed was never delivered, because `sys_read`'s
stdin loop and `sys_poll_input_event` each cached the process's
`Arc<ProcessChannel>` once before blocking and kept draining the abandoned old
one after `reattach` swapped in a new channel. The two "re-resolve every
iteration" comments cited above **are that fix**. Check they are still doing
what they say before looking anywhere else: a regression that reintroduces the
cache would reproduce this symptom exactly, and it is a two-line read.

### Adjacent, and worth ruling in or out

Issue 24 (procfs leaked other boxes' processes) changed what `/proc` shows per
box, and `box grab` with no explicit pid picks its target by *enumerating the
box's processes*. If that enumeration changed shape, `box grab <name>` breaks
while `box grab <name> <pid>` still works — which is a one-command
discrimination and worth running before anything else.

## Issue 29: `dmesg` is readable from inside a box — it should be gated to box 0

**Status: OPEN, raised 2026-09-07.** Not observed as a failure; raised as a
containment gap while reading the console ring for something else.

`dmesg` reads the kernel's console history ring (`akuma-dmesg`, shared by both
kernels since 2026-09-06). Inside a box that is the **host's** ring, not the
box's: every line the kernel has printed since boot, from every process on the
machine.

### Why that matters more here than it looks

The ring is not a tidy event log. It carries, routinely:

- process ids, thread ids and `comm` names for everything that has run —
  including whatever the operator was doing before the box started;
- kernel virtual and **physical** addresses, from the memory tracers, the fault
  paths and the `[BKL]`/`[SGI-S]` diagnostics. On a kernel without KASLR that is
  a map of where things live;
- paths, mount points and device names from the VFS and block layers;
- on a failing boot, the full `[Fault]`/panic context of *other* processes.

A box is supposed to be an isolation boundary (`docs/reference/subsystems/
containers.md`, `akuma-isolation`). Handing everything inside it a running
commentary on the host is **the same leak as Issue 24** — `ls /proc` showing
other boxes' processes — through a different door. That one was found and
fixed; this one is the same question asked of the console ring, and nothing has
been done about it.

### The shape of the fix

Gate it at the **`syslog(2)` decode**, not in the `dmesg` binary — the binary is
just a caller and a box can bring its own. `akuma_dmesg` already owns the action
decode, so the natural seam is: a caller not in box 0 gets `EPERM` for the read
actions, and an empty ring for the size actions.

Two decisions to make deliberately rather than by default:

- **`EPERM` or empty?** Linux answers `EPERM` when `dmesg_restrict` is set.
  Empty is friendlier to a script that pipes `dmesg` into a grep and does not
  check, and it is a lie. Prefer `EPERM`, which is what the caller can act on.
- **Per-box rings, later?** The honest end state is that a box sees *its own*
  kernel messages, not none. That needs the ring to be partitioned by box id,
  which is a bigger change than the gate — do the gate first, and leave this
  paragraph as the note that the gate is a floor, not the design.

### Where

- `crates/akuma-dmesg` — the ring and the `syslog(2)` action decode.
- The `syslog` dispatch arm on each kernel (`src/syscall/`, `crates/akuma-kernel-amd64/src/`).
- `akuma-isolation` / `boxlib` for "which box is this caller in".

## Background

- [`SOCKET_DELAYED_FIRST_BYTE_HANG.md`](SOCKET_DELAYED_FIRST_BYTE_HANG.md)
  — Issue 17's full investigation: the timing discrimination between direct
  Ollama and the logging proxy, everything ruled out, and the minimal-repro
  sketch.

- [`SSHD_CHANNEL_WINDOW_NEVER_ADJUSTED.md`](SSHD_CHANNEL_WINDOW_NEVER_ADJUSTED.md)
  — Issue 12's root cause: the missing `SSH_MSG_CHANNEL_WINDOW_ADJUST`, and why
  its 1 MiB limit coincided with `ProcessChannel::MAX_BUFFER_SIZE` so the two
  defects hid each other.
- `docs/archive/GIT_MISSING_SYSCALLS.md` — Issues 11-14, the CLONE_THREAD /
  sideband-demux-thread / `wait4` visibility bugs Issue 1's root cause most
  closely resembles (all previously FIXED; this may be a new gap in the same
  area, not a regression of those specific fixes).
- `docs/archive/GIT_CLONE_STALE_ITIMER_SIGALRM.md` — the two `ITIMER_REAL`
  bugs found and fixed 2026-08-11 while re-verifying Issue 1; a different
  shape of bug than the pipe-deadlock theory above.
- `docs/runbooks/debug-devbox.md`, `docs/runbooks/debug-network.md` —
  general devbox/network triage; `docs/README.md`'s symptom matrix routes
  "`git clone` hangs or wedges" there, with a row added pointing here too.
- `docs/archive/MINIMAL_DEV_BUSYBOX_APPLETS.md` — the curated minimal applet
  set for a stable dev environment, with Tier 1 + Tier 2 verified 2026-08-12
  on a `release-smp-shared` build (49/54 pass; three new bugs found —
  `utimensat` hardcoded to 0, `getgroups` undispatched, missing `/etc/passwd`
  on the devbox overlay). Its procfs/sysfs cluster inventory extends Issue 4's
  "`read_at` whitelist" class of bug to the whole `/proc` + `/sys` surface,
  and Issue 5's "missing applet symlinks" is the image-build side of the same
  "what does a dev expect to find operational" question.
- `userspace/sshd/docs/OPTIONAL_PARALLELISM.md` — Issue 2's circumstantial
  link: sshd's single-process, single-threaded, cooperative-poll-loop
  architecture (not a bug in itself, a documented design tradeoff) as the
  plausible reason core 1 stayed busy long enough to produce a 94-second BKL
  stall, without proof sshd is the specific lock holder in this instance.
- `crates/akuma-exec/src/sync.rs` — `KernelLock`, `log_kernel_lock_stuck`
  (the `[BKL] stuck` print site, confirms `owner=`/`waiter=` are core IDs).
- `src/syscall/term.rs` — the blocking-stdin-read-with-timeout loop where the
  watchdog pinpointed the stall (line 432).
- `src/console.rs` — Issue 3's `emit()` chokepoint (no cross-core lock around
  the UART MMIO write loop).
