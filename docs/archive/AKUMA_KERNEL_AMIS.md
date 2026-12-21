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
| KVM check | Passed outside the charge, 2026-12-21 01:05 UTC: an Akuma guest (`01b5078c`, 2 vCPUs, 1 GiB) booted under the yoga7's hypervisor, answered ssh and resolved DNS; a kernel swap and restart came back | [KVM on the yoga7](#kvm-on-the-yoga7-operator-note) |
| Firmware boot of the raw image in QEMU | Passed on Akuma, repeated inside an Akuma `box` | OVMF on QEMU q35, 512 MiB, two vCPUs, NVMe, no NIC, all three serial markers |
| First EC2 GRUB, Akuma and init output | Passed | `i-049a4657954a0a992` on `t3.nano`, AMI `ami-0cd448b13882e6484`, console timestamp 01:27:39 UTC |
| Fresh-launch repeat | Passed | `i-0ece9006b55c5769c`, same AMI and all three markers, console timestamp 01:31:15 UTC |
| Persistent NVMe root | Passed | Nitro EBS root `/dev/nvme0n1p2`, sentinel written and read on `i-02e6355f8a7ec3392` across stop/start |
| ENA port, DHCP and packet I/O | Passed | t3.nano DHCP lease and root SSH command at [13:19:13 UTC](#first-successful-ec2-ssh) |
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

## AMD64 UEFI disk and EC2 trial · 2026-12-21 UTC

Resumed at 01:11:01 UTC on battery at 63.510 Wh. The operator's PVH KVM
check remains outside these measurements. Built the amd64 kernel with
`headless,no-tests` in 59.8 s using the host Rust 1.101.0 nightly. Produced
an exact 1 GiB GPT disk with GRUB 2.16, the kernel and a 16 MiB ext2 RAM root.
Verified both GPT headers. The disk is `target/akuma-ami/akuma-amd64.raw`.

```text
76cb70584402dc3cec91f294364e7e0e7b031dd8017cd0fec2f7713407ec18f5
```

At 01:16 UTC the host QEMU/TCG run printed `AKUMA_AMI_GRUB`, the Akuma
Multiboot2 banner and `[elf] loaded from a real ELF image`. At 01:17 UTC
the same disk passed the firmware check again inside the `akuma-ami-ovmf`
box. The guest had 512 MiB, NVMe and no NIC in both runs. The box transcript
is `target/akuma-ami/tools/ami/serial.log`.

The operator confirmed AWS account `110577990099` for this trial. The lab
uses `us-east-1a` and Terraform repo commit `948c668`. The account's
interactive EC2 Serial Console is disabled.
The first AWS test uses `GetConsoleOutput` and leaves the account setting in
place. OpenTofu validated the five-resource plan. A mocked EBS upload verified
24 nonzero 512 KiB blocks with checksums and their original indexes, including
both GPT copies. AWS rejected the real upload at `ebs:StartSnapshot` for
`akuma-stack`. The fallback uses a temporary Amazon Linux helper and a separate
encrypted 1 GiB volume.

The helper received the 3.9 MiB gzip-compressed disk using SCP from an Akuma
box. It matched the target EBS volume ID to the NVMe serial, wrote the disk,
flushed the write and verified the full SHA-256 against the block device.
The helper's SSH host key fingerprint came from its EC2 console output. The
volume was detached before creating encrypted snapshot `snap-0c0cf4b5b299547f0`.

The snapshot completed at 01:26:46 UTC. The trial registered private UEFI AMI
`ami-0cd448b13882e6484` and launched `i-049a4657954a0a992` as an isolated
`t3.nano`. EC2 reported UEFI, ENA enabled in the instance configuration,
IMDS disabled and no public IP. The third console query returned all three
markers. The first successful capture had an EC2 timestamp of 01:27:39 UTC,
16m 38s after the first sample of the resumed trial. Akuma reported 469 MiB
of RAM and mounted ext2 from the GRUB module. It discovered ENA `1d0f:ec20`
at `00:05.0`, left it unbound and started the loopback stack. `/bin/hello`
printed its marker and exited. The capture is
`target/akuma-ami/i-049a4657954a0a992-console.log`. The temporary Linux
helper, its data volume and security group were removed.

The fresh launch `i-0ece9006b55c5769c` used the same AMI and printed all three
markers. Its console timestamp was 01:31:15 UTC, 20m 14s after the trial
resumed. The capture is `target/akuma-ami/i-0ece9006b55c5769c-console.log`.
At 01:31:26 UTC the gauge read 59.830 Wh, a drop of 3.680 Wh over the resumed
trial through this sample. Direct SSH is pending ENA, DHCP and the writable
root plus IMDSv2 key bootstrap described in the proposal.

Both Akuma test instances were terminated after console capture. OpenTofu
state retains the private AMI and the lab VPC, subnet and security group.
Keep the encrypted source snapshot for subsequent launches.

## NVMe root rehearsal · 2026-12-21 UTC

The image builder now accepts an opt-in ext2 root tree for GPT partition 2.
The test init writes and syncs a sentinel on the first boot and prints a
different marker when it reads that sentinel on a fresh boot. The RAM-root
image remains the EC2 serial baseline.

In the Akuma box, OVMF originally assigned QEMU's NVMe BAR0 at 512 GiB.
Akuma mounted ext2, then faulted inside `Nvme::submit` on a userspace-backed
filesystem read. The fault address `0xffff810000001008` is in PML4 slot
258, outside the kernel device slot shared with user address spaces. Lowering
the QEMU CPU physical-address width to 39 bits placed BAR0 at 32 GiB and
allowed init to write and sync the sentinel. The earlier EC2 console reported
the real Nitro EBS BAR0 at `0x80404000`, within the shared device window.
Two boots of the same writable QEMU disk then printed `AKUMA_NVME_WRITTEN`
and `AKUMA_NVME_PERSISTED` respectively. Both mounted `/dev/nvme0n1p2`.
The logs are under `target/akuma-ami/tools/ami/nvme-low/`. The pristine
Cloud test disk is `target/akuma-ami/akuma-nvme-v3.raw`, SHA-256
`425dae437cb1d49ce16fb17f2eb5b46cb7d990afb28d672e2a647c638990142b`.

In `us-east-1a`, the helper verified the full disk hash on the upload
volume. Its security group had exactly one TCP/22 ingress rule for the
workstation's dynamically resolved IPv4 `/32`. The helper and its upload
resources were removed. Snapshot `snap-06d090099f36eea22` backed private
AMI `ami-022940e734ac00547`. On `t3.nano`, Akuma initialized the Nitro
EBS controller, mounted `/dev/nvme0n1p2` and printed `AKUMA_NVME_WRITTEN`.
After stop/start on the same root volume, it mounted the partition again
and printed `AKUMA_NVME_PERSISTED`. The guest had no inbound rules. Logs
are in `target/akuma-ami/nvme-ec2/first.log` and `second.log`. The next SSH
dependency is ENA attach and DHCP.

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

## Charge 2 · 2026-12-21 UTC (ENA port · first real-device contact)

Session start 03:25 UTC at repository revision `db00f8bb` on the Akuma host,
AC already disconnected; no gauge sample was taken at the start and the
automated transfer rounds ran without sampling, so only the closing samples
below exist. Work done: ENA port committed (`04c29e1d`, `db00f8bb`), kernel
rebuilt with ENA + default features, sshd root tree staged with the lab key
`target/akuma-ami/ssh/lab-key`, six disk-pack/transfer/snapshot cycles via a
t3.micro helper (11.7 MB gzip over ssh stdin, sha256 verified on the block
device each time), `tofu apply` with the new snapshot each round. The first
real t3.nano ENA contact came back: PCI dispatch, reset, admin programming
and five admin commands succeeded; CREATE_CQ was rejected UNKNOWN_ERROR.
Two header-layout bugs were found against the vendored amzn-drivers headers
(`/tmp/ena_ref/`): the CREATE_CQ descriptor (fixed in `ffbb0fd6`, with a
layout test) and the MAX_QUEUES_EXT response parsed with the MAX_QUEUES_NUM
layout (open, prime suspect: both IO depths collapsed to 8). Full write-up:
[AWS ENA_EC2_ISSUES](AWS_ENA_EC2_ISSUES.md).

| UTC | Elapsed | Battery energy | Gauge power | Evidence |
| --- | ---: | ---: | ---: | --- |
| 05:31:13 | 2:06:13 | 4.900 Wh | 14.350 W | 7% discharging; sixth round of the helper transfer flow, `ffbb0fd6` kernel packed (`d645a1d7…`). |
| ~05:32:40 | ~2:07:33 | 4.080 Wh | 17.131 W | 6%; transfer SGs 2-7 deleted from `us-east-1` (all orphan helpers already terminated). |
| 05:33:53 | 2:08:53 | 3.760 Wh | 13.935 W | 5%, gauge 16 min. Charge ends here; the host is being plugged in. |

Charge-2 state when the charge ended, for the resume:

- Last completed gate: still **ENA port, DHCP and packet I/O → Pending**;
  first-contact evidence is in the issues document (five admin commands OK,
  CREATE_CQ UNKNOWN, DEV_STS stayed READY).
- Live in `us-east-1`: lab instance `i-02261b1e315e2d4f7` (t3.nano, public
  3.239.80.205, AMI `ami-04a5e93abcd74b424` ← snapshot
  `snap-0726fb0d27a25be2d`, disk sha256 `d645a1d7b53475d4d98f04760dea36d6
42d6af75edb0b9c32555d0d37c18a059`) — terminate it or reuse it after the
  next kernel fix; earlier round snapshots `snap-02c5d84c2324f7df3`,
  `snap-01a309a7c47c4d0bc`, `snap-02990ebd5158b256b`,
  `snap-064a7843089400e5a`, `snap-0ec6381b52e090f03` (superseded, deletable);
  no transfer SGs remain. OpenTofu state pins the live instance and lab VPC.
- Resume recipe: fix the MAX_QUEUES_EXT parse in
  `crates/akuma-net-ena/src/admin.rs` (or skip EXT for MAX_QUEUES_NUM),
  `cargo test -p akuma-net-ena --target x86_64-unknown-linux-musl`, rebuild
  `cargo build -p akuma --target x86_64-unknown-none --release --features
  no-tests`, repack via `scripts/ami/stage-ssh-root.sh --build-disk …`,
  helper flow per `AWS_ENA_EC2_ISSUES.md` §7, snapshot, `tofu apply`, read
  the serial console for `ENA up, mac`, then
  `ssh -i target/akuma-ami/ssh/lab-key root@<public-ip>`.

## Recording the rest of the charge

## Charge 3 · 2026-12-21 UTC (ENA extended queue limits)

Started from `84148e28` on the Akuma workstation, discharging at 99%
(69.250 Wh at 12:50 UTC). Fixed the MAX_QUEUES_EXT version and layout,
including separate TX/RX SQ and CQ limits. All 32 ENA host tests passed,
including packet I/O across wraparound on asymmetric model rings. The
release x86_64 kernel built locally and the UEFI disk packed with the
existing SSH root tree.

| UTC | Battery energy | Evidence |
| --- | ---: | --- |
| 12:52:44 | 68.220 Wh | Release build completed and disk packing underway. |
| 12:53:12 | 68.060 Wh | Transfer helper running in us-east-1a. |
| 12:56:15 | 67.380 Wh | Helper had the complete gzip. The SSH command timed out, so the disk write and verification ran over a fresh connection. |
| 12:59:01 | 66.980 Wh | Snapshot completed, the helper, transfer volume and security group were removed, and lab redeployment started. |

Disk SHA-256
`1b9ce71aca82cb0ab482551ea9794da38aba2b936e348e293ac4066b89079a93`
matched on the helper's EBS device. Snapshot `snap-07eae65e78fc4a987`
is the input to the OpenTofu lab in us-east-1a. The old instance's
CREATE_CQ rejection is captured in
`target/akuma-ami/ena-ext-baseline-console.log`.


The first replacement, `i-05ca5be2573287814` from
`ami-069789d789a1f1a3d`, still returned status 6 for CREATE_CQ with
DEV_STS READY. Its console is
`target/akuma-ami/i-05ca5be2573287814-console.log`. Rechecking the actual
queue command structs identified a second offset error: both CREATE commands
start at byte 4. The old writer put both at byte 16. The next image includes
that correction and the reference driver's eight-byte TX completion stride.

The second replacement, `i-06f19afe31f71d5fa` from
`ami-0a8519e7eaf6264a4`, initialized ENA and posted the RX ring. Its
first RX completion stopped the driver with `InvalidRxReqId(0)`, after
which DHCP could not settle. The first expected request ID was 0, so the
shared error path pointed to the BUFFER-bit check. The reference driver
uses the request ID and packet boundary flags for base completions. The
driver now accepts complete frames with BUFFER clear and still rejects
an unexpected request ID.

Snapshot `snap-0e13332ec7f928ecb` came from the disk with SHA-256
`cc930aac00500126a435a2d51e6617079c69bf0206c5cce862e6d7b31fac6c72`.
The console artifact is
`target/akuma-ami/i-06f19afe31f71d5fa-console.log`.

### First successful EC2 SSH

**2026-12-21 13:19:13 UTC** — the local workstation received
`AKUMA_ENA_SSH_OK` from a command executed as root over SSH on
`i-0ac6ff6a5ca14706e` (t3.nano, us-east-1a, public IP `3.236.91.68`).
The host was at 89% battery
(62.350 Wh, AC flag 0,
monotonic uptime 1894.94 s).

The current lab AMI is `ami-077d1bf2dcdf7a7d0` and the input snapshot is
`snap-03df78f6e7a24b2cc`. The disk SHA-256
`99eec5f2c02b1dfc6ef9f5b76db309dfa951c5d835280803f9449967f8ac9e4c` matched on the EBS volume. Evidence is in
`target/akuma-ami/i-0ac6ff6a5ca14706e-console.log`,
`target/akuma-ami/ena-rx-ssh.log` and
`target/akuma-ami/ena-rx-first-ssh-time`.

### Two-vCPU EC2 boot and lab DNS

Repacked the verified release kernel byte-for-byte with GRUB arguments
`nofb smp=2 root=/dev/nvme0n1p2 init=/bin/ami-init`. OpenTofu replaced
the lab with `i-07ac7166bbaa619f4` (AMI `ami-067989c8040ad889a`,
snapshot `snap-05744aaa3e9d5d63c`). The EBS SHA-256 was
`1576ae01baf01f283585500158814bcd82bbbdb3770d1dbd4237a43468d28e46`.

- **2026-12-21 13:32:55 UTC** — first root SSH command on the SMP image.
  ENA initialized and DHCP leased `10.74.0.134/24`. Workstation battery
  was 85% (59.580 Wh, discharging).
- **2026-12-21 13:33:42 UTC** — root SSH succeeded through
  `lab.akuma.sh`, resolving to `44.196.56.80`. The guest reported
  processors 0 and 1. The lab's OpenTofu state manages the Route 53 record.

The separate `ami` Cargo profile built a 3,811,544-byte ELF versus
27,843,984 bytes for the live default-feature kernel. It mounted the NVMe
ext2 root, started two CPUs and reached the SSH bind under QEMU UEFI with
`-cpu max,phys-bits=36`. At QEMU's default width the firmware assigned
the NVMe BAR at 512 GiB, outside the shared device PML4 slot, and a task
faulted on a doorbell write. The EC2 BAR was below 4 GiB. The lean build's
EC2 network path has yet to be exercised.

### Tokio AMIs and packaged APK

The amd64 Tokio kernel's opt-in `ami` feature adds the Multiboot2 entry
and uses the shared PCI, NVMe and ENA drivers. Denver and Taoxichuan
forward the feature. The QEMU UEFI rehearsal used `smp=2`, mounted
`/dev/nvme0n1p2`, and reached `sshd` on port 22 in both images.
The Tokio images start the ELF `/bin/sshd` directly with a baked key.

On the existing Akuma lab, APK 2.14.14 fetched both signed Alpine v3.22
indexes and found `curl` over SSH at 13:59 UTC. That test used the
operator's `1.1.1.1` setting. A separate query from the guest to
`169.254.169.253` also resolved the Alpine mirror. New staged roots
include static APK, signing keys, musl, the CA bundle, and the EC2 resolver.

### Denver and Taoxi labs, shell SEGV postmortem

Built `denver-ami-final.raw` and `taoxichuan-ami-final.raw` (6.9 MiB
gzipped each) from the amd64 Tokio kernel with the `ami` feature. Both
passed the QEMU UEFI rehearsal with `smp=2`, mounted
`/dev/nvme0n1p2`, and reached `sshd` on port 22. A helper instance
uploaded the disks; snapshots `snap-020f3a4090b7cbb96` (Denver) and
`snap-0cecd263be14cc3ad` (Taoxi) fed the OpenTofu lab. The apply
created `ami-0abebbba65daea2dd` and `ami-0c30df4cc17c49111`, instances
`i-0ae4e28114a832514` and `i-05898f0b65437ce6a`, and Route 53 records
`denver.lab.akuma.sh` (184.198.187.225) and `taoxi.lab.akuma.sh`
(98.81.70.24). Both consoles showed `nic: ENA up`, a DHCP lease, and
SSH authentication through the DNS names by 14:07 UTC.

Three issues surfaced before the session's budget ran out.

1. **Shell SEGV on PATH-lookup exec (blocker, unfixed in the field).**
   Builtins and absolute-path binaries worked (`echo TOKIO_READY`,
   `/bin/apk --version` printed `apk-tools 2.14.14`), but any command
   requiring PATH lookup (`uname -n`) died with `remote process
   terminated by signal SEGV`. The QEMU exec-probe reproduced it with
   `init=/bin/sh`: ring 3 PageFault, `cr2=0x0`, code 6, exit 139 from
   `/bin/sh`. This matches the known Tokio bug that clobbers syscall
   argument registers during command lookup. The existing
   `fold-regpreserve` fix is now part of the amd64 `ami` feature set
   (`crates/akuma-tokio-kernel-amd64/Cargo.toml`); the patched kernels
   rebuilt in 1m 01s, but were never repackaged or redeployed. Both
   live labs still run the SEGV-affected image.

2. **`apk update` stalled and left a stale lock (unverified).** On both
   guests the fetch printed both `APKINDEX.tar.gz` lines, then the SSH
   session went silent ("no data received for 15s over 3 keepalive
   probes"). A reconnect attempt hit `Unable to lock database:
   temporary error` from the killed session's lock. The "OK: N
   distinct packages" confirmation was never reached, so package
   installs remain unverified on these labs.

3. **QEMU rehearsal divergences (non-blockers).** The AMI probe kernel
   found no ENA device and stayed on loopback-only SmolNet, while EC2
   brought ENA up; the lean build's NVMe BAR landed at 512 GiB under
   QEMU's default width and faulted a task on a doorbell write (EC2
   assigns it below 4 GiB); GRUB printed a cosmetic `no suitable video
   mode found`.

With tokens nearly exhausted, the prepared replacement rollout (helper
instance plus the `denver-refresh-volume` and
`taoxichuan-refresh-volume` disks) was torn down instead of applied.
The helper instance was terminated and the volumes deleted; the labs
were left running. Battery read 73% at session end. Next step: rebuild
both AMIs from the `fold-regpreserve` kernel and replace the two
instances, then re-verify `apk update` end to end.

### Fixed AMI rollout and verification

**2026-12-21 14:20 UTC** — repackaged both images from the
`fold-regpreserve` kernels built at 14:11. QEMU UEFI rehearsals reached
`[SSHD] Listening on 0.0.0.0:22` with `smp: 2 cpus online`. A fresh
helper uploaded the disks; volume SHA-256s matched the pack logs.
Snapshots `snap-012099247f2fa5d01` (Denver) and
`snap-0f55e3fd3bdeb3377` (Taoxi) replaced the labs through OpenTofu at
14:31 UTC (4 added, 2 changed, 4 destroyed): Denver
`ami-066b8264be516d9bc` on `i-03ea4570430d1dbb5`
(44.193.25.172), Taoxi `ami-09e62574ab9cf61f7` on
`i-08269a7936b5ea635` (32.197.194.126).

**2026-12-21 14:36:55 UTC** — root SSH succeeded on both. The first
attempt failed on SSH host-key rotation: replacement guests generate
new host keys, so the stale `known_hosts` entries had to be purged
before reconnecting. The shell SEGV is gone: `uname -n`, `ls /bin`,
`ps`, and `uname -a` all work through PATH lookup and report `denver`
and `taoxichuan` on 6.6.6-akuma-0.0.10.

Package management remains blocked by two deeper tokio-kernel bugs:

1. **Cumulative RX stall.** The first large HTTPS transfer per boot
   succeeds: `apk update` against a main-only repository completed on
   both guests ("OK: 5647 distinct packages available") via the EC2
   resolver. The next transfer stalls silently mid-flight — the
   community index fetch, then every `apk add` (index refetch plus
   package downloads). Earlier Akuma-lab pulls moved 3 MiB over the
   same ENA driver on the non-tokio kernel, so the stall is specific to
   the tokio build's networking path.

2. **Stalled tasks ignore SIGKILL and spin.** The stalled
   `{apk.static} apk add curl` stayed alive after `kill -9`, kept
   burning CPU (8s and climbing, no progress), and held
   `/lib/apk/db/lock`, so later `apk` runs fail with "Unable to lock
   database: temporary error". Deleting the lock file does not help
   while the holder lives. Guests accumulate an unkillable process per
   stalled fetch; the console shows each orphaned session reaped as
   `victim_state=3` only when its SSH client disconnects.

Both labs are reachable and shell-usable; package installation waits on
a kernel cycle for the RX stall and the unkillable-spin behavior.

### What needs fixing next

Two kernel changes gate full lab usability, both in the tokio build
only:

1. **RX stall after the first large transfer.** Small traffic (SSH,
   DNS, keepalives) keeps flowing after the stall, so it is not a dead
   NIC. The signature — first multi-hundred-KiB fetch OK, every later
   one wedged mid-flight — points at the socket wait path: the waker
   list `wake_all()` drains, so a waiter must re-register every lap,
   and a wake landing during a poll lap is lost (the same lost-wake
   family as `EPOLLET_REARM_KOT_WEDGE` and
   `EPOLL_MULTI_POLLER_PIPE_FLAKE`), or at the ENA completion queue
   wrap. The non-tokio kernel moved 3 MiB through the same
   `akuma-net-ena` driver, so the driver core is suspect number two.
   Needs an instrumented EC2 cycle: kernel-side counters on RX
   completions, waker registrations and park/wake pairs around the
   second fetch. `scripts/probes/tokio_net_stall_probe.py` reproduces
   on demand.

2. **SIGKILL ignored by a spinning task.** The stalled apk.static
   survives `kill -9` and burns CPU while holding
   `/lib/apk/db/lock`. Signal delivery must reach (or a bounded poll
   lap must preempt) tasks looping in the syscall path; the
   `victim_state=3` reaps only fire when the SSH client disconnects.

Interim mitigations landed: `curl` is baked into staged AMI roots
(stage-ssh-root.sh) so future images ship a usable TLS client without
guest-side fetches, and guests keep a main-only repository file
(`repositories.full` holds both). Neither unblocks arbitrary
`apk add`; both reduce the blast radius until the kernel fixes land.
