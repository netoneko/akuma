# Linux, NetBSD, FreeBSD and OpenBSD as boxes on the yoga7 (2026-12-23)

**Result.** Linux 5.10, NetBSD 11.0 and FreeBSD 15.2 run on the yoga7 as herd VM services under
Akuma's SVM hypervisor. Each box has a 1 GiB disk, 2048 MiB of RAM and one vCPU. Each boots in
10 to 21 s, takes DHCP from the hypervisor's gateway, reaches the internet over DNS, HTTP and
HTTPS, and answers ssh on a forwarded host port. None starts at boot: `herd enable vm-<name>`
starts a box and `herd disable` stops it. OpenBSD has no PVH entry, so it runs under QEMU with TCG
instead. On the yoga it boots its kernel, mounts root and starts its network, but it was still in
`/etc/rc` after 45 minutes, because QEMU's threads are slow to wake each other on Akuma (§ 4). QEMU's KVM accelerator does not start on Akuma's
`/dev/kvm` (§ 5).

The FUTURE_WORK item was Y13. Before this, no guest had run on the yoga7, and no BSD had passed
its root prompt as a guest anywhere ([`AKUMA_KVM_NETBSD_GUEST.md`](AKUMA_KVM_NETBSD_GUEST.md)).
Getting the three guests there took six hypervisor changes (§ 2). How to build, stage and run the
boxes is in [`overlays/yoga7/guests/README.md`](../../overlays/yoga7/guests/README.md).

## 1. What runs

| box | kernel | root | how it boots | ssh |
|---|---|---|---|---|
| `vm-linux` | Firecracker CI `vmlinux-5.10.233-no-acpi` (PVH, `VIRTIO_MMIO_CMDLINE_DEVICES`) | Alpine 3.25 minirootfs + dropbear, ext4 | herd VM service | 2224 |
| `vm-netbsd` | `netbsd-MICROVM` from the 11.0 release | `base` + `etc`, FFSv2 with `log` | herd VM service | 2225 |
| `vm-freebsd` | `AKUMA` = `FIRECRACKER` + `atpic` + an `attimer` hint, built from 15.2's `src.txz` | the release's `base`, GPT + UFS2 | herd VM service | 2226 |
| `vm-openbsd` | the 8.0 release's `bsd` | the release's `base`, minus the kernel relink kit; MBR + FFS | QEMU (TCG) as a herd service | 2227 |

Each guest prints one `GUEST-NETCHECK` line per probe to its console, which is the herd log:
`dhcp`, `clock` (set from an HTTP `Date:` header, because no RTC is modelled and HTTPS needs the
date), `dns`, `http`, `https`, then `done`. A boot therefore proves internet access from the log
alone.

The 6.1 Firecracker kernel was not usable: it is built without `VIRTIO_MMIO_CMDLINE_DEVICES`, so it
finds devices only through ACPI. A one-vCPU spec guest gets no ACPI. The 5.10 `no-acpi` build has
both PVH and command-line devices.

## 2. What the hypervisor lacked

Every one of these was found by running a guest under nested SVM on the workstation
(`overlays/yoga7/guests/rehearse.py`: QEMU microvm, `-accel kvm -cpu host,+invtsc`,
`kvm_amd nested=1`) before it went near the yoga.

1. **Linux at 2048 MiB faulted before it had an IDT.** The error was `#GP` with error code `0x72`
   while delivering vector 14. The PVH handoff pages sat under the top of low RAM, with
   `start_info` at `0x7fff_f000`, and Linux's early page tables map only the first GiB. The first
   fix capped them under 1 GiB (`plan_split`, `49836ef9`). Fix 5 below replaced that.
2. **The NIC never interrupted.** The virtio-net model returned `interrupt` from `process_tx` and
   `deliver_rx`, but nothing raised PIC line 6, so the guest's DHCP never saw an offer
   (`dhcp_offer=10`, guest `irq 6: 0`). `NetDev` now raises `NET_IRQ` on both paths, as does the
   owner's periodic `deliver_rx`.
3. **Linux's TSC calibration failed** ("Unable to calibrate against PIT"), because a PIT loop
   measures VM exits. Spec guests now get `tsc_early_khz=` on their command line, as the Linux
   rehearsal guest already did.
