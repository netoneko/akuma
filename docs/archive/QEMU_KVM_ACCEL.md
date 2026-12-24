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

## 6. The relink stop: a halted vCPU saw each disk completion a tick late

**Method.** `scripts/kvm/kvmtap.c` gained a stats mode (`KVMTAP_STATS=1`): one line a second with the
count of each `/dev/kvm` request and exit reason and the busiest ports and MMIO addresses. The same
QEMU (Alpine's tree), command line (`-cpu host,+invtsc`, `snapshot=on`) and image ran on Linux KVM on
the workstation and on Akuma on the yoga, each console line stamped with `CLOCK_MONOTONIC`.

**Linux.** The whole boot takes 21 s; rc's relink takes about 2 s, during which QEMU sends 6,500 to
10,500 `SIGNAL_MSI`s a second (disk completions) and the vCPU returns to QEMU a few hundred times a
second: the guest is computing.

**Akuma, before.** From `starting network` on, QEMU sent about 100 `SIGNAL_MSI`s a second and the vCPU
did not return to QEMU at all for whole seconds: the guest was halted between disk completions, so
every request round trip took about 10 ms. Later the rate fell to under 40 a second with gaps of 10 s.

**Why 10 ms.** Two kernel properties, each measured on the yoga with a static test
(`userspace/probes/amd64/wakelat`, `wakelat CORE`: 200 sleeps of 1 ms on `CORE`, then 200 eventfd wakes of a thread on `CORE` by a
writer on core 0):

| | core 1 | core 8 (reserved, `kvmcores=8,10`) |
|---|---|---|
| 1 ms sleep, overshoot | 8.3 ms mean, 10.9 worst | 9.0 ms mean, 10.9 worst |
| eventfd wake from core 0 | 0.04 ms mean | 6.8 ms mean, 8.9 worst |

(Linux, same binary: 0.08 ms and 0.10 ms.) A deadline park (`sched::block_until_deadline`) wakes at
the host tick, not at its deadline, on every core. And a wake IPI (`smp::kick_halted_core`, which
`threading`'s wake raises) interrupts the *first* halted core it finds, which is not the core a
thread pinned elsewhere can run on: a reserved core's thread waits for its own tick. The `/dev/kvm`
vCPU's idle loop parked for "at most 1 ms" and nothing woke it when QEMU posted an interrupt, so each
completion waited for the tick.

**Fix.** The vCPU's idle loop records its thread and core (`IDLE_AT`) and a `POKE` flag (re-read with
interrupts masked before it parks); `SIGNAL_MSI`, `IRQ_LINE` and `INTERRUPT` call `kick_idle`, which
sets the flag, wakes that thread by name and IPIs that core (`smp::kick_core`). With it the relink ran
at about 3,000 completions a second.

**And then it stopped earlier.** With the kick the relink began at about 2,800 completions a second
and stopped within 3 s, at `libc`: then gaps of 7, 6 and 14 s with no request from QEMU at all, a burst,
and from then on 2 MSIs every ~31 s (OpenBSD's syncer). The vCPU's local APIC was clean throughout
(nothing pending, nothing in service, timer due within milliseconds): the guest was idle, waiting on
a disk request whose completion it never heard of, until a later write's interrupt made its handler
read the ring again. **The cause: a lost MSI.** The run loop acknowledged an offered vector (IRR to
ISR) only after the exit, but the guest takes the virtual interrupt and runs its whole handler inside
the entry (its EOI is the exit). A `SIGNAL_MSI` for the same vector that QEMU's thread posted while
the handler ran set the IRR bit again, and the late acknowledge cleared it. If that completion came
after the handler had read the used ring, it was gone. The kick did not cause it; it made completions
fast enough to hit it within seconds instead of minutes, and every earlier stop (at `smtpd-ca`) has
the same signature. *(Corrected 2026-12-23: the race is real and its fix stands, but it was not what
stopped the relink. The stops were DNS timeouts; see "What the guest waits on" below and § 7.)*

**Fix 2.** A local APIC vector is acknowledged when it is injected, and `Lapic::unacknowledge` puts it
back if the guest leaves without taking it (`V_IRQ` still set): a request raised meanwhile then stays
pending and is delivered after the EOI, as on hardware. Host tests:
`lapic::tests::a_request_raised_while_its_handler_runs_survives` and
`an_injection_the_guest_did_not_take_is_requested_again`.

**Fix 2 did not end it.** The next run stopped at the same place. QEMU's monitor
(`-monitor tcp:127.0.0.1:4444,server,nowait`, read with `nc`) at the stop: the disk queue has nothing
in flight (`last_avail_idx` = `used_idx` = 13903, and the avail index in guest memory, `xp` of the
ring, is 0x364f = 13903 too), the network queues are idle, and QEMU's I/O APIC has no pin with Remote
IRR set (so the console's level interrupt, pin 4, is not wedged). With the vCPU's LAPIC clean and its
timer firing, the guest is idle with no device work outstanding: some process waits on something
that is not a device. Next: have the guest report its own process table (`ps -axl` with wait
channels) from a job started before rc's relink.

**What the guest waits on: DNS.** A copy of the image with a watchdog in `/etc/rc` (started just
before `reorder_libs`; every 15 s `ps -axo pid,ppid,stat,wchan,...` and `vmstat -i` to a file and the
console) shows at the stop: the watchdog itself on time (guest timers and console fine), clock
interrupts at 95/s, and rc waiting on `install.sh`, which runs the relinked `./smtpd-ca -V` as a
sanity check. That process sits in `kqread` (OpenBSD's `poll`) with no CPU time. Under `ktrace` on
Linux KVM, `smtpd-ca -V` resolves the host's own name (`akuma-openbsd`, A and AAAA) through QEMU's
user-network DNS at 10.0.2.3 and exits in milliseconds; under Akuma every query times out (5 s each,
then retried), so each relinked `smtpd-*` binary costs minutes, and the earlier "stops" were this
(the nested run that finished in 570 s was the same chain, run to the end).

Where the answer is lost: not on Akuma's network. A preload shim on QEMU's socket calls shows QEMU
sending each query to 1.1.1.1 and reading the 106-byte answer about 7 ms later (`recvmsg`). The
answer never reaches the guest: the NIC's receive queue has delivered 3 frames all boot (the DHCP
replies, broadcast) and stays at `used_idx` 3 with 64 buffers posted. Not the cause: the network
ioeventfds (`ioeventfd=off` on the NIC: the same), the guest's MAC (52:54:00:12:34:56, as on Linux).
The guest negotiated `CTRL_RX`/`CTRL_VQ` (QEMU then filters received frames by the rx mode and MAC
table the guest set through the control queue), so the unicast answers may be filtered or queued in
QEMU. Next: QMP `query-rx-filter`, and `-object filter-dump` on the netdev to see whether the answers
reach the NIC model. *(Answered in § 7: they never left slirp. Neither the receive filter nor the NIC
was involved; `ctrl_rx=off` made no difference.)*

**Also seen:** a `ppoll` on a loopback UDP socket once missed a datagram another thread sent it (6 s
timeout, result 0) while `epoll_wait` got the same at 100 ms; a repeat passed. Not chased.

**Tried and dropped:** halting the vCPU's own core in the idle loop (`lapic::arm_oneshot_in_us` then
`sched::allow_tick`, the shape of `linux::machine`'s service loop) to get 1 ms deadlines. The run
stopped earlier than before (at `libc`), with QEMU silent for 30 s at a time: `allow_tick` calls
`lapic::arm_deadline`, whose first act is `restore_periodic`, which cancels a one-shot armed just
before it, and something in that bracket lost the guest's own timer wakeups. Not chased further.

**Open.**
- The tick-granular deadline park and the mis-aimed wake IPI were kernel-wide (any thread pinned to a
  reserved core, any short sleep). Fixed 2026-12-23 in the scheduler: a wake and a deadline both ring
  the woken thread's own core; 1 ms sleep 9 ms -> 0.15 ms, core 8 eventfd 6.8 ms -> 0.03 ms
  (`SCHED_WAKE_TARGETING.md`).
- The guest's own LAPIC timer is still served at the host tick while the vCPU is parked.
- `kvm0`'s run loop (`linux::machine`) also acknowledges after the exit, with its devices raising
  interrupts under a lock that is released while the guest runs: the same race for an edge interrupt
  raised during the handler. Not observed there yet; not changed.
- An interrupt whose delivery is cut short by an exit (EXITINTINFO valid, `V_IRQ` already clear) is
  treated as taken and not re-injected.

## 7. The relink stop, found: two socket bugs under slirp (2026-12-23)

**Where the answer went.** `-object filter-dump,netdev=n0` records the frames between slirp and the
NIC. On Akuma it held the guest's DHCP requests and slirp's replies, an ARP exchange, and the guest's
DNS queries, but no DNS answer. Frames slirp makes up on the spot (DHCP, ARP) reached the guest, and
the answers it reads off a host socket did not. Turning off the NIC's receive filter (`ctrl_rx=off`)
changed nothing. The shim's `recvmsg(fd, ..., 0x2000)` was the clue: `0x2000` is `MSG_ERRQUEUE`, and
libslirp (BSD-3-Clause; `src/socket.c` was read) asks for the error queue before each `recvfrom`.
Akuma ignored the flag and returned the datagram as if it were an error report, and slirp dropped it.

**Then TCP.** With DNS fixed, the relink passed in 30 s, but http got `400 Bad Request` and https a
handshake failure. Hooking `send`/`recv` showed `send(fd, p, 0, 0) = 1` at the start of every stream,
which is slirp's probe after a non-blocking `connect`. Akuma sent one stray byte there.

Both are glue bugs, in both kernels' socket paths, with the fixes and a probe
(`userspace/probes/amd64/slirpsock`) in [`MSG_ERRQUEUE_ATE_DATAGRAMS.md`](MSG_ERRQUEUE_ATE_DATAGRAMS.md).

**After.** Same QEMU, image and boot entry: `GUEST-NETCHECK done` 54 s after QEMU starts, with dhcp,
clock, dns, http and https all ok (Linux: 21 s). With the scheduler fix (`SCHED_WAKE_TARGETING.md`) a
1 ms sleep on the vCPU's reserved core costs 0.15 ms over, not 9 ms.

**What changes in the story above.** The vCPU idle kick (§ 6 Fix) and the acknowledge-at-injection
race (§ 6 Fix 2) are real fixes with their own evidence and stay. Neither was the stop.

## Background

- [`YOGA7_VM_BOXES.md`](YOGA7_VM_BOXES.md) § 5: the first attempt and its refusal.
- [`QEMU_ON_AKUMA.md`](QEMU_ON_AKUMA.md): QEMU with TCG on Akuma.
- [`AKUMA_FIRECRACKER_KVM.md`](AKUMA_FIRECRACKER_KVM.md): how the Firecracker subset was read off
  the wire.
- `scripts/kvm/kvmtap.c`: the census shim (build and use in its header).
