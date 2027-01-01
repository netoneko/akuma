# Akuma 0.0.11: release notes (draft)

*Prepared 2027-01-01 on branch `prepare-0.0.11`. Everything since tag `v0.0.10` (2026-12-09). The tag and the GitHub
release are made by hand, after the gate. Each line links the record that holds the evidence.*

**One line:** the GPU computes, a laptop idles at half the power, other systems boot in boxes, and about 160 bugs fewer.

## New

- **GPU compute on the yoga7's Radeon 840M**: a userspace driver and HIP runtime, `/dev/gpu0`, llama.cpp on it
  ([log](AMDGPU_DRIVER_LOG.md), [launch path](AMDGPU_LAUNCH_PATH_HANGS.md)).
- **Other systems as VM boxes**: Linux, NetBSD, FreeBSD and OpenBSD ([record](YOGA7_VM_BOXES.md)); QEMU with `-accel kvm`
  on Akuma's own `/dev/kvm` ([record](QEMU_KVM_ACCEL.md)).
- **Bluetooth** headphones and an A2DP sink on the yoga7 ([record](AKUMA_BLUETOOTH.md)), sound mixing for several
  programs ([record](OSS_VMIX_CLEANROOM.md)), a virtio microphone ([record](AKUMA_MICROPHONE.md)).
- **Power**: the yoga7's idle draw went from 9.9 to 5.0 W ([experiment](POWER_EXPERIMENT_YOGA7.md)).
- **EC2**: Denver and Taoxichuan boot as AMIs with the ENA driver ([log](AKUMA_KERNEL_AMIS.md)).
- **Boxes**: a herd inside a box, per-box options and `uname`, output over ssh ([field test](BOX_FIELD_TEST_OOFBOX.md)).
- **Browsers**: Servo on the Boa engine in the kiosk ([record](SERVO_ON_BOA_AKUMA.md)).
- Named pipes ([record](AKUMA_NAMED_PIPES.md)), ping and `/proc/net` ([record](AKUMA_PING_AND_PROC_NET.md)), AVX-512 state
  ([record](AMD64_AVX512_STATE.md)), core-aware scheduling ([record](AKUMA_SCHED_CORE_AWARE.md)).

## Fixed, the ones a user would notice

- The page cache never gave memory back on amd64 ([record](FPCACHE_NEVER_SHRANK_AMD64.md)).
- Kernel stacks have guard pages: an overflow names itself and no longer resets the machine without a word
  ([record](KERNEL_STACK_GUARD_PAGES.md)).
- Downloads were held to 0.22 MB/s by a 16 KiB window ([record](TCP_RECEIVE_WINDOW_16K.md)); wifi drops and stalls
  ([drops](WIFI_DROPS_TRACE.md), [receive](WIFI_RX_STALL.md)).
- Small file writes cost a device flush each ([record](EXT2_SYNC_WRITE_COST.md)).
- Paths through linked directories ([record](SYMLINKED_DIRECTORY_PATHS.md)) and through regular files
  ([record](PATH_THROUGH_A_FILE_ENOENT.md)).
- `SA_RESTART`, `select` as a sleep, `exit_group`, `SIGCHLD` ([signals](SIGNAL_RESTART_AND_ENTRY_EINTR.md),
  [select](SELECT_NFDS0_NO_SLEEP.md), [exit](AMD64_EXIT_GROUP_MEMBERS_LEAK.md), [wait](SIGCHLD_WAIT_MASK_WAKE.md)).

The bug list counts 1,923 fixes, 1,762 at `v0.0.10` ([list](BUG_FIX_LIST.md)).

## Know before you upgrade

- `uname -r` is `6.6.6-akuma-0.0.11`.
- `statfs` refuses a path that does not exist; it used to answer for the mount.
- Known open problems are in [`FUTURE_WORK.md`](../../proposals/FUTURE_WORK.md).