4. **NetBSD stopped at the first line of its userland console.** It writes COM1 with `rep outsb`,
   and the run loop refused string port I/O. `exitinfo::string_io` (host-tested) now plans an
   `INS`/`OUTS` exit: the element count (REP or one), the direction flag, the index register's new
   value, and at most 4096 elements per exit, after which RIP stays put and the guest re-executes
   the rest. 16- and 32-bit address sizes and FS/GS overrides are still refused, by name. Each
   element goes through the guest's page tables byte by byte (`guest_va_copy`), because an element
   may cross a page (`0f3a4303`).
5. **FreeBSD zeroed past the end of its RAM.** In a 768 MiB guest that was a nested page fault at
   `0x3020_0000` on `rep stosq`; at 2048 MiB it was `#DF`. FreeBSD's PVH path starts its page-table
   scratch above the highest block it was handed, and the handoff pages were the highest block. A
   service guest's handoff pages now sit at `0x5000..0x8000`, with the ACPI page at `0x4000` under
   them, the way Firecracker places them. The memory map leaves that hole out of RAM
   (`pvh::plan_low`). `0x8000` stays RAM because it is the Akuma guest's AP trampoline. The
   rehearsal guests keep the old layout.
6. **FreeBSD panicked in `pvclock_get_timecount`**, called from `xen_delay` during `start_TSC`.
   Without a TSC rate from CPUID, FreeBSD's PVH entry uses the Xen PV clock as its early `DELAY`,
   and there is none. A service guest now sees `CPUID.1:ECX.HV` and two hypervisor leaves:
   `0x4000_0000` (signature `Akuma-SVM-HV`, max leaf `0x4000_0010`) and `0x4000_0010` (TSC kHz,
   local-APIC bus kHz), the timing-leaf layout FreeBSD reads under any hypervisor. The signature
   matches no known hypervisor, so no guest takes a paravirtual path it would then find missing
   (`cpuid::hypervisor_leaf`).

Two guest-side settings complete the picture:

- **FreeBSD needs the 8254 named.** With ACPI off and no local APIC timer, FreeBSD panicked "No
  usable event timer found!". `freebsd/AKUMA` adds `hint.attimer.0.{at,port,irq}`.
- **Linux needs `noapic nolapic`.** Otherwise it touches the absent LAPIC page at `0xfee00020`,
  which is a fatal nested page fault.

The Akuma guest (2 vCPUs, ACPI) still boots to its sshd after every change above.

## 3. On the yoga7

The yoga7 ran boot entry 16 (`kvmctl kvmmem=3072 kvmcores=8,10`) with kernel `f4086ca9`, the
`yoga7` feature set, 28.3 MB. The kernels and disks were copied to p5's `/boot`, md5-checked, and
the boxes were tested one at a time:

| box | `GUEST-NETCHECK done` after | root used | ssh |
|---|---|---|---|
| Linux | 11 s | 9.7 MiB of 973 MiB | `Linux akuma-linux 5.10.233` |
| NetBSD | 21 s | 254 MiB of 993 MiB | `NetBSD akuma-netbsd 11.0 (MICROVM)` |
| FreeBSD | 10 s | 725 MiB of 992 MiB | `FreeBSD akuma-freebsd 15.2-RELEASE AKUMA` |

Each passed `dhcp ok 10.0.2.15`, the clock, `dns ok`, `http ok` and `https ok`. `herd disable`
stopped each one before the next was enabled. The old `vm-ami` service, an Akuma guest for the AMI
work, was disabled and removed from both the yoga and the overlay.

Copying 1 GiB disks over the yoga's wifi ran at about 0.7 MB/s. Sending them gzip-compressed
(9 MiB, 94 MiB and 265 MiB) and running `gunzip` on the Akuma side is the way to stage them.

## 4. OpenBSD under QEMU (TCG)

OpenBSD has no PVH entry, so the hypervisor cannot load it. It runs as an ordinary herd service:
Alpine's QEMU 11.1.4, unpacked in `/opt/qemu` and run through its musl loader as in
[`QEMU_ON_AKUMA.md`](QEMU_ON_AKUMA.md), with a PC machine, TCG, virtio disk and NIC, and user-mode
networking with `hostfwd` 2227 to 22 (`/etc/yoga7/vm-openbsd.sh`).

The disk is built by `openbsd-image.py`. QEMU boots the release's miniroot, and `set tty com0` is
typed into the boot loader through the monitor's `sendkey`, because the loader reads the keyboard
and there is no display. From there the script uses the serial console: it answers the installer
with Shell, and `openbsd/setup.sh` partitions, newfs-es, and unpacks `base`. The base set unpacks to
904 MiB, and 363 MiB of that is `usr/share/relink/kernel.tgz`, the kit OpenBSD relinks a new kernel
from at every boot. Without it the system uses 582 MiB of the 986 MiB filesystem. The cost is
one boot message: `reorder_kernel: failed`.

