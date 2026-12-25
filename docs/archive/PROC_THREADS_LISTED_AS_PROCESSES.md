# `top` showed every thread as a process, and the process as idle (2026-12-25)

Closes the `top` half of `proposals/FUTURE_WORK.md` O2. Both main kernels (the renderers are `akuma-procfs`,
the kernel side `akuma-vfs-glue/src/proc.rs`); the wasm kernel only gained the new `ProcStat` field.

## Symptom

A process with three spinning threads (`c_stress`-style `spin3`: three busy-loop threads, one sleeper, the
leader in `pause`) on 4 cores:

- Linux `top`: one row, `spin3`, 300% (procps) — busybox `top` reports it as 75% of the machine.
- Akuma busybox `top`: four `spin3` rows — three at 25% each and the leader at 0% — and `ps`'s `TIME` for the
  leader near zero. Every process's `STAT` read `R`, sleeping or not.

On a box whose package power stayed high, nothing named the culprit (the original O2 report).

## Cause

1. The `/proc` root listed every process-table row, and on Akuma each `CLONE_THREAD` thread is its own row. Linux
   lists only thread-group leaders.
2. A leader's `stat` reported its own thread slot's CPU time and a hard-coded `num_threads` of 1 (and `status`
   `Threads: 1`).
3. `State` came from the process state, which says only "not exited"; a thread blocked in a syscall is `WAITING`
   in the scheduler, which nothing consulted.

## Fix

- `akuma_procfs::tree::listed_at_root`: the root lists a row if it leads its group, or if its leader has no row
  left (a group that outlived its leader stays visible). Threads stay listed under `<tgid>/task/` and resolvable
  as `<tid>/`.
- `ProcStat::num_threads`, rendered in `stat` field 20 and `status`'s `Threads:` (never below 1).
- `proc_stat_of`: a leader reports `group_cpu_time_us(tgid)` and `1 + live_group_threads(tgid)`; a non-leader row
  is the thread alone; `S` when the row's thread is `WAITING`.

Pinned divergence: `<tgid>/task/<tgid>/stat` reads the group, not the leader thread, because the tree folds it to
`<tgid>/stat` before the renderer sees it.

## Verification

Host: `the_root_lists_leaders_not_threads`, `a_thread_whose_leader_row_is_gone_is_still_listed`,
`stat_and_status_report_the_thread_count` (akuma-procfs 50 passed). KVM amd64, SMP=4: the root lists no thread
ids; `/proc/<spin3>/stat` utime 903 = the three threads' 301 + 301 + 300, field 20 = 5, `Threads: 5`; busybox
`top` shows one `spin3` row at 75% and every sleeper as `S`; `ps` shows 0:12. amd64 boot suite 858/0, AArch64 boot
suite 302 passed, none failed.

## Still open

herd's half of O2 (log a reparented child that burns CPU), and CPU of threads that already exited is not kept on
the group's total (`group_cpu_time_us` sums live rows only).
