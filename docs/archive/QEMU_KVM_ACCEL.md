# QEMU's KVM accelerator on Akuma's `/dev/kvm` (2026-12-23, in progress)

**Goal.** Run an unmodified QEMU (Alpine's 11.1.4, the tree the yoga7 already carries in
`/opt/qemu`) with `-accel kvm` on Akuma's `/dev/kvm`, so a guest with no PVH entry (OpenBSD, any
BIOS-booted system) runs at hardware speed instead of under TCG. Today QEMU stops at
`kvm does not support KVM_CAP_DESTROY_MEMORY_REGION_WORKS` (FUTURE_WORK Y16,
[`YOGA7_VM_BOXES.md`](YOGA7_VM_BOXES.md) § 5).

**Provenance rule.** No QEMU or Linux source, header or document (`api.rst` is GPL too) is read.
The protocol is taken the way [`AKUMA_FIRECRACKER_KVM.md`](AKUMA_FIRECRACKER_KVM.md) took
Firecracker's: by running the unmodified program and recording what it does. Architectural
contents (the local-APIC register page, the FXSAVE/XSAVE image, segment attributes, the MSI address
and data format) come from AMD's APM.

## 1. Method: watch QEMU on Linux KVM

`scripts/kvm/kvmtap.c` is a preload shim for QEMU's musl loader
(`ld-musl-x86_64.so.1 --preload kvmtap.so ...`). For every ioctl of type `0xAE` it logs the
request word, the argument bytes before the call and the bytes the kernel wrote back. Two
environment knobs turn it from a recorder into an experiment on real KVM:

- `KVMTAP_KEEPCAPS=3,4,...`: every `CHECK_EXTENSION` for a capability not in the list answers 0;
- `KVMTAP_DENY=4010aeab,...`: those request words fail with `ENOTTY` without reaching the kernel.

With them, the smallest surface QEMU accepts can be found on Linux, where every answer the shim
does not change is a correct one, before any Akuma code is written. The guest throughout is the
OpenBSD 8.0 box disk from `overlays/yoga7/guests/openbsd-image.py` (PC machine, SeaBIOS, virtio
disk and NIC, user networking); it passes when its console prints `GUEST-NETCHECK done`.

## 2. What QEMU needs

**Machine options.** `-M pc,kernel-irqchip=split,smm=off -vga none`:

- `kernel-irqchip=split` keeps the 8259 pair, the I/O APIC and the 8254 in QEMU and only the
  local APIC in the kernel. QEMU then delivers device interrupts as `SIGNAL_MSI` (19,618 in one
  boot) and the 8259's output as `INTERRUPT` (96). The default (`on`) wants an in-kernel PIC, I/O
  APIC and PIT with `IRQ_LINE_STATUS` and GSI routing to the I/O APIC; `off` is refused even by
  Linux 7.2 ("KVM does not support userspace APIC").
- `smm=off` removes `KVM_SMI` (4,179 calls in a default boot) and the second address space.
- `-vga none` removes the dirty-log calls the VGA framebuffer makes.

On Linux this configuration boots the OpenBSD box to `GUEST-NETCHECK done` in 23 s.

**Capabilities.** QEMU starts, and the guest passes, with only these answered (the rest 0). Each
was found by hiding all of them and adding back the one QEMU named in its refusal:

| cap | name (as strace prints it) | | cap | name |
|---|---|---|---|---|
| 0x00 | IRQCHIP | | 0x24 | IOEVENTFD |
| 0x03 | USER_MEMORY | | 0x25 | SET_IDENTITY_MAP_ADDR |
| 0x04 | SET_TSS_ADDR | | 0x27 | ADJUST_CLOCK |
| 0x07 | EXT_CPUID | | 0x28 | INTERNAL_ERROR_DATA |
| 0x09 | NR_VCPUS | | 0x29 | VCPU_EVENTS |
| 0x0a | NR_MEMSLOTS | | 0x32 | DEBUGREGS |
| 0x0e | MP_STATE | | 0x33 | X86_ROBUST_SINGLESTEP |
| 0x15 | DESTROY_MEMORY_REGION_WORKS | | 0x37 | XSAVE |
| 0x19 | IRQ_ROUTING | | 0x42 | MAX_VCPUS |
| 0x1e | JOIN_MEMORY_REGIONS_WORKS | | 0x4d | SIGNAL_MSI |
| 0x1f | MCE | | 0x7a | IOEVENTFD_ANY_LENGTH |
| 0x20 | IRQFD | | 0x88 | IMMEDIATE_EXIT |

Without `IRQCHIP` (0) QEMU refuses with "KVM does not support userspace APIC", even with
`kernel-irqchip=split`.

