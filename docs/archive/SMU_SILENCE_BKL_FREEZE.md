# A silent GPU power firmware froze the yoga7 (2026-12-28)

**Symptom.** Right after a boot the touchpad lagged badly. `dmesg` filled with `[BKL] stuck: owner=N … tag=64`, each run
ending in `[amdgpu] metrics transfer: no answer`.

**Cause, two parts.**

1. `gpu psp ring; gpu psp load; gpu queue; gpu gart` ran twice in one boot. The second `gpu psp load` reported success, and
   after it the power firmware (SMU) answered no message until the next reboot.
2. `powersaved` asks for the SMU's metrics every few seconds by writing to `/dev/power`. `akuma_amdgpu::Mailbox` polls 2 s
   for the previous answer and 2 s for the new one, and the whole write ran under the big kernel lock. Every other core's
   kernel entry waited behind it.

**Fix.**

- `drivers::with_gpu_power` is the one way into the GPU power driver, and it drops the big lock around the call. The
  driver's `MAILBOX` lock is never waited for with the big lock held.
- A message without an answer silences `smu_raw` and `smu_metrics` for 60 s (`amdgpu.rs`, `SILENT_US`): they fail at once.
- `gpu psp load` refuses when the graphics firmware already runs. `gpu up` does the whole start-up, only what is missing,
  and is safe to repeat.

**Verified on the yoga7.** `gpu up` twice: the second says `up already`; `gpu psp load` after it is refused; the SMU still
answers; no `[BKL] stuck` line after boot. **Not tested:** the 60 s silence and the lock-free wait against an SMU that is
really silent, because that needs the fault on purpose and a reboot after it.

## Found in the same session

- `top` and `ps` showed 0 memory for every process: `/proc/<pid>/stat` and `status` printed constants while `statm` had the
  numbers. `vsize`, `rss`, `VmSize` and `VmRSS` are now `statm`'s.
- Five `box` manifest tests failed on an amd64 host: they expect the arm64 entry and asked for the host's.
- Open: a blocking `accept` or `recv` costs about 23 % of a core while idle (`proposals/FUTURE_WORK.md`).
