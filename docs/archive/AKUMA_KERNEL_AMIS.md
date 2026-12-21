# Akuma kernel AMIs experiment log

[Proposal](../../proposals/AKUMA_KERNEL_AMIS.md) · AWS test stack
`../akuma-terraform/akuma-ami-lab/` at Terraform repo commit `817ed53`.

## Experiment conditions

- Use `git commit --no-verify` for experiment commits for the duration of the
  experiment. Record verification results in this log.
- The KVM check will run outside the single-charge experiment. The operator
  will report the result separately. Exclude its time and energy from the
  battery totals here.

## Charge 1 · 2026-12-21 UTC

Starting repository revision `46b7e83b`. The host is amd64 Akuma. The first
timed battery sample was taken during research, with AC disconnected and the
embedded-controller gauge reporting 97% and a 70 Wh full capacity. Elapsed
times below begin at that sample and omit research that preceded it.

| UTC | Elapsed | Battery energy | Gauge power | Evidence |
| --- | ---: | ---: | ---: | --- |
| 00:35:07 | 0:00 | 67.650 Wh | 6.954 W | `/proc/power` showed a valid discharging battery. |
| 00:36:00 | 0:53 | 67.540 Wh | 8.094 W | Read-only EC2 query in `us-east-1` confirmed UEFI, 512 MiB and required ENA/NVMe for `t3.nano`, `t3a.nano` and `t4g.nano`. |
| 00:38:27 | 3:20 | 67.190 Wh | 9.183 W | Proposal and isolated serial lab drafted. The default AWS credentials resolve to a different account. The sandbox wrapper could not find its default profile. |
| 00:38:54 | 3:47 | 67.120 Wh | 9.536 W | Existing AWS overlay unit suite passed all three tests, including IMDSv2 key installation. |
| 00:42:49 | 7:42 | 66.440 Wh | 11.713 W | OpenTofu 1.13.11 formatting and validation passed. One offline mocked plan passed assertions for the snapshot-backed UEFI AMI and isolated nano settings. |

The first 7:42 used 1.210 Wh by gauge difference. The research host has AWS CLI
and OpenTofu. QEMU x86, OVMF/GRUB tooling and a current amd64 kernel artifact
still need to be staged or obtained on a build host for the local disk boot.
No AWS resources were created in this session.

## Acceptance ledger

| Milestone | Result | Evidence to retain |
| --- | --- | --- |
| Instance profile and boot plan | Confirmed | Instance-type API response and repository boot entry points |
| OpenTofu stack validation | Passed offline | Provider schema and mocked AMI and instance plan |
| KVM check | Pending outside the experiment | Operator's result |
| Firmware boot of the raw image in QEMU | Pending | Disk checksum and three serial markers |
| First EC2 GRUB, Akuma and init output | Pending | Snapshot, AMI and instance IDs, console transcript and UTC stamps |
| Fresh-launch repeat | Pending | New instance ID with the same markers |
| Persistent NVMe root | Pending | Mount source and a file surviving reboot |
| ENA port, DHCP and packet I/O | Pending | Driver revision, PCI/DMA logs and traffic result |
| IMDSv2 launch key and user data | Pending | Key acceptance/rejection and benign script marker |
| Second kernel via the same builder | Pending | Second manifest, image checksum and boot transcript |

The driver plan uses Amazon's FreeBSD ENA code as the porting source.
The ecosystem demo's herd-managed `eco-bootstrap` supplies the existing
shell user-data path to adapt after networking is up.

## Recording the rest of the charge

At the start and end of each attempt, log UTC, monotonic elapsed time,
AC state, remaining Wh and charge percent. On Akuma use `/proc/power`.
On Linux use the battery's `energy_now` and `energy_full` under
`/sys/class/power_supply`, converting µWh to Wh where available. Sample
before build, before and after upload, after each first serial marker or
timeout, and after cleanup. Record the build location and split local work,
network transfer and AWS wait time. Battery energy from a remote build
reflects only the local workstation.

For each attempt keep the source revision, disk checksum, boot protocol,
command line, Region/AZ, resource IDs, exit status and a path to the console
artifact. Record code and config changes between attempts. Preserve the last
known-good artifacts and capture the current logs before the host's normal
low-battery shutdown threshold. Record the last completed gate and remaining
energy when the charge ends.