| where | `GUEST-NETCHECK done` after |
|---|---|
| workstation, QEMU + KVM | 24 s |
| workstation, QEMU + TCG | 72 s |
| yoga7 Akuma, QEMU + TCG | not reached: still in `/etc/rc`'s `reordering` after 45 min |

On the yoga, QEMU boots OpenBSD's kernel, mounts root and starts the network, but it moves slowly,
and the load average stays at 0. After 14.5 minutes (871 s), the kernel's per-process statistics
for the QEMU threads read:

```
CPU 0/TCG   futex=193210 (826636 ms)  clock_gettime=19180107  write=152892
main loop   ppoll=391253 (867497 ms)  futex=206653  read=163204
```

The vCPU thread spent 95 % of its life in `futex` waits averaging 4.3 ms, about 200 a second. The
main loop's `ppoll` averaged 2.2 ms. The TCG thread had 48 s of CPU after 25 minutes, so the guest is
bound by how long one QEMU thread takes to wake another, not by CPU. This is the same cost as the
millisecond-scale futex wake latency recorded for `wakelat`. The TCG runs in
[`QEMU_ON_AKUMA.md`](QEMU_ON_AKUMA.md) booted a whole Akuma under it, so QEMU works; it is slow
whenever the guest does I/O. The OpenBSD box is staged on the yoga (`/boot/openbsd.img`,
`/opt/qemu`, `vm-openbsd` in `available/`) for the rerun once that is fixed (FUTURE_WORK Y17).

## 5. QEMU with `-accel kvm`

On the yoga, and the same under nested SVM:

```
qemu-system-x86_64: -accel kvm: kvm does not support KVM_CAP_DESTROY_MEMORY_REGION_WORKS
Please upgrade to at least kernel 4.5.
qemu-system-x86_64: -accel kvm: failed to initialize kvm: Invalid argument
```

QEMU opens `/dev/kvm`, reads the API version (12), creates a VM and asks `CHECK_EXTENSION` for a
run of capabilities. It gives up at the first required one that Akuma answers 0 (`0x15`). The
`/dev/kvm` node implements the subset an unmodified Firecracker uses
([`AKUMA_FIRECRACKER_KVM.md`](AKUMA_FIRECRACKER_KVM.md)). QEMU's KVM path needs more: further
capabilities first, then the vCPU state and irqchip ioctls Firecracker never calls. It is a
FUTURE_WORK item, not a fix in this change. The ioctl trace is in the kernel log under `[kvmapi]`.

## 6. Open

- **Thread wake latency makes QEMU TCG slow on Akuma** (§ 4, FUTURE_WORK Y17). The futex and `ppoll` statistics
  above are the evidence. Neither wait should take milliseconds on an idle 16-thread machine.
- **QEMU's KVM accelerator** (§ 5, Y16).
- **The battery cost of an idle guest** (what is left of Y13) was not measured. An idle box's vCPU halts, and
  the hypervisor's host timer follows the guest's next deadline.
- **More than one box at a time** still needs a second `/dev/kvm0`-class VM.
- **The yoga's FreeBSD is a custom kernel.** No release kernel has virtio-mmio, so a new FreeBSD
  release means rerunning `freebsd-image.py`.

## Background

- [`AKUMA_KVM_NETBSD_GUEST.md`](AKUMA_KVM_NETBSD_GUEST.md): NetBSD to its root prompt on the ryzen.
- [`AKUMA_KVM_LINUX_GUEST.md`](AKUMA_KVM_LINUX_GUEST.md), [`AKUMA_KVM_AKUMA_GUEST.md`](AKUMA_KVM_AKUMA_GUEST.md):
  the hypervisor's first guests.
- [`KVM_GUEST_4GIB_PVH_HANDOFF.md`](KVM_GUEST_4GIB_PVH_HANDOFF.md): the earlier rule that the handoff pages
  sit in low RAM.
- [`KVM_OUTBOUND_NETWORKING.md`](KVM_OUTBOUND_NETWORKING.md): the gateway the boxes reach the internet through.
- [`QEMU_ON_AKUMA.md`](QEMU_ON_AKUMA.md), [`AKUMA_FIRECRACKER_KVM.md`](AKUMA_FIRECRACKER_KVM.md).
