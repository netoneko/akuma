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
| KVM check | Passed outside the charge, 2026-12-21 03:05 UTC+2: an Akuma guest (`01b5078c`, 2 vCPUs, 1 GiB) booted under the yoga7's hypervisor, answered ssh and resolved DNS; a kernel swap and restart came back | [KVM on the yoga7](#kvm-on-the-yoga7-operator-note) |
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

## KVM on the yoga7 (operator note)

Done outside the charge (2026-12-21, before this note); its time and energy are not in the
battery totals. Kernel `01b5078c` (branch `yoga7-backlight-dim`, the yoga7 feature set: KVM is
in every default amd64 build) is both host and guest.

**Boot the host with the hypervisor armed: GRUB entry 16.** It is entry 0 (the everyday boot)
plus `kvmctl kvmmem=3072 kvmcores=8,10`: `/dev/kvm0` exists, 3 GiB is reserved for guest RAM at
boot, and cores 8 and 10 belong to the guest (the host never schedules on them). From Pop:
`sh /root/akuma-yoga7/overlay/arm.sh 16`. Without `kvmctl` there is no `/dev/kvm0` and the VM
service fails with `[vm-run] no /dev/kvm0`.

**One guest, a herd service: `vm-ami`** (`/etc/herd/available/vm-ami.conf`; enabled on p5, so it
comes up with every entry-16 boot):

| key | value |
|---|---|
| `vm_kernel` | `/boot/akuma-guest` (any amd64 Akuma ELF; it boots by PVH) |
| `vm_disk` | `/boot/akuma-guest-root.img`: 16 MiB ext2, busybox + sshd, the host's keys and machine key authorized (`scripts/kvm/akuma_guest_rootfs.sh` with `SERVE=1 NET=1`) |
| `vm_vcpus`, `vm_cores`, `vm_ram_mib` | 2 on cores 8,10; 1024 |
| `vm_forward` | host 2223 -> guest 22 |
| `vm_outbound` | true: the guest's TCP and DNS leave through the host |

`herd enable vm-ami` / `herd disable vm-ami` turn it on and off; `herd status` shows
`vm-ami: running (vm)`. The guest's console is `/var/log/herd/vm-ami.log` (look for
`AKUMA-GUEST-SSHD-STARTED`); `echo status > /dev/kvm0` appends the hypervisor's view to it.

**Boot a new kernel in it:**

```sh
# build on the workstation (or in a box): the kernel is the usual amd64 ELF
cargo build -p akuma --target x86_64-unknown-none --release --features no-tests,yoga7
# on the yoga (Akuma), from wherever the ELF landed:
cp akuma /boot/akuma-guest.next && mv /boot/akuma-guest.next /boot/akuma-guest
herd stop vm-ami; herd start vm-ami
tail -f /var/log/herd/vm-ami.log           # boot log; sshd up = AKUMA-GUEST-SSHD-STARTED
/bin/ssh -p 2223 root@localhost uname -a  # from the yoga (add -y the first time)
ssh -p 2223 root@192.168.1.183 uname -a    # from the LAN
```

A different command line goes in `vm_cmdline` (the guest's `init=`; the hypervisor adds its own
console and clock arguments). The guest keeps its sshd host key on its disk, so `-y` is needed
once. One VM at a time: a second VM service gets `EBUSY`. Guest RAM is bounded by the
`kvmmem=` reserve (a bigger `vm_ram_mib` is refused, not retried). The guest sees virtio-blk,
virtio-net behind the built-in gateway 10.0.2.2, a 16550 and a local APIC; that is not EC2's
NVMe + ENA, so KVM proves the kernel boots and runs, not the AWS device drivers.

Checked: `uname -a` in the guest `Akuma akuma-kvm 6.6.6-akuma-0.0.10 01b5078c`, 2 processors,
1023 MiB, `nslookup aws.amazon.com` answered; kernel copied over and `herd stop/start` brought
it back with the same host key; ssh from the host (`localhost:2223`) and from the LAN both ran
commands. Reference: `docs/reference/subsystems/kvm.md` § VMs as services; runbook
`docs/runbooks/kvm-linux-guest.md`.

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
