# amd64: every process exit leaked 2 KiB of kernel heap

**Status:** fixed 2026-12-25 (`crates/akuma-kernel-amd64/src/usermode.rs`, `exit_teardown`). amd64 only; AArch64 never
leaked.

## Symptom

The SMP stress gate for `anonfault=1 filefault=1` (KVM on the workstation, SMP=8, 12 GB) hung its third probe run.
The serial log ended in:

```
[ALLOC FAIL] requested=2048 heap_total=1024MB heap_used=866MB (84%) peak=875MB allocs=116951678
[OOM] allocation of 2048 bytes failed
```

with four `fpcpoison` children parked for 440 s and 2.6 M of 3.1 M physical pages free. The kernel's own 1 GiB heap,
not RAM, had run out. The `[HEAP]` growth line had climbed steadily from 13 MB to 866 MB across the session.

## Narrowing

Each step on a fresh boot of the same image, heap read from the `[HEAP]` milestones:

| test | heap |
|---|---|
| `cat` the 1.1 GB model five times (switches off) | 13 → 260 MB, then flat: the ext2 block cache reaching its cap, not a leak |
| 60 s of `while :; do /bin/true; done` (switches off) | 260 → 363 MB |
| `fpcpoison`, 5 rounds | +41 MB (it forks too) |
| Sol's `akuma-baseline`, built before the day's fault work, 17 655 iterations in 60 s | <13 → 75 MB, then → 135 MB in a partial second minute |

So process creation and exit leaked, the fault switches were cleared, and the leak predated the day's work.

`akuma-alloc`'s `leak-instr` live histogram (wired into the amd64 30 s sweep for this hunt) over 90 s and 48 082 loop
iterations: the 1025-2048 B class went 77 → 96 240 live objects (+192 MB), every other class +6 MB together. The
same loop under `forkloop` on AArch64 (TCG, 2 000 fork/execs) left that class at 4 objects: amd64 only.

The chain attribution (an `rbp` walk added beside the AArch64 `x29` walk, frame pointers forced) put every one of
75 263 live objects on one chain, `allocs == live`:

```
#0 akuma_kernel_amd64::usermode::run_process
#1 akuma_kernel_amd64::usermode::enter_ring3
#2 akuma_exec::process::Process::run
#3 akuma_exec::process::entry_point_trampoline
```

and the call before `#0`'s return address was `talc_alloc(align 4, 0x800)`: a `Vec<Pid>` of 512 entries.

## Cause

`run_process` is `-> !`. It ends in `crate::sched::finish()`, which never returns, so **no local alive at that call
is ever dropped**. One of them was `group_members`, the thread group's pids captured for `finish_process`'s
reparenting, from `akuma_exec::process::collect_pids`.

- **2026-11-12, `1bf9f4e7`** (one-exit step 3) made `run_process` diverge with `group_members` still live at
  `finish`. `collect_pids` then built a right-sized `Vec`, so the leak was a few bytes a process.
- **2026-12-08, `9794bd28`** (process table at 512 slots) made `collect_pids` reserve `MAX_PROCESSES` up front, which
  is right for its lock discipline and turned the same leak into **2 048 bytes per process exit**.

Two reasonable changes, each correct on its own terms. Every amd64 kernel since 2026-12-08 runs out of kernel heap
after ~500 000 process exits: a long self-hosted build or a day of an agent running a shell command a turn.

The loop's "two objects per iteration" was two processes per iteration: `$(date +%s)` and `/bin/true`.

## Fix

The exit work that holds locals moved into `fn exit_teardown(status)`, called from `run_process` before
`drain_retired_if_requested` and `finish`, so everything it makes is dropped on its return. The comment at the call
says new exit work goes inside it. The other locals live at `finish` (`status`, `forked_child`, `detached`) are
plain values.

## Verification

Same instrumented kernel with the fix, same 60 s loop: 47 242 iterations (~94 000 process exits), and the
1025-2048 B class stayed at 9 objects / 15 KB across four sweeps (it had gained 75 000 objects without the fix).

## Still open

- The stress gate for `anonfault`/`filefault` has to be rerun on a fixed kernel: `fpcpoison` rounds 2 and 3 never
  finished because of this leak, not because of the switches.
- Nothing catches a per-process heap leak automatically. A boot self-test that spawns a few hundred processes and
  compares `allocated_bytes` before and after would have caught both commits.
- `run_process` is not the only `-> !` function in the tree that does work before diverging; the others were not
  audited.

## Aside: we have seen this before (the Java days)

Found the way a slow leak was found on a JVM in 2005-2006: `jmap -histo` twice, minutes apart, diff the counts, and
the class that went from 77 instances to 96 240 is the leak. Then `-XX:+HeapDumpOnOutOfMemoryError` and an
afternoon in a heap analyzer to find who allocated it; the frame-pointer chain did that part here. The kernel can
only bucket by size, not by class, which is why the AArch64 chain walk got an amd64 twin.

The shape is the old one too. `java.lang.OutOfMemoryError: PermGen space` after enough webapp redeploys: each
reload leaked a classloader through one stray reference (a `ThreadLocal` on a pooled thread, a JDBC driver left in
`DriverManager`, a listener never unregistered). OSGi (the Open Services Gateway initiative, from home gateways and
car telematics, under Eclipse since 3.0 as Equinox) made it a way of life, since every bundle was a classloader that
could be stopped and updated live. A small thing lost per lifecycle, harmless until enough cycles: a dead bundle per
hot update there, 2 KiB per process exit here.

## Background

- `docs/archive/IDLE_TICK_BKL_CONVOY.md`: the `anonfault`/`filefault` work whose stress gate exposed this.
- `docs/archive/SELFHOST_KERNEL_HEAP_LEAK.md`: the earlier heap-leak hunt that built `leak-instr`.
- `crates/akuma-alloc/Cargo.toml` (`leak-instr`): the histogram and chain attribution, now on both architectures.