**Requests.** What QEMU then issues, and what happens when each is refused (`KVMTAP_DENY`):

| request | word | calls | refused |
|---|---|---|---|
| `SET_USER_MEMORY_REGION` | 4020ae46 | 36 | (required) |
| `SIGNAL_MSI` | 4020aea5 | 19,618 | (required) |
| `SET_GSI_ROUTING` | 4008ae6a | 152 | (required) |
| `IRQ_LINE` | 4008ae61 | 68 | abort: `kvm_set_irq` |
| `INTERRUPT` | 4004ae86 | 96 | (required) |
| `IRQFD`, `IOEVENTFD` | 4020ae76, 4040ae79 | 2, 64 | (required) |
| `ENABLE_CAP` | 4068aea3 | 2 | (the first enables cap 0x79, the split irqchip, with 24 pins) |
| `SET_TSS_ADDR`, `SET_IDENTITY_MAP_ADDR` | ae47, 4008ae48 | 1, 1 | QEMU fails to initialize |
| `GET_MSR_INDEX_LIST` | c004ae02 | 2 | QEMU fails to initialize |
| `GET_SUPPORTED_CPUID`, `SET_CPUID2` | c008ae05, 4008ae90 | 8, 1 | (required) |
| `X86_GET_MCE_CAP_SUPPORTED`, `X86_SETUP_MCE` | 8008ae9d, 4008ae9c | 2, 1 | vCPU init fails |
| `GET/SET_REGS`, `GET/SET_SREGS` | ae81/82, ae83/84 | 2-3 each | (required) |
| `GET/SET_XSAVE`, `SET_XCRS` | 9000aea4/5000aea5, 4188aea7 | 2-3 each | "Failed to set XSAVE" |
| `GET/SET_VCPU_EVENTS` | 8040ae9f/4040aea0 | 2-3 | "Failed to set vCPU events" |
| `GET/SET_MP_STATE` | 8004ae98/4004ae99 | 2 | "Failed to set MP state" |
| `GET/SET_DEBUGREGS` | 8080aea1/4080aea2 | 2-3 | "Failed to set debug registers" |
| `GET/SET_ONE_REG` | 4010aeab/4010aeac | 2-3 | "Failed to set KVM type registers" |
| `GET/SET_MSRS` | c008ae88/4008ae89 | 3/8 | (required; one `SET_MSRS` carries 135 entries) |
| `GET/SET_LAPIC` | 8400ae8e/4400ae8f | 2/1 | "Failed to get APIC" |
| `SET_VAPIC_ADDR` | 4008ae93 | 1 | abort |
| `GET/SET_CLOCK` | 8030ae7c/4030ae7b | 2/1 | abort |
| `TPR_ACCESS_REPORTING` | c028ae92 | 2 | **tolerated** |
| `GET_STATS_FD` | aece | 1 | **tolerated** |

**Memory slots.** The 36 `SET_USER_MEMORY_REGION` calls are not a one-time layout. SeaBIOS
toggles the 0xC0000-0xFFFFF shadow (PAM) at runtime, and QEMU answers each toggle by deleting and
re-adding slots at **4 KiB granularity**, the same host range appearing in more than one slot
(the BIOS ROM is mapped at 0xFFFC0000 and its top 128 KiB again at 0xE0000). Slots also sit in
the 3-4 GiB window (the BIOS at 0xFFFC0000, a NIC option ROM at 0xFEB80000).

## 3. What Akuma's `/dev/kvm` lacks

Akuma's `/dev/kvm` implements the 22 requests Firecracker uses
([`AKUMA_FIRECRACKER_KVM.md`](AKUMA_FIRECRACKER_KVM.md)): an in-kernel PIC, PIT and LAPIC, irqfd,
ioeventfd, and port-I/O and MMIO exits through the run page. Against the list above:

1. **Memory slots** are set once, 2 MiB aligned, outside 3-4 GiB, eight of them, and mapped into
   the nested page table only at the first `RUN`. QEMU needs 4 KiB slots that change at runtime
   and alias each other.
2. **Interrupts**: no MSI delivery into the LAPIC, no GSI routing table, no `INTERRUPT` and no
   interrupt-window exit; the in-kernel PIC and PIT must step aside in split mode.
3. **vCPU state**: no XSAVE/XCRS, events, MP state, debug registers, `ONE_REG`, clock or MCE
   requests; a 48-entry MSR store where QEMU sets 135.
4. **Exits**: string port I/O ends the run with an internal error.

## 4. Plan

