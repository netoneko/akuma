# QEMU on amd64 Akuma

On 2026-12-21, the amd64 Akuma workstation ran Alpine's QEMU 11.1.4
directly from its unpacked userspace tree. QEMU used TCG to emulate a
two-vCPU x86-64 machine with UEFI firmware and an NVMe boot disk. This
run required no KVM device and used no container. Earlier AMI rehearsals
also ran QEMU inside an Akuma `box`.

## Reproduce the boot

Run from the Akuma repository root. The existing Alpine tools tree at
`target/akuma-ami/tools` supplies `qemu-system-x86_64`, its musl loader and
shared libraries, QEMU's firmware data, and the OVMF code and variable
images. Set `disk` to an x86-64 GPT/UEFI image from
[`scripts/ami/build-amd64.sh`](../../scripts/ami/build-amd64.sh).

```sh
tools="$PWD/target/akuma-ami/tools"
out="$PWD/target/akuma-ami/net-fix"
disk="$out/denver-large.raw"
mkdir -p "$out"
export TMPDIR="$out"
cp "$tools/usr/share/OVMF/OVMF_VARS.fd" "$out/denver-large.vars"

"$tools/lib/ld-musl-x86_64.so.1" \
  --library-path "$tools/lib:$tools/usr/lib" \
  "$tools/usr/bin/qemu-system-x86_64" \
  -L "$tools/usr/share/qemu" \
  -machine q35 -accel tcg -cpu max,phys-bits=36 -smp 2 -m 512M \
  -display none -monitor none -nic none -no-reboot \
  -drive if=pflash,format=raw,readonly=on,file="$tools/usr/share/OVMF/OVMF_CODE.fd" \
  -drive if=pflash,format=raw,file="$out/denver-large.vars" \
  -drive if=none,id=boot,format=raw,snapshot=on,file="$disk" \
  -device nvme,drive=boot,serial=AKUMAAMI -serial stdio
```

Use a fresh writable OVMF vars file for each independent run. QEMU opens
a temporary overlay for `snapshot=on`, so the raw image is reusable.
On this host the default temporary directory was missing
(`/var/tmp/vl.*`). Setting `TMPDIR` to the output directory fixed it.
Keep `phys-bits=36` for this AMI rehearsal. Earlier runs with QEMU's
default physical address width placed the NVMe BAR at 512 GiB, outside
the range the guest mapped for its doorbell access.
[AMI experiment log](AKUMA_KERNEL_AMIS.md).

## Observed results

| Image | Serial result |
| --- | --- |
| Denver, 958 MiB ext2 root | OVMF loaded from NVMe, GRUB printed `AKUMA_AMI_GRUB`, and Denver mounted `/dev/nvme0n1p2` with two CPUs online. sshd reached `Listening on 0.0.0.0:22`. |
| Taoxichuan, 958 MiB ext2 root | The same boot sequence reached Taoxichuan and the sshd listener. |
| Denver on the EFI partition, Taoxichuan at `/boot/akuma` | GRUB loaded Taoxichuan from ext2 and it reached the sshd listener. |

The evidence is in `target/akuma-ami/net-fix/denver-large-boot.log`,
`taoxi-large-boot.log`, and `override-boot.log`. This command rehearses
firmware, the bootloader, NVMe, SMP, and userspace startup with networking
disabled. ENA, DHCP, and SSH sessions are exercised separately on EC2.

## On the yoga7, with KVM and with networking (2026-12-23)

The same Alpine QEMU 11.1.4, unpacked in `/opt/qemu` on the yoga7 and run through its musl loader,
was tried two ways ([YOGA7_VM_BOXES.md](YOGA7_VM_BOXES.md) §§ 4-5):

- **`-accel kvm` does not start.** QEMU opens Akuma's `/dev/kvm`, creates a VM, and stops at
  `kvm does not support KVM_CAP_DESTROY_MEMORY_REGION_WORKS ... failed to initialize kvm: Invalid
  argument`. The same happens under nested SVM. `/dev/kvm` implements what Firecracker uses, and QEMU
  requires more (FUTURE_WORK Y16).
- **TCG with user networking works but crawls.** An OpenBSD 8.0 guest (PC machine, virtio disk and
  NIC, `hostfwd`) boots its kernel, mounts root and starts its network, but it was still in
  `/etc/rc` after 45 minutes. The same image finishes in 72 s under TCG on Linux. The host stays
  idle: QEMU's vCPU thread spends 95 % of its time in `futex` waits averaging 4.3 ms (FUTURE_WORK
  Y17).

Two notes for running it: `snapshot=on` needs `/var/tmp` to exist, because QEMU did not use
`TMPDIR` there; and `-nodefaults` on `microvm` removes the serial port, so a `-serial stdio` guest
prints nothing.
