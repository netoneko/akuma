# A woken thread's own core was never told (amd64, 2026-12-23)

Two latency bugs in the amd64 kernel's wake path, found while chasing OpenBSD's slow boot under QEMU on
Akuma's `/dev/kvm` (`QEMU_KVM_ACCEL.md` § 6), where QEMU's vCPU thread is pinned to a reserved core
(`kvmcores=8,10`). Both had one cause: a thread made READY on one core while its own core stayed halted.

## Symptom

`wakelat CORE` (`userspace/probes/amd64/wakelat/`) on the yoga7 (Ryzen AI 7 445, entry 17,
`kvmcores=8,10`, `deadline_bsp=1` from `powersaved`):

| | core 1 | core 3 | core 8 |
|---|---|---|---|
| 1 ms `usleep`, overshoot (mean) | 8.2 ms | 8.9 ms | 9.0 ms |
| eventfd wake from core 0 (mean) | 0.04 ms | 0.03 ms | 6.8 ms |

With `deadline_bsp=0` the sleep went to 5.5 ms on core 1 and stayed at 9.0 ms on core 8. Linux on the same
machine: 0.06 ms and 0.01 ms.

## Cause

`wakelat` pins its threads, as QEMU pins a vCPU thread to its `kvmcores=` core. A pinned thread can run
on one core only.

1. **Event wakes.** `ThreadWaker::wake` (`akuma-threading`) does the `WAITING -> READY` CAS, then calls
   two runtime hooks: `trigger_sgi`, which amd64 maps to `smp::kick_halted_core`, and
   `wake_core(last_core)`, which amd64 left as a no-op. `kick_halted_core` interrupts the *first*
   halted core it finds. That core scans, finds a thread it may not run, and halts again. The
   thread's own core ran it at its next tick. The reserved cores came last in the scan, and an
   ordinary core was often the one that got the IPI, so this showed most on core 8.
2. **Deadlines.** The one-shot timer for the earliest parked deadline (`lapic::arm_deadline`) fires on
   some core. Under `deadline_bsp=1` that is only core 0; otherwise it is every core. That core's
   scheduler runs `wake_pass`, which marks the sleeper READY and does nothing else. The sleeper's
   halted core then waited for its own tick. With every core armed, the sleeper's core sometimes
   ran the pass itself, which is why `deadline_bsp=0` halved the mean rather than fixing it. The idle
   loop's `deadline_bsp` branch only kicked a halted core when one pass readied *more than one*
   sleeper, and even then the first halted core, not the sleeper's.

## Fix

- `smp::kick_if_halted(cpu)`: interrupt core `cpu` with the wake IPI if, and only if, it announced a
  halt. It uses the same claim CAS on `HALTED` as `kick_halted_core`, so two wakers do not both send.
  amd64's `wake_core` hook now calls it with the thread's `LAST_CORE`. `kick_halted_core` stays for
  unpinned threads that any core can take.
- `wake_pass` calls `wake_core(LAST_CORE[tid])` for every sleeper it readies, behind
  `akuma_threading::set_deadline_wake_kicks`. amd64 turns it on in `sched::init`. It is off by default
  because AArch64's `wake_core` (`akuma-entry/src/smp_shared.rs`) sends an SGI whether or not the core
  is idle, and that kernel was not measured with it. Only the amd64 kernel's `sched::init` sets the
  switch, so every other kernel that links `akuma-threading` behaves as before.

## Verified

Same box and boot entry, new kernel:

| | core 1 | core 3 | core 8 |
|---|---|---|---|
| 1 ms sleep, `deadline_bsp=1` | 0.15 ms | 0.13 ms | 0.15 ms |
| 1 ms sleep, `deadline_bsp=0` | 0.15 ms | | 0.14 ms |
| eventfd wake | 0.02 ms | 0.03 ms | 0.03 ms |

The worst cases (about 2 ms) are single samples. Checks run: `akuma-threading` host tests,
`clippy` on the amd64 kernel (`headless,kvm,no-tests`), `check_unsafe_budget` and
`check_stack_frames`, and `premerge_build.sh --fast`.

## Open

- AArch64 keeps the old behaviour: its `wake_core` is unconditional and the switch is off. Measure it
  (`wakelat` is C and builds for aarch64 musl) before turning it on there.
- A thread busy in ring 3 on its core still sees a wake at that core's next tick. Only a halted core is
  interrupted. That is the intended trade: preempting a running thread is not what a wake is for.

## Background

- `QEMU_KVM_ACCEL.md` § 6: where it was found, and the vCPU idle kick that was the first symptom.
- `docs/reference/subsystems/scheduler.md` § Blocking & wait/wake: the rule.