1. **`qemuprobe`**: a static program that makes the calls QEMU makes, with the arguments QEMU
   passes, and runs a small guest through each exit and interrupt path QEMU depends on. It runs on
   Linux KVM as the reference and on Akuma under nested SVM, so a missing piece is found in
   seconds instead of from a QEMU abort.
2. Implement on Akuma until the probe passes nested.
3. QEMU itself nested (`rehearse.py`), then on the yoga7.

## 5. What was built (2026-12-23)

`userspace/probes/amd64/qemuprobe/` passes 80 of 80 on Linux KVM and, after the work below, 80 of 80
on Akuma under nested SVM (`rehearse.py qemuprobe.conf ./qemuprobe=/bin/qemuprobe --expect
"qemuprobe:" --kvmmem 2048`; it started at 15 of 80).

- **Backings and a rebuilt table** (`akuma-kvm-amd64` `api.rs`). A memslot's VMM range is a
  *backing*: carved from the reserve once and remapped (`remap_user_to_phys`). A slot inside an
  existing backing reuses it at the right offset (QEMU registers its whole RAM first, then splits
  it). A new range that *encloses* backings (QEMU's 128 KiB 0xE0000 ROM alias is registered before
  the 256 KiB BIOS that holds it) gets a new backing; the remap copies the old bytes and
  `Table::rebase` moves the slots. A range that straddles a backing is refused. Every slot change
  bumps a generation; a vCPU whose generation is stale takes a newly built `Npt` before its next
  entry (`Guest::set_npt` flushes its ASID). `Npt::share_ram` lets successive tables hold one
  `Arc<GuestRam>`; `Npt::map_ram_as` maps a `READONLY` slot without write permission, so a store to a
  ROM is an MMIO exit as the VMM expects.
- **Split platform** (`api/platform.rs`). `ENABLE_CAP` 0x79 makes a platform with only the local
  APICs: every port is the VMM's. `SIGNAL_MSI`, `IRQ_LINE` and irqfd go through the GSI routing
  table (`akuma-kvm-abi::irq`) into the destination LAPIC. `INTERRUPT` holds the VMM's 8259 vector in
  the vCPU, offered after the LAPIC's. `request_interrupt_window` exits (7) at once when `IF` is set
  and there is no shadow, else arms a virtual INTR with the `VINTR` intercept. Every exit to the VMM
  publishes `ready_for_interrupt_injection`, `if_flag`, `cr8` and `apic_base`.
