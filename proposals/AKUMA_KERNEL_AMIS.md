# Booting Akuma from an EC2 AMI

Use **amd64 on `t3.nano`** for the first direct boot. Build a UEFI disk that
loads Akuma and a small ext2 RAM root through GRUB. Capture a GRUB marker,
Akuma's kernel banner, and a userspace marker over EC2's serial console. This
tests firmware, the Multiboot2 handoff, and Akuma boot before relying on
Akuma's NVMe driver or implementing ENA.

## Instance and boot path

A live `DescribeInstanceTypes` query in `us-east-1` on 2026-12-21 returned:

| Instance | AWS architecture | Boot modes | RAM | ENA | EBS NVMe |
| --- | --- | --- | ---: | --- | --- |
| t3.nano | x86_64 | UEFI, legacy BIOS | 512 MiB | Required | Required |
| t3a.nano | x86_64 | UEFI, legacy BIOS | 512 MiB | Required | Required |
| t4g.nano | arm64 | UEFI | 512 MiB | Required | Required |

Use `t3a.nano` if T3 capacity is unavailable and record the CPU change.
AArch64 would need a Graviton UEFI loader and a compatible firmware handoff,
interrupt controller and serial configuration. Akuma's existing AArch64
entry consumes an FDT, so the QEMU/Firecracker boot path alone does not establish
that compatibility. On amd64 the [Ryzen rehearsal](../overlays/ryzen/qemu.sh)
already packages standalone GRUB at `EFI/BOOT/BOOTX64.EFI` and boots with
OVMF. Akuma's [Multiboot2 entry](../crates/akuma-kernel-amd64/src/multiboot2.rs)
initializes [COM1](../crates/akuma-kernel-amd64/src/serial.rs) at 115200 8N1.
[Akuma's AArch64 boot path](../docs/reference/subsystems/boot.md),
[AWS instance type discovery](https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_DescribeInstanceTypes.html),
[AWS instance specifications](https://docs.aws.amazon.com/ec2/latest/instancetypes/gp.html).

Register the lab AMI with the ENA attribute enabled to meet the instance
type's launch requirement. Akuma currently has ENA protocol primitives but
cannot initialize the device. A private serial-only launch with the guest
leaving ENA unbound is the hypothesis to test. EC2 Serial Console is
out-of-band. An instance reachability check can fail because EC2 uses ARP, so
use the serial markers to score boot. [ENA requirements](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/enhanced-networking-ena.html),
[EC2 Serial Console](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/ec2-serial-console.html),
[EC2 status checks](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/monitoring-system-instance-status-check.html),
[Akuma ENA plan](../docs/archive/AWS_ENA_DRIVER.md).

## First disk and local gate

The disk packer is [build-amd64.sh](../scripts/ami/build-amd64.sh). It takes the
kernel, the `hello.elf` from the `akuma-kernel-amd64` build-script output, and a
new raw image path. It needs GNU GRUB's x86_64 EFI tools, `mke2fs`, `mkfs.vfat`,
`mtools` and `sfdisk`. [boot-amd64.py](../scripts/ami/boot-amd64.py) checks for
the three markers and saves the combined serial and QEMU log. On Akuma, run
QEMU inside a dedicated `box` with the tools and image available in its root.

1. Build with `cargo build -p akuma --target x86_64-unknown-none --release
   --no-default-features --features headless,no-tests`. Use a Linux build host
   with the pinned Rust toolchain, x86_64 EFI GRUB utilities, GPT and FAT tools,
   e2fsprogs, and QEMU/OVMF.
2. Make a fresh 1 GiB sparse raw disk with GPT and a 64 MiB FAT32 EFI System
   Partition (ESP). Keep the backup GPT at the end of the full 1 GiB disk.
   Stage the kernel and an 8–16 MiB ext2 image on the ESP. Copy the current
   build's `hello.elf` into `/bin/hello` as in
   [amd64/mkdisk.sh](../amd64/mkdisk.sh), or use a tiny static init that
   writes a unique marker. Verify the executable in the filesystem. The
   standard disk builder defaults to 512 MiB, which exhausts the nano's RAM
   if GRUB loads the entire filesystem as a module.
3. Embed a dedicated config with `grub-mkstandalone -O x86_64-efi` and put the
   result at `EFI/BOOT/BOOTX64.EFI`. Use modules for GPT, FAT, file search,
   serial and Multiboot2. Use the fallback EFI path with a fresh firmware
   variable store and an OVMF image without enrolled Secure Boot keys. The
   lab AMI starts with EC2's default UEFI Setup Mode and can load the unsigned
   standalone GRUB. [EC2 Secure Boot defaults](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/how-uefi-secure-boot-works.html).

   A starting config for the local gate follows.

   ```grub
   serial --unit=0 --speed=115200 --word=8 --parity=no --stop=1
   terminal_output serial
   search --no-floppy --file --set=root /EFI/akuma/akuma
   echo AKUMA_AMI_GRUB
   multiboot2 /EFI/akuma/akuma nofb nosmp init=/bin/hello
   module2 /EFI/akuma/root.img
   boot
   ```

4. Boot the exact raw image in QEMU with q35, OVMF, fresh NVRAM, NVMe, two
   vCPUs, 512 MiB, no NIC, and COM1 captured to a file. Use TCG if KVM is
   unavailable. Require the GRUB marker, the existing `Akuma/amd64 - bare
   metal, booted by` banner, and the init program's output. For
   `/bin/hello`, expect `[elf] loaded from a real ELF image`. Boot through
   firmware and leave QEMU's `-kernel` option unset. Verify GPT and both
   filesystem artifacts before upload and record the disk SHA-256.
   [UEFI default loader paths](https://uefi.org/specs/UEFI/2.10/03_Boot_Manager.html),
   [AWS serial prerequisites](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/ec2-serial-console-prerequisites.html).

GRUB reads the EBS boot disk via UEFI. The kernel mounts the GRUB module as
root. During the persistent-root test, add an ext2 GPT partition and pass
`root=/dev/nvme0n1p2`. Akuma already probes PCI NVMe and selects a GPT
partition. Start with one EBS disk so the controller and namespace assumptions
are simple. Give the EBS root a distinct init marker and verify a file written
there survives reboot. Akuma can fall back to RAM on an NVMe mount failure.
For the rehearsal, pass `NVME_ROOT_TREE` to the packer with a static BusyBox
at `bin/busybox` and [the persistence probe](../scripts/ami/nvme-persistence-init)
installed executable at `bin/ami-init`. Use a disposable writable copy for the
two QEMU boots. With OVMF on q35, `-cpu max,phys-bits=39` keeps the NVMe BAR
inside Akuma's shared device window, matching the relevant property of the
EC2 BAR placement observed in the first boot.
[Nitro device interfaces](https://docs.aws.amazon.com/whitepapers/latest/security-design-of-aws-nitro-system/the-components-of-the-nitro-system.html),
[Akuma NVMe driver](../crates/akuma-drivers-amd64/src/nvme.rs).

## Publish and test on EC2

1. Preflight the lab credentials, Region and AZ offering, serial-console
   access, EBS encryption/KMS permissions, snapshot permissions, and private AMI
   registration rules. Check console capture permissions before building.
2. Upload the locally verified raw disk with the EBS direct APIs. Start a fresh
   1 GiB snapshot without a parent. Write each nonzero 512 KiB block at its
   original index with its Base64-encoded SHA-256 checksum. Use an idempotency
   token, retry transient failures, and count distinct uploaded block indexes
   for `CompleteSnapshot`. Wait for the snapshot to reach `completed` and
   record its ID and upload/wait times. This avoids an OS-aware image import
   and a helper instance. If EBS direct writes are unavailable, a disposable
   Linux helper can write the raw disk to a dedicated data volume and
   snapshot it after flushing writes. Confirm the volume ID before writing and
   keep the image and volume sizes equal.
   [EBS direct write workflow](https://docs.aws.amazon.com/ebs/latest/userguide/writesnapshots.html),
   [AWS VM Import OS constraints](https://docs.aws.amazon.com/vm-import/latest/userguide/vmie_prereqs.html).
3. Use `../akuma-terraform/akuma-ami-lab/` to register a private
   `x86_64` HVM AMI, explicit `uefi`, with the uploaded root snapshot and
   the ENA flag. The root mapping name `/dev/sda1` is EC2 metadata. The
   Nitro guest sees a PCI NVMe device. The stack launches a single nano in a
   dedicated subnet with no public IP or internet route. Keep the initial
   boot independent of IMDS and guest networking.
   [RegisterImage](https://docs.aws.amazon.com/cli/latest/reference/ec2/register-image.html),
   [EC2 boot mode behavior](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/ami-boot.html).
4. Save the initial `get-console-output --latest` result and its timestamp.
   If necessary, open the EC2 Serial Console on port 0 and reboot the
   instance once with live capture attached. Record the AMI and instance IDs
   and check `CurrentInstanceBootMode`. On blank output, run a known-good
   serial-capable AMI control in the same environment, then inspect EFI
   fallback discovery and GRUB serial setup. A GRUB marker without the Akuma
   banner narrows the failure to kernel loading, handoff, or early UART
   probing. A kernel banner without init output points to the subsequent
   memory, storage or init path. Repeat from a fresh instance for confirmation.
   [Console output API](https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_GetConsoleOutput.html),
   [Connect to Serial Console](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/connect-to-serial-console.html).
5. Capture logs before destroying the lab. The stack owns the AMI, instance and
   network resources. The snapshot uploader owns the source snapshot. Delete
   expendable snapshots after deregistration and record IDs deliberately kept
   for the next run.

## From a serial boot to a reusable builder

- **ENA port and networking acceptance.** Use Amazon's FreeBSD driver as the
  porting source. Start with the `ena-com` communication layer and use the
  FreeBSD glue as the reference for attach, reset, and queue lifecycle. Pin the
  upstream revision and inventory each adapted file's license and notices.
  Adapt PCI BARs, DMA allocation and synchronization, MMIO barriers, timeouts,
  and interrupts to Akuma. Connect packet ownership to Akuma's NIC and smoltcp
  path. A small C platform shim can preserve more upstream code if Akuma's
  freestanding build supports it. Otherwise translate the needed routines
  into the existing Rust crate. Start with reset, admin/AENQ and one Tx/Rx
  queue pair. Use polling where the hardware supports it and MSI-X where
  required. Then prove DHCP and bidirectional traffic on Nitro. In a separate
  network-enabled trial, use the [AWS overlay](../overlays/aws/README.md)
  with herd and IMDSv2 to fetch the launch key. Verify SSH accepts that key
  and rejects an unrelated one. Verify clean first-boot state and SSH host
  key provisioning before sharing an image.
  [Amazon's FreeBSD ENA driver](https://github.com/amzn/amzn-drivers/tree/master/kernel/fbsd/ena).
- **SSH lab.** The serial AMI confirmed PCI `1d0f:ec20` on `t3.nano`. Bind that
  function in [amd64 NIC initialization](../crates/akuma-kernel-amd64/src/net.rs)
  and expose a device through [akuma-net-nic](../crates/akuma-net-nic/).
  Enable the SSH profile after DHCP and persistent NVMe root pass. Boot with
  `init=/bin/herd`, provision per-instance SSH host keys on the writable root,
  and require IMDSv2 for the Ed25519 launch key. Give the SSH profile a separate
  security group with port 22 allowed from a test client in the VPC. If the
  test uses a public connection, resolve the workstation's current egress IPv4
  at launch and restrict port 22 to that `/32`. Capture
  serial evidence of ENA attach, DHCP and key installation alongside the
  successful SSH command and rejected unrelated key.
- **User-data bootstrap.** The multi-kernel ecosystem demo already has a
  limited cloud-init-style path. Its herd-managed
  [`eco-bootstrap`](../overlays/ecosystem-demo/guest/sbin/eco-bootstrap)
  gets an IMDSv2 token, fetches shell user data, checks a digest supplied
  by the demo's metadata server, and runs the script. It is wired into the
  [Akuma and Denver demo setup](../overlays/ecosystem-demo/README.md).
  EC2 exposes `/latest/user-data` and its defined metadata categories.
  The demo relies on the custom `/latest/meta-data/bootstrap-sha256` endpoint,
  so keep its verification semantics and supply the expected digest or
  verification key through a trusted image configuration. Add an opt-in
  test with a harmless shell payload, a serial marker after execution, and
  explicit reboot behavior. The direct AWS overlay can pin the digest in the
  AMI root using `USER_DATA_SHA256` when staging the image and run the
  verified payload once per boot.
  [Direct EC2 bootstrap](../overlays/aws/README.md).
  [EC2 user-data retrieval](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/instancedata-data-retrieval.html),
  [AWS metadata categories](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/ec2-instance-metadata.html).
- **Reusable contract.** Make the disk packer consume a kernel-specific
  manifest with architecture, EFI loader or loader recipe, kernel and optional
  initrd/rootfs, command line, and expected serial markers. Have it emit a
  raw GPT disk, checksums and build metadata. Keep snapshot upload, AMI
  registration, launch, evidence capture and cleanup independent of the guest.
  First reuse test should boot a different amd64 kernel on the same pipeline
  with a new manifest. Add arm64 with `BOOTAA64.EFI` and its own boot adapter
  once a payload can use that firmware path.
- **Compatibility boundary.** A KVM boot establishes compatibility with the
  tested virtual machine and boot protocol. The EC2 profile additionally
  needs a matching architecture, EFI handoff and serial support, and NVMe or
  ENA when persistent disk or networking is part of acceptance. Version those
  requirements and keep the artifact built locally identical to the upload.

## Single-charge schedule

Planning allowance after credentials and tooling are usable:

| Stage | Elapsed allowance |
| --- | ---: |
| Build minimal disk and pass QEMU gate | 30–90 min |
| Upload, register, launch and collect first serial evidence | 15–45 min |
| Allowance for firmware/console iteration | 1–2 h |
| Prove persistent NVMe root once RAM root works | 1–3 h |
| Extract and exercise a second kernel adapter | 2–4 h after stable boot |
| ENA and networked image acceptance | Multiple sessions likely |

A first serial result is a plausible single-charge goal at roughly **2–4 h**,
including initial debugging. Persistent root and the second-kernel check are
stretch goals. ENA is a separate driver project with hardware-dependent
iteration. Use the [experiment log](../docs/archive/AKUMA_KERNEL_AMIS.md) to
record the actual elapsed time, battery energy, time spent in AWS waits,
and the last gate reached on the charge.
