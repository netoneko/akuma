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
| IMDSv2 launch key and user data | Passed | Live token enforcement, key acceptance and rejection, verified payload execution and mismatch refusal, plus [stop/start verification](#imdsv2-and-verified-user-data-acceptance) |
| Second kernel via the same builder | Passed | Denver and Taoxichuan booted on EC2 from separately checksummed disks built by the same amd64 packer. See [the network and storage retest](#ec2-network-and-storage-retest). |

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

### Socket waits, ENA serial tracing, and kernel updates

OpenSSH authenticated and ran a short command on the three EC2 labs.
With the original images, simultaneous 3 MiB SSH downloads on Akuma,
Denver, and Taoxi each moved about 2 MiB in the first 25 seconds. Denver's
console showed live RX/TX doorbell writes printed to COM1, alongside the
successful command exit. The ENA trace ran synchronously inside the
network critical section, so it now stops when device initialization
finishes. All three kernels share the ENA driver and smoltcp.

Tokio's socket waits now recheck readiness after a single scheduler wait
and use Akuma's blocking-syscall interruption check. The previous wait
performed 64 pump-and-park iterations before sampling readiness again
and the interruption hook always returned false. These changes address
slow responsiveness and cancellation in socket waits. Repeated fetches
and package installation on EC2 are the acceptance checks for the
reported cumulative stall.

Persistent amd64 images now allocate 958 MiB to the ext2 root on the
same 1 GiB disk. GRUB in those images checks that root for
`/boot/akuma` and uses the kernel on the EFI partition when the
override file is absent. A QEMU image with Denver on the EFI partition
and Taoxichuan at `/boot/akuma` booted Taoxichuan and started sshd.

To update an instance booted from the new image, stream the matching
ELF to a temporary file over SSH, compare its SHA-256 with the local
file, then rename it to `/boot/akuma` and reboot. The current Akuma
sshd accepts exec requests, so `ssh ... 'cat > /boot/akuma.next'`
can carry the file over the same connection. Older images load only
the EFI copy and require a one-time bootloader update. The larger
partition applies when building an image. An existing 64 MiB root
needs its partition and ext2 filesystem grown separately.

### EC2 network and storage retest

Both variants booted with the expanded root and reported 934.2 MiB
available. Their two-vCPU canaries still stalled during multi-megabyte
SSH transfers or package installation. Denver and Taoxichuan both
reported exit status 137 after killing a task blocked in socket
accept. The stalls also affected SSH banner delivery from a Linux
client in the same VPC, so the public route and the workstation's
native SSH client cannot account for all of the failures.

With the same Denver AMI and one EC2 vCPU, three independent 3 MiB HTTP
downloads from a private Linux host reached 100%. With one vCPU,
Denver and Taoxichuan both fetched the main and community package
indexes, ran `apk update` again, and installed and ran curl 8.14.1.
The one-vCPU setting is the tested mitigation. The specific cause of
the two-vCPU stall remains open.

| Variant | Verified raw disk SHA-256 | EC2 snapshot |
| --- | --- | --- |
| Denver | `15e9567b7d30f4a447e59ec75b6676ff7de8c3db9bf6a0ea5125c91a87152d46` | `snap-0ef95bea8b97326e6` |
| Taoxichuan | `23a8cdc091e91747de1a7c0a4bf4a630e5e356aa3e0a3037a4d1d6d561505c28` | `snap-09be71d1b94786bf2` |

A separate snapshot of the Akuma lab root was grown on a Linux helper.
After a filesystem check and boot, Akuma reported 833.9 MiB available
on the grown root. Certbot installation stalled after starting to
install its dependencies. The live Akuma root and DNS were left alone
during that rehearsal.

OpenTofu replaced the two Tokio lab instances and updated their DNS
records. Denver is `i-03d5c686a04565b0a` on `ami-09d8f94843135bddd`.
Taoxi is `i-057b9a2d285309c6a` on `ami-0cc887ab375175cce`. Both use a
`t3.nano` with one exposed thread per core. Rollback snapshots of the
previous live roots are `snap-08480568addc60b29` (Denver) and
`snap-049f608b9e7dff975` (Taoxi).

The upload helper, temporary test instances, temporary AMIs, staging
volumes, and test security group were removed. Akuma's original root
backup is `snap-075457fdf180d47c7`. The grown copy is
`snap-09f219c14f03818fe`. A direct SSH check confirmed the live Akuma
root still has 64 MiB and is full.

At 19:05 UTC both public lab names resolved to the replacement guests.
Both authenticated over SSH, reported 934.2 MiB available, returned
status 137 for the blocked-socket kill, passed two `apk update`
commands, and installed curl 8.14.1. Each then downloaded the
2,097,467-byte Alpine community index three times over HTTPS in a
single SSH session. The shared networking tests passed on
`x86_64-unknown-linux-musl` (123 tests). The three local AWS overlay
tests also passed. The following trial covered live EC2 IMDSv2 key and
verified user-data checks.

### IMDSv2 and verified user-data acceptance

The test image started with zero authorized SSH keys and no SSH host key.
It booted the standard amd64 Akuma kernel, passed control to herd, and
enabled the AWS overlay's launch-key service and the opt-in user-data
service. The latter checked the exact EC2 payload against a SHA-256
digest stored in the root image and ran the matching script once per
boot. It fetched the payload through the official IMDSv2 token and
user-data endpoints. The fixtures incremented a counter on the EBS
root or printed a distinct marker if the mismatched payload ever ran.
[EC2 metadata and user-data retrieval](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/instancedata-data-retrieval.html).

The initial image booted through OVMF in QEMU and its uploaded disk
matched SHA-256
`c0ce88799d9d8ca93f592675cb75b03ff3589c631fd21d73cb7f81f4e897625b`.
On EC2, `i-03240098079a7de4b` accepted the new Ed25519 launch key,
rejected the unrelated key, returned HTTP 401 for tokenless metadata,
and wrote counter 1. Its restart and the first mismatch instance
`i-0b56eff468a8c3ef1` hit an ENA datapath failure before SSH could
complete. The console showed `[ena] rx stopped: Fatal` after TX
completion reclamation had set the fatal flag.

The old ENA code required the transmit completion slot and request ID
to match. The driver now validates that the ID names an outstanding
request, keeps a buffer in flight until that ID completes, and keeps
backpressure on that buffer across queue wrap. Unknown or duplicate
completions remain fatal and report the offending ID. The simulator
exercised an out-of-order completion across a full ring and a duplicate
completion. Amazon's driver also reclaims TX buffers by the returned
request ID.
[Amazon ENA Linux driver](https://raw.githubusercontent.com/amzn/amzn-drivers/master/kernel/linux/ena/ena_netdev.c).

The corrected image used kernel SHA-256
`3dabbabc38f89647755f61318fa414a875dcd8f964beb8d01479db7e9cc8bd93`
at `/boot/akuma`. The ext2 filesystem passed `e2fsck -fn`. The raw EBS
disk SHA-256 was
`179ceaaaf0a18f89d8d4a4beab988c78ed3a7a74eb453e3c97bbd3e36eaacf7a`.
Its snapshot was `snap-03a7d3a7234bea36f` and its private AMI was
`ami-023f7fe172e79651d`. Both canaries booted UEFI on `t3.nano`
with one vCPU, IMDSv2 required, and a metadata response hop limit of one.

| Live check | Result |
| --- | --- |
| IMDSv2 launch key on both instances | Allowed the imported Ed25519 launch key, rejected the unrelated key, and returned HTTP 401 without a token. Each guest installed one authorized key. The SSH host fingerprints differed. |
| Matching payload on `i-065a0b418a4347c15` | Verified the image-pinned digest, returned status 0, and wrote boot count 1. |
| Changed payload on `i-0c4a93fee8f853230` | Logged a digest mismatch and refused execution. The execution marker was absent. |
| Stop/start of the matching instance | SSH verified the same host key at the new IP. The EBS sentinel survived, the key count stayed at one, and the user-data counter advanced from 1 to 2. |

The overlay's five local tests and 125 shared networking tests passed.
Akuma, Denver, and Taoxichuan all built with the corrected ENA driver.

The changed-payload canary then fetched both Alpine indexes and installed
all 67 packages required by `apk add certbot`. `certbot --version`
returned `certbot 4.0.0`. The expanded Akuma root had 837.9 MiB free
after the install. This test used an isolated root. The original
`lab.akuma.sh` instance still has its 64 MiB root.

The boot and driver evidence came from EC2 console output. The payload
markers were read from herd's service logs over authenticated SSH.
The temporary instances, AMIs, snapshots, upload volume, and EC2
launch key pair were removed after verification.

### Two vCPUs on t3a.micro, Java and Cargo on Denver (2026-12-23)

**Labs found down.** At 23:50 UTC on 2026-12-22 us-east-1 had no instances and the `lab`,
`denver` and `taoxi` records were gone, while the AMIs, snapshots, VPC and the OpenTofu state
(still naming the old instances) remained.

**The two-vCPU stall did not reproduce on `t3a.micro`.** The old Denver and Taoxi AMIs
(`ami-09d8f94843135bddd`, `ami-0cc887ab375175cce`, kernel `f1b18537`, `smp=2`) were launched by
hand as `t3a.micro` (AMD, 2 vCPUs, 1 GiB) with unlimited credits. Both reported
`smp: 2 cpus online` and passed every step of `smoke.sh`: three 5 MiB downloads over SSH, two
`apk update`s, `apk add curl` and three 2 MiB HTTPS fetches. A third canary of the Denver AMI
in **standard** credit mode also passed, with one SSH session timing out. CloudWatch showed the
earlier `t3.nano` labs starting with a CPU credit balance near zero, and a T3 in standard mode
earns no launch credits. Credit throttling together with BKL spinning is therefore a candidate
for the `t3.nano` stall, but it is unproven: the passing standard-mode run differed in RAM
(1 GiB against 512 MiB), baseline (10% against 5% per vCPU) and CPU vendor. The cause is open.
The labs now run `t3a.micro`, the cheapest x86 type with 1 GiB, with unlimited credits and
without the `cpu_options` one-vCPU limit.

**New images.** `scripts/ami/build-tokio-amis.sh` built both disks at 4 GiB (`AKUMA_AMI_DISK_MIB`)
from one staged root, with `smp=2` and `init=/bin/sshd`. Denver carries the JVM gate's feature set
on top of `ami`, minus `trace-err`. The kernels and userspace came from ryzen: the yoga's Akuma
has Alpine's stable rustc and no `x86_64-unknown-none` target. The disks were packed on the yoga
with `target/akuma-ami/tools`. `scripts/ami/upload-snapshot.sh` wrote them through a helper, and
the SHA-256 re-read from each EBS volume matched:

| Variant | Raw disk SHA-256 | Snapshot | AMI | Instance |
| --- | --- | --- | --- | --- |
| Denver | `8a27161e3242abf58c35ae809b71125b9579815e2366c925c26e395cd2f6535d` | `snap-0837ebaaf2baacf40` | `ami-03cc69ef28bebb6ab` | `i-0dc1d41af2ba6133e` |
| Taoxichuan | `2fd34944a7f9a9741cf3dcbaae7f08a6fb20fa8100f2b43d5c9af2c9c878837a` | `snap-0d5d3fa1678f00e1b` | `ami-0ee0c0b29cab5c28f` | `i-0cc013dd6bc645f34` |

The OpenTofu apply was targeted at the Tokio resources (`-target=aws_instance.tokio
-target=aws_route53_record.tokio`), so the stale Akuma lab entry was not recreated. Both guests
passed the smoke test again through `denver.lab.akuma.sh` and `taoxi.lab.akuma.sh`, uploads
included, with a 3.9 GiB root.

**Java and Cargo on Denver.** `apk add openjdk21-jdk cargo rust` installed 65 packages
(about 870 MB) in about 7 minutes. `javac` and `java` ran a two-thread pool:
`HELLO_FROM_JAVA cpus=2 threads_done=2` in 7 s. `cargo new` plus `cargo build --release` took 16 s
(rustc 1.87.0). A crate depending on `rand`, `serde` (derive) and `serde_json` fetched its
dependencies from crates.io and built with `-j1` in 3m28s. **With `-j2` both large `rustc`
jobs (`syn`, `zerocopy`) died of SIGSEGV.** The boot log said why: every amd64 machine under 8 GiB
asked for a flat 512 MiB kernel heap, and on 979 MiB that left 441 MiB of frames to userspace. The
request is now a quarter of RAM below 2 GiB (`akuma_mem_policy::amd64_heap_request`): 245 MiB here,
with 708 MiB of frames free at boot. The kernels were replaced in place through `/boot/akuma`,
after which `-j2` built the same tree and ran it (`HELLO_FROM_DEPS {"cpus":2,…}`) in 4m33s. That
is slower than `-j1`: two `rustc` processes contend on these kernels rather than overlap.

**Also found.**

- The ENA glue's `Ok(Some(0))` arm came after `Ok(Some(len))` and never matched, so a dropped
  (fragmented or oversized) frame reached smoltcp as an empty frame. The drop arm now comes first.
- Staged roots had no `/tmp`.
- SSH transfers between the operator's network and us-east-1 run at about 60 KB/s in both
  directions on both kernels, while HTTPS from the in-region Alpine CDN runs at about 3 MB/s. The
  likely limit is a small TCP or SSH channel window over a long round trip. Open.
- `reboot(2)` returns ENOSYS on the Tokio kernels, and they ignore EC2's soft reboot. EC2 forces
  a reset about 4 minutes after `reboot-instances`. Open.
- At SMP=2 under QEMU, Denver prints `[BKL] cpu N stuck: owner cpu M` after `all programs
  done`. Open.

Procedure: [`runbooks/deploy-tokio-kernels-to-ec2.md`](../runbooks/deploy-tokio-kernels-to-ec2.md).