- **The I/O APIC EOI exit.** GSIs below `ENABLE_CAP`'s pin count (24) are the VMM's I/O APIC pins.
  When the guest EOIs a vector that one of them sends *level-triggered* (MSI data bit 15), the run
  ends with exit **26**, the vector in the union's first byte, and QEMU clears the pin's Remote IRR.
  Without it the guest gets one interrupt per level pin: OpenBSD's com0 (pin 4, level, vector 0x90)
  sent the 16 bytes of its FIFO and then waited forever, which looked like a hang in fsck. The number
  and layout were observed with kvmtap's new run-page hook on Linux KVM (`EXIT fd=17 reason=26 union
  90 ...`), not taken from a header.
- **vCPU state**: `GET_REGS`, the architectural reset state for a new vCPU, XSAVE (the legacy area
  and the header; the kernel copies 576 bytes and zero-fills the rest of the 4 KiB image), XCRS,
  events (all zero), MP state, debug registers, `ONE_REG` (8-byte ids), clock (uptime plus the
  `SET_CLOCK` offset), MCE (10 banks), `GET/SET_LAPIC` (the register page as the guest reads it), and
  `GET/SET_MSRS` walked 32 entries at a time (a zero written to an MSR not held takes no slot).
  `GET_MSR_INDEX_LIST` names 16 MSRs; the supported CPUID sets `EDX.APIC`.
- **Exits**: `INS`/`OUTS` with 16-, 32- and 64-bit addressing and segment bases, one page and the
  run page's data area per exit (a longer `rep` resumes by re-executing). Instruction fetch adds the
  `CS` base outside 64-bit mode. The MMIO decoder gained `A0-A3` (`moffs`) and a 32-bit mode
  (`mmio::decode_32`: no REX, 4-byte `moffs`); 16-bit code is refused with internal error 5.
- **Logging**: the first 600 ioctls in full, then only refusals (QEMU sends tens of thousands of
  `SIGNAL_MSI`s). The idle trace (every 4000 idle turns) adds the `IRQ_LINE` and EOI-exit counts, the
  `SIGNAL_MSI` count per vector and the level/edge vector of each I/O APIC pin route.
- **`SET_GSI_ROUTING` is atomic**: the entries are read into a staging table that is swapped in under
  one lock. Writing the live table entry by entry would drop an `IRQ_LINE` or an EOI that lands mid-way,
  and the VMM's I/O APIC would keep that pin's Remote IRR set for good.

**Result, nested** (Linux KVM, then Akuma in a QEMU `microvm`, then Alpine's QEMU with `-M
pc,kernel-irqchip=split,smm=off -vga none -accel kvm -cpu host -m 1024` on Akuma, then OpenBSD 8.0):
SeaBIOS, the OpenBSD kernel with MSI-X virtio, fsck, rc and DHCP, to `login:`. Slow at three levels
of virtualization.

**Result, on the yoga7** (one level: Akuma on the laptop, entry 17, `vm-openbsd.sh`'s KVM branch with
`-m 2048`): SeaBIOS, the kernel, fsck and rc within a minute of starting, then a stop during rc's library
relink, after `reordering: ld.so libc libcrypto ssh-agent smtpd-ca`, at the same point in every run. While
stopped the vCPU is mostly in `HLT`, disk MSIs (vector 0x33) still arrive, the LAPIC has nothing pending
(`lapic=0xffff ppr=0x0`), and the guest reads the HPET counter (an MMIO exit to QEMU each time) about 800
times a second. Ruled out, each by a run: QEMU's ioeventfds (`-global virtio-blk-pci.ioeventfd=off`), the
host's flushes (`cache=unsafe`), guest memory (1024 and 2048 MiB), the serial backend (`-serial file:`),
and a cross-thread eventfd wakeup on Akuma (a static test program: `ppoll` wakes 100.0 ms after a write at
100 ms). The same image under the same QEMU on Linux KVM boots to `GUEST-NETCHECK done` in 26 s. The
nested runs stopped in the same step once and got past it once (to `login:` in 570 s).

**The clock, second round.** OpenBSD was reading the HPET because it had no TSC rate: its AMD
P-state method covers families 0x17 and 0x19 only (the yoga is 0x1A), and the KVM timing leaf
`0x40000010` that its `pvbus0: KVM` path reads is filled by QEMU only from `GET_TSC_KHZ` (cap 0x3d),
which Akuma did not answer (OpenBSD `sys/arch/amd64/amd64/tsc.c`, ISC). `/dev/kvm` now answers it
with the host TSC rate, and `vm-openbsd.sh` asks for `-cpu host,+invtsc` (QEMU leaves invariant TSC
out of `-cpu host` by default). The guest prints `cpuid 80000007 edx=100<ITSC>` and the HPET exits are
gone (a third of the exits at the same point). **The stop is unchanged**: a fresh copy of the image
stops after `smtpd-ca` as before. Seen while stopped: the vCPU in `HLT` with LAPIC timer deadlines
under 10 ms, one disk MSI every ~5 s, QEMU's main and vCPU threads nearly idle, disk worker threads
coming and going. Also ruled out: a lost condvar wakeup (a 4-thread pool test on the yoga, 2000 jobs,
worst 3.2 ms with the guest running) and the LAPIC timer rate (OpenBSD takes 1 GHz from the leaf;
`akuma_svm_amd64::lapic::BUS_HZ` is 1 GHz). One run ended `file system full`: the yoga's image had
been through eight boots killed mid-relink; it was replaced by a fresh copy (the old one is kept as
`/root/openbsd-used.img` on the yoga).

**Open.**
- The relink stop above. Next: compare a Linux-KVM run and an Akuma run exit by exit around it
  (kvmtap's run-page hook on Linux, the evring on Akuma), and try OpenBSD on the TSC instead of the
  HPET (invariant TSC is filtered from the guest's CPUID).
- QEMU's main thread runs about 628,000 syscalls a second on Akuma (`ppoll` and `recvfrom` 21
  million times each in 268 s): something it polls reads as ready when it is not. That costs a core
  and slows the guest's network.
- A store to a `READONLY` slot by a string move (`rep movs`) or in 16-bit code stops with an
  internal error rather than exiting to the VMM.
- Logical-destination and broadcast MSIs go to processor 0's LAPIC; one vCPU is all that was tested.

## Background

- [`YOGA7_VM_BOXES.md`](YOGA7_VM_BOXES.md) § 5: the first attempt and its refusal.
- [`QEMU_ON_AKUMA.md`](QEMU_ON_AKUMA.md): QEMU with TCG on Akuma.
- [`AKUMA_FIRECRACKER_KVM.md`](AKUMA_FIRECRACKER_KVM.md): how the Firecracker subset was read off
  the wire.
- `scripts/kvm/kvmtap.c`: the census shim (build and use in its header).
