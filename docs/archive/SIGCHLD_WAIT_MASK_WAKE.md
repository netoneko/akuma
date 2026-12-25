# SIGCHLD lost across a temporary wait mask

2026-12-25. Shared glue, main amd64 and AArch64 kernels.

## Symptom

On the yoga7 amd64 laptop, a native llama.cpp `cmake --build -j 12` stopped
making progress for minutes. GNU make slept in `pselect6` with four zombie
children; its counters included `wait4=32 clone=20 pselect6=12`. Manually
sending SIGCHLD made it reap immediately. Repeating that every two seconds
let the build finish in 394 seconds. These are the hardware observations
reported with the task; this change was tested locally under QEMU.

## Cause

Make blocks SIGCHLD normally, installs a handler, and supplies a mask that
unblocks SIGCHLD during `pselect6`. Shared glue discarded that argument. It
also discarded `ppoll` and `epoll_pwait` masks. The amd64 main kernel's
`Pselect6`/`EpollPwait` dispatch goes directly to glue; `Ppoll` goes through
`fd::call` and glue-amd64's forwarding table to the same glue implementation.
AArch64 uses glue directly too. There was no architecture-specific working
implementation hidden behind the ignored argument.

`publish_child_exit` published the zombie before `raise_sigchld_for_parent`
pended SIGCHLD, as required. The pending path already woke the target, but
the wait loop still saw SIGCHLD blocked and parked again. Adding an
unconditional interrupt flag to child exits would have hidden the missing
mask while breaking unrelated blocked syscalls.

The contrasting `kill` path raised that flag even for a caught signal whose
target blocked it. This explained the manual workaround, and was a separate
violation of the same mask rule: an explicit blocked SIGCHLD could interrupt
a pipe read despite having no deliverable handler.

## Fix

1. Decode pselect6's two-word sigset descriptor and the direct ppoll/epoll
   pointer/length in `akuma-syscalls-poll::sigmask`. Validate length 8 only
   for non-null sigsets; keep all user copies in glue.
2. Reuse sigsuspend's saved-mask slot. Glue installs the temporary mask for
   the whole wait. `akuma-syscalls-signal::WaitMask` decides whether to
   restore immediately or defer until delivery. On EINTR with a deliverable
   signal, preserve the temporary mask through handler entry and save the
   original mask in the frame for sigreturn. AArch64's normal syscall-return
   epilogue now restores a leftover saved mask when no handler entered,
   matching amd64's existing epilogue.
3. Reuse `akuma-syscalls-signal::next_deliverable` in threading's pending
   path to wake only under the effective mask. No unconditional interrupt
   flag is added to SIGCHLD. Process-directed signals check the mask before
   setting their existing unconditional flag too.

The decision/wire functions and effects add no allocation: two copied words,
integer mask state, existing per-thread atomic slots, and an inline closure.
No new unsafe code, console output or allocation-backed logging is involved.
The existing `akuma-net-yarn` wait machine and park/wake handshake are reused.

## Verification

`userspace/probes/sigchld_wait.c` uses the documented raw syscall ABI and is
built with static musl for each architecture. It checks child exit after
50 ms, no-fd/no-timeout waits, signals pending before entry, SA_RESTART,
300 ms blocked waits, the inverse mask change, error-path restoration, and
ordinary blocked pipe reads with child-generated and explicitly sent SIGCHLD.
The two-second SIGALRM watchdog turns a lost indefinite wait into a failure.

| Environment | Before | After |
|---|---|---|
| Real Linux, amd64 static musl | Probe control: all 19 cases pass | same binary/control |
| Akuma amd64, QEMU/KVM, 4 vCPUs, headless | 9/14 core cases fail; unblocked waits need watchdog, inverse masks interrupt incorrectly | all 19 cases pass |
| Akuma AArch64, QEMU/TCG, 4 vCPUs | same 9/14 core failures | all 19 cases pass |

The expanded amd64 baseline fails 10/19: its additional failure is the
explicit blocked SIGCHLD interrupting the pipe read. The read checks use the
returned byte and handler count, not a minimum latency: AArch64's emulated
short sleeps can round down while fork/scheduling already advances the writer.

In the fixed guests, child-during-wait returns EINTR with the handler run in
about 50 ms; already-pending delivery is immediate. Blocked waits last about
300 ms. Both ordinary pipe reads return their byte without EINTR or handler
delivery. Host tests cover descriptor validation, mask/deferred restoration
decisions, and the actual pending/waker state transition for blocked and
unblocked SIGCHLD.

Validation: host tests and clippy for all six changed crates; kernel clippy
for amd64 headless and AArch64; `scripts/premerge_build.sh --fast` passes all
nine builds. The first build pass lacked the Spleen font submodule; initializing
the existing pinned submodule made the matrix green. Readiness uses
`scripts/vm_ready.py`'s SSH round trip; only task-owned QEMU PIDs are stopped.
The repository-wide pre-commit clippy, platform checks and host tests also pass.

## Still open

GNU make was absent from the amd64 test disk (`command -v make`/`gmake` and
the usual executable paths were empty), so the optional many-tiny-jobs `-j8`
exercise and the real laptop llama.cpp build were not rerun. `cargo run --release`
was attempted but its runner refuses the default 4193 KiB AArch64 image at
its 4 MiB ceiling (the baseline is also over the ceiling). The same built flat
image was booted directly with the runner's QEMU virt/MMIO layout instead.
AArch64 uses TCG on this amd64 host. Its existing boot timing checks can fail under emulation;
the userspace probe is the signal regression criterion.

## Background

- [pselect(2)](https://man7.org/linux/man-pages/man2/pselect.2.html), including
  the raw pselect6 argument descriptor.
- [poll(2)](https://man7.org/linux/man-pages/man2/poll.2.html),
  [epoll_wait(2)](https://man7.org/linux/man-pages/man2/epoll_wait.2.html),
  [sigsuspend(2)](https://man7.org/linux/man-pages/man2/sigsuspend.2.html).
- [Current wait-mask rule](../reference/subsystems/syscalls/poll.md#temporary-signal-masks).
- [SIGCHLD delivery ordering](SIGCHLD_DELIVERY_FIX.md).
- [Signal restart and syscall-entry EINTR](SIGNAL_RESTART_AND_ENTRY_EINTR.md).

No GPL/LGPL source or BSD implementation source was consulted.
