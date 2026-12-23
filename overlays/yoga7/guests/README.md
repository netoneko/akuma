# yoga7 VM boxes: Linux, NetBSD, FreeBSD (and OpenBSD under QEMU)

Three guests for the yoga7's own hypervisor (boot entry 16: `kvmctl kvmmem=3072 kvmcores=8,10`).
Each guest has a 1 GiB root disk and 2048 MiB of RAM, with one vCPU on core 8. The boxes are herd
services in `rootfs/etc/herd/available/`, and none starts at boot. `/dev/kvm0` holds one VM, so
start one box at a time:

| box | service | kernel (`/boot/`) | disk (`/boot/`) | ssh |
|---|---|---|---|---|
| Linux 5.10 (Firecracker CI, no ACPI) + Alpine 3.25 | `vm-linux` | `linux-vmlinux` | `linux.img` (ext4) | host port 2224 (dropbear) |
| NetBSD 11.0 (`netbsd-MICROVM`) | `vm-netbsd` | `netbsd-microvm` | `netbsd.img` (FFSv2, log) | host port 2225 |
| FreeBSD 15.2 (`freebsd/AKUMA`) | `vm-freebsd` | `freebsd-kernel` | `freebsd.img` (GPT, UFS2) | host port 2226 |
| OpenBSD 8.0, under QEMU (KVM or TCG) | `vm-openbsd` | in the disk | `openbsd.img` (MBR, FFS) | host port 2227 |

OpenBSD has no PVH entry, so `vm-openbsd` is not a VM service. It is an ordinary herd service that
runs QEMU (`/etc/yoga7/vm-openbsd.sh`), so it works on any boot entry. On a `kvmctl` entry (16, 17)
QEMU uses Akuma's `/dev/kvm` and the guest finishes its network check about a minute after QEMU starts
(`docs/archive/QEMU_KVM_ACCEL.md` § 7). Elsewhere it falls back to TCG, which had not finished
`/etc/rc` after 45 minutes (`docs/archive/YOGA7_VM_BOXES.md` § 4). That was before two socket bugs
that stalled slirp's DNS were fixed (`docs/archive/MSG_ERRQUEUE_ATE_DATAGRAMS.md`); it has not been
measured since.

```sh
herd enable vm-netbsd                 # starts it; console: /var/log/herd/vm-netbsd.log
ssh -p 2225 root@<yoga>               # the keys given to the image builder
herd disable vm-netbsd                # stops it; then enable the next one
```

All three use `vm_outbound = true`: the guest's TCP and DNS leave through the host (gateway
10.0.2.2, DNS 10.0.2.3, the guest is 10.0.2.15 by DHCP). There is no ICMP, so `ping` fails by
design. At boot each guest prints one `GUEST-NETCHECK` line per probe to its console:
`dhcp`, `clock` (set from an HTTP `Date:` header, because there is no RTC and HTTPS needs the
date), `dns`, `http`, `https`, then `done`. The herd log alone shows whether the box reached the
internet.

## Building the images

These scripts run on a Linux workstation as an ordinary user. They need curl, fakeroot,
e2fsprogs, `qemu-system-x86_64` with KVM and python3-pexpect.

```sh
G=overlays/yoga7/guests
# Linux: Firecracker's CI kernel (PVH, virtio-mmio from the command line) and an Alpine root.
curl -fLo vmlinux https://s3.amazonaws.com/spec.ccfc.min/firecracker-ci/v1.11/x86_64/vmlinux-5.10.233-no-acpi
sh $G/linux-image.sh linux.img ~/.ssh/id_ed25519.pub

# NetBSD: the release's MICROVM kernel. The root is built by NetBSD itself, from the live image.
#   cdn.netbsd.org/pub/NetBSD/NetBSD-11.0/amd64/binary/kernel/netbsd-MICROVM.gz, images/11.0/NetBSD-11.0-amd64-live.img.gz
python3 $G/netbsd-image.py netbsd.img NetBSD-11.0-amd64-live.img netbsd-MICROVM ~/.ssh/id_ed25519.pub

# FreeBSD: no release kernel boots here, so the official VM image builds freebsd/AKUMA
# (FIRECRACKER + the 8259 and 8254) from src.txz. This takes about 5 minutes on 8 cores.
#   download.freebsd.org/releases/VM-IMAGES/15.2-RELEASE/amd64/Latest/FreeBSD-15.2-RELEASE-amd64-ufs.raw.xz
python3 $G/freebsd-image.py freebsd.img freebsd-kernel FreeBSD-15.2-RELEASE-amd64-ufs.raw ~/.ssh/id_ed25519.pub

# OpenBSD: the release's miniroot installs it; the base set loses the kernel relink kit to fit 1 GiB.
python3 $G/openbsd-image.py openbsd.img ~/.ssh/id_ed25519.pub

# QEMU for vm-openbsd: Alpine's, unpacked as a tree (/opt/qemu on the yoga), with apk.static under
# fakeroot as linux-image.sh does (minirootfs, then `apk add qemu-system-x86_64`, about 93 MB).
```

Check each download against the release's checksum list before you use it. The NetBSD, FreeBSD and
OpenBSD builders check their own downloads.

## Rehearsing before the yoga

`rehearse.py` boots the amd64 Akuma kernel under QEMU with nested SVM (`kvm_amd nested=1`), with
a host root holding herd, the service config and the guest files. It passes when the guest's
log has `GUEST-NETCHECK done` and no `FAIL` probe:

```sh
cargo build -p akuma --target x86_64-unknown-none --release --no-default-features --features headless,kvm,no-tests
sed 's/^vm_cores = 8$/vm_cores = 2/' overlays/yoga7/rootfs/etc/herd/available/vm-freebsd.conf > /tmp/vm-freebsd.conf
python3 $G/rehearse.py /tmp/vm-freebsd.conf freebsd-kernel=/boot/freebsd-kernel freebsd.img=/boot/freebsd.img
```

The rehearsal reserves cores 2 and 3 (`kvmcores=2,3`), so `vm_cores` must name one of them.
A `/dev/kvm` VMM (QEMU with `-accel kvm`) needs its guest RAM inside the `kvmmem=` reserve as one
block, and the rehearsal's 6 GiB machine has no contiguous 3 GiB below the 4 GiB hole: pass
`--kvmmem 2048`. QEMU's user network also needs an `/etc/resolv.conf` in the host root, and a box
script needs `/bin/sh` (add `~/busybox-x86_64=/bin/sh`); `docs/archive/QEMU_KVM_ACCEL.md` § 5.

## Staging on the yoga

Copy each kernel and disk to p5's `/boot/` under the names in the table, check the md5 on both
sides (over the yoga's wifi, send the disks gzip-compressed and `gunzip` them on the Akuma side: a raw
1 GiB copy runs at about 0.7 MB/s), and copy the `vm-*.conf` files to `/etc/herd/available/`. `build.sh` lays the configs onto
`root.img` already. Boot entry 16. Do not enable a box in `enabled/` unless it should start at
every boot.

## Verify

- `herd enable vm-linux`. Within 30 s, `/var/log/herd/vm-linux.log` shows `GUEST-NETCHECK done`
  with `dhcp ok`, `dns ok`, `http ok` and `https ok`.
- `ssh -p 2224 root@<yoga> uname -a` answers from inside the guest.
- `herd disable vm-linux`. `herd status` then shows the service stopped. Do the same for the
  next box.

Background: `docs/archive/YOGA7_VM_BOXES.md`.
