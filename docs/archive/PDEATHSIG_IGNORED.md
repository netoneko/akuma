# `PR_SET_PDEATHSIG` was accepted and ignored: glycin loaders outlived the kiosk

**2026-12-08, yoga7 (amd64).**

## Symptom

After the Firefox kiosk exited, `ps` showed one `bwrap` + `glycin-image-rs` pair per kiosk run since boot, three by
the evening. glycin starts each image loader under `bwrap --die-with-parent`, so each should have died with its
kiosk.

## Cause

`--die-with-parent` is `prctl(PR_SET_PDEATHSIG, SIGKILL)`. Glue's `sys_prctl` answered `PR_SET_PDEATHSIG` with 0 and
stored nothing, and `PR_GET_PDEATHSIG` always reported 0. Nothing ever sent the signal.

## Fix

- `Process::pdeathsig` (`akuma-exec`): 0 in a fresh process and in a `fork` child, kept across `execve`.
- `prctl(PR_SET_PDEATHSIG, sig)` stores it (`EINVAL` above 64); `PR_GET_PDEATHSIG` returns it.
- `reparent_children_to` pends it to each child it moves, through `pend_signal_to_group` (what `kill(2)` uses), after
  the move.

It fires when the parent process exits, not when the creating thread does (Linux's per-thread rule is a known trap:
a loader started from a short-lived worker thread dies with that thread). Glue reparents the whole group at
`exit_group`, and the AArch64 kill path does the same.

## Verified

A static probe (`pdeath.c`, same binary on the Linux host and on Akuma under KVM), all PASS on both:
`PR_GET_PDEATHSIG` returns the value set; a fork child reads 0; `SIGUSR1` reaches a handler at the parent's exit and
`getppid` there is no longer the dead parent (1 on Akuma); with `SIGKILL` the child is gone; `PR_SET_PDEATHSIG, 65`
is `EINVAL`. amd64 boot suite 774/0. `scripts/bwrap_suite.py` against a KVM guest: 1 pass, 10 fail, 1 skip, the same
on the kernel before this change (`bwrap: Can't open source /: Function not implemented`), so unrelated and open.

## Still open

- The `bwrap_suite.py` failures above.
- Kernels affected: every kernel that links glue's `sys_prctl` and `akuma-exec` (akuma on both architectures,
  taoxichuan, shanghai, denver).
