# Crate safety: which crates forbid `unsafe`

**Grade: A** — regenerated 2026-12-05 with `scripts/akuma-cloc src crates`:
**120 of 159 crates** forbid `unsafe`, holding 91.3% of the production lines under `crates/`.
146798 of 147815 production lines (99.3%) sit outside any `unsafe` block; **332 production sites**
(424 with tests), 0 inside enforced crates. Three crates took the ban since the run before:
`akuma-net-nic` (8 -> 0: the virtio receive buffer is a `FrameLease` the device holds,
[`AKUMA_NET_NIC_FORBID.md`](../archive/AKUMA_NET_NIC_FORBID.md)), `akuma-virtio` (3 -> 0: slot windows
cut from the `MmioWindow` the mapper produced, same doc) and `akuma-kernel-wasm-core` (2 -> 0: kernel
statics are checked cells, [`AKUMA_KERNEL_WASM_CORE_FORBID.md`](../archive/AKUMA_KERNEL_WASM_CORE_FORBID.md)).
The work follows [`UNSAFE_BOUNDARIES.md`](../archive/UNSAFE_BOUNDARIES.md), whose Status section lists
what is done and what is open.

The run before, 2026-11-16 (`python3 scripts/cloc_akuma.py src crates`, since retired):
**107 of 146 crates** forbid `unsafe`. 127459 of 128467 production lines (99.2%) sit outside any
`unsafe` block; **329 production sites** across `crates/` (427 with tests), 0 inside enforced crates.
367 -> 329 is a consolidation pass: where several blocks each vouched for the same fact, one checked
primitive now does and the callers are safe (`akuma-trap-aarch64` 21 -> 6, `akuma-slot-table` 9 -> 4,
`akuma-locks-rw-cell` 8 -> 4, `akuma-mmu-raw` 15 -> 11 through `akuma_phys::Frame`, ...). The one
new crate, `akuma-pod` (6), is the `Pod` bound every typed user copy now takes: `T: Copy` had let
user bytes become a `bool`, an enum or a reference, and let padding reach user space. Per-crate
table and what is left: [`UNSAFE_SITE_REDUCTION.md`](../archive/UNSAFE_SITE_REDUCTION.md).

The run before, 2026-11-13: **106 of 144 crates**, 126045 of 127201 production lines (99.1%), 367
production sites (465 with tests). The new one then was `akuma-kernel-amd64`, the amd64 machine half, which went 37 -> 0 and now carries
`#![cfg_attr(feature = "no-tests", forbid(unsafe_code))]`: the shipped image forbids it, and with
the boot suite linked the lint is `deny`, with an `allow` on each of the six suite functions whose
probes touch raw memory on purpose (20 test sites). `cloc_akuma.py` counts that form as a ban,
since it already scores `no-tests`-gated code as test code. The two entry symbols went with it:
`ap_entry64`'s address reaches the AP through the mailbox, and `akuma-usermode-amd64`'s
`syscall_entry` calls the handler `install(handler)` recorded instead of a `no_mangle` symbol.

The run before, 2026-11-12 (night): 105 of 144, 367 production sites. `akuma-kernel-amd64` went 37 -> 0. The CR3 writes go through the checked
`akuma_pagetable::amd64::activate`; the wake IPI is an `akuma-trap-amd64` kind; device reads use
`MmioWindow`s; RAM reads `akuma_phys::peek_ram`; the reset is
`akuma_idt_amd64::reset_by_triple_fault`; the GDT/TSS are `akuma-percpu-gdt-amd64`'s; user copies
are `akuma_user_access::copy_{from,to}_user_upper_half`; the AP trampoline is an
`akuma_boot_amd64::ap::TrampolinePage`; the ring-3 crossing and the per-CPU head are
`akuma-usermode-amd64` (3 sites); and the multiboot2 framebuffer and RAM-disk claims are
`akuma_boot_amd64::mb2`'s, made from the address `boot.s` recorded. Detail:
[`AMD64_KERNEL_UNSAFE_AUDIT.md`](../archive/AMD64_KERNEL_UNSAFE_AUDIT.md).

The run before, 2026-11-12 (late): 376 production sites (474 with tests), `akuma-kernel-amd64` 18.

The run before, 2026-11-12: 391 production sites (490 with tests).
`akuma-kvm-amd64` took the ban: entering a guest is safe
([`AKUMA_SAFE_GUEST_ENTRY.md`](../archive/AKUMA_SAFE_GUEST_ENTRY.md)), because
`akuma-svm-switch-amd64` now owns guest RAM, the nested page table, ASIDs and the permission maps
and confines the VMCB on every entry. kvm went 7 -> 0 sites, the switch 6 -> 4.

The run before, 2026-11-11 (late night): **103 of 141 crates** forbid `unsafe`. 110738 of 111901 production lines (99.0%) sit outside any
`unsafe` block; 363 production sites across `crates/` (442 with tests), 0 inside enforced crates.
`akuma-drivers-amd64` took the ban: the hypervisor moved out into `akuma-kvm-amd64`, which keeps the
seven guest entries (its only `unsafe`, each with its own `allow`), so the sites moved and none was
added.

The run before, 2026-11-11 (night): **102 of 140 crates** forbid `unsafe`. 110723 of 111886
production lines (99.0%) sit outside any `unsafe` block; 363 production sites across `crates/` (442
with tests), 0 inside enforced crates. The new crate is `akuma-svm-switch-amd64`, the SVM world switch (`VMRUN`/`VMSAVE`/`VMLOAD`, `EFER.SVME`,
`VM_HSAVE_PA`; 6 sites). `akuma-drivers-amd64` went 16 -> 7: what remains is entering a guest, whose
contract (the guest reaches only memory it owns) no type states yet. The framebuffer window's one
site moved back into `crates/akuma-kernel-amd64/src/multiboot2.rs` (41 -> 42), and the vCPU box lost its `Box::from_raw`
([`AKUMA_MULTIARCH_ATTEMPT_0.md`](../archive/AKUMA_MULTIARCH_ATTEMPT_0.md)).

The run before, 2026-11-11 (late): **102 of 139 crates** forbid `unsafe`. 110653 of 111814 production lines (99.0%) sit outside any
`unsafe` block; 366 production sites across `crates/` (445 with tests), 0 inside enforced crates. The
15 new production sites are the SVM hypervisor's (`vmrun`, MSRs, the physmap), which moved from
`crates/akuma-kernel-amd64/src/kvm*` into `akuma-drivers-amd64` behind its `kvm` feature (`crates/akuma-kernel-amd64/src` 56 -> 41 in
`unsafe-budget.json`, total unchanged at 407); they are allowed on `mod kvm` alone, as the
framebuffer console's one site is on `mod fbcon`.

The run before, 2026-11-11 (evening): **102 of 139 crates** forbid `unsafe`. 101950 of 103012 production lines (99.0%) sit outside any
`unsafe` block; 351 production sites across `crates/` (430 with tests), 0 inside enforced crates. The
three new crates are the boot suites that left the two kernels' trees and the amd64 driver crate, and
none of them forbids. `akuma-kernel-tests-aarch64` and `akuma-kernel-tests-amd64` are almost
entirely test code, and the amd64 one keeps the `akuma-mmu` walker suite's physical-frame reads. `akuma-drivers-amd64`
is `deny(unsafe_code)` with one `allow`, on the framebuffer console's single `MmioWindow::new`, which
moved out of `crates/akuma-kernel-amd64/src/multiboot2.rs` (`crates/akuma-kernel-amd64/src` 57 -> 56 in `unsafe-budget.json`;
[`AKUMA_MULTIARCH_ATTEMPT_0.md`](../archive/AKUMA_MULTIARCH_ATTEMPT_0.md)).

The run before, earlier 2026-11-11: **102 of 136 crates** forbid `unsafe`. 101402 of 102477 production lines (99.0%) sit outside any `unsafe`
block; 357 production sites across `crates/` (379 with tests), 0 inside enforced crates. The new crate is
`akuma-kernel`, the full kernel's arch-neutral front (`entry!` plus the machine half the target selects),
which forbids like its `akuma-tokio-kernel` sibling: the `#[unsafe(no_mangle)]` its macro writes lands in
the calling bin. Production sites fell 361 → 357 with the SGI scheduler's deletion
([`AKUMA_MULTIARCH_ATTEMPT_0.md`](../archive/AKUMA_MULTIARCH_ATTEMPT_0.md)).

The run before, 2026-11-10: **101 of 135 crates** forbid `unsafe`. 101859 of 102948 production lines (98.9%) sit outside any `unsafe`
block; 361 production sites across `crates/` (383 with tests), 0 inside enforced crates. Fifteen crates
took the ban since the run before. Four already existed and moved their remaining `unsafe` into a leaf:
`akuma-exceptions` (to `akuma-entry::exceptions`), `akuma-mmu`, `akuma-pmm` and `akuma-threading` (to
`akuma-switch`). Eleven are new and forbid from their first commit: `akuma-machine-facts`,
`akuma-middleware`, `akuma-params`, `akuma-ed25519`, `akuma-mw-no-dynamic-loading`,
`akuma-mw-signed-exec`, `akuma-pte-aarch64` and the four `akuma-tokio-kernel*`. The nine other new crates
*are* those leaves and cannot: `akuma-switch`, `akuma-frame-raw`, `akuma-mmu-raw`, `akuma-phys`,
`akuma-stack`, `akuma-exceptions-forensics`, `akuma-boot-aarch64`, `akuma-vectors-aarch64` and
`akuma-percpu-gdt-amd64`. Nothing lost the ban (the enforced sets of the two runs diff to 15 added, 0
removed). The counter itself was corrected on the way: it scored the function-pointer *type* in
`akuma-exceptions`' `enter_user_mode as unsafe fn(..) -> !` cast as an `unsafe` site — 1 inside an enforced
crate, which its own report flags as a counter bug — and now retracts an `unsafe` (or
`unsafe extern "ABI"`) that turns out to be followed by `fn(`; three self-test cases pin it, and
`unsafe-budget.json` dropped `akuma-exceptions`' 1.

The run before, 2026-11-02: **86 of 115 crates** forbid `unsafe`. 91321 of 92636 production lines (98.6%) sit outside any `unsafe`
block; 368 production sites across `crates/`, 0 inside enforced crates, unchanged from the run before. The
three new crates all forbid: `akuma-syscalls-proc` (84 production lines: clone kinds, exit scope, wait status,
execve's argument budget, shared by amd64 and Taoxichuan), `akuma-user-layout` (232: a user address space's
layout bookkeeping for a kernel that maps eagerly) and `akuma-runtime-tokio` (149: the syscall surface of a
tokio program, [`subsystems/syscalls/runtime-tokio.md`](subsystems/syscalls/runtime-tokio.md)).
`akuma-ring3-amd64` is 407 production lines (3 sites, 8 `unsafe` lines) since its ELF `Image` moved into `akuma-elf-exec`
([`TAOXICHUAN_B8_ONE_ELF_LOADER.md`](../archive/TAOXICHUAN_B8_ONE_ELF_LOADER.md)).

The run before, 2026-11-01: **83 of 112 crates** forbid `unsafe`. 90656 of 91971 production lines (98.6%) sit
outside any `unsafe` block; 368 production sites across `crates/`, 0 inside
enforced crates; `src/` is down to 136 production lines (the `bin`) and 0
production sites. `akuma-virtqueue` (the split virtqueue and virtio-mmio protocol,
pure) arrived later the same day and forbids; with it `akuma-virtio` went 12 -> 17
sites, the device contracts that used to sit inside `virtio-drivers`
(`archive/AKUMA_VIRTIO_IN_TREE.md`). Three crates arrived since the 2026-10-31 run, all forbidding:
`akuma-syscalls-glue-amd64` (the x86_64 ABI layer under Taoxichuan's dispatch),
`akuma-affinity` (the scheduler's CPU-mask decisions, out of `akuma-vm-spec`) and
`akuma-user-walk` (page-walk user copies). The 2026-10-31 run read: twelve crates arrived since the 2026-10-21 run, most of them
pulled out for the Taoxichuan kernel. Nine forbid from their first commit:
`akuma-vm-spec`, `akuma-kvm-abi`, `akuma-comconsole`, `akuma-elf-exec`,
`akuma-syscalls-eventfd`, `akuma-lapic-amd64`, `akuma-syscalls-signal`,
`akuma-fpu-amd64` and `akuma-user-tree`. Three cannot, because they *are* the
machine edge: `akuma-boot-amd64` (10 sites), `akuma-ring3-amd64` (8) and
`akuma-sched-amd64` (52 — the context switch and FP save/restore, moved out of
`crates/akuma-kernel-amd64/src/sched.rs`, which is not counted here). The 2026-10-16 **Open** item
below is closed: `akuma-net-rtl8169`, `akuma-usb` and `akuma-pci` each read 0
sites now.

The run before, 2026-10-21 (second run of the day), was
`python3 scripts/cloc_akuma.py src crates` after the **`akuma-mmu` safe facade**
([`AKUMA_MMU_SAFE_FACADE.md`](../archive/AKUMA_MMU_SAFE_FACADE.md)): the four public
`unsafe fn`s went safe or were deleted, the shootdown-hook transmutes became
`akuma_primitives::OnceCopy`, and the two TTBR0 installs merged into one leaf —
**`akuma-mmu` 31 → 20 sites, and `akuma-exceptions` 38 → 29** (its nine call-site
`unsafe` blocks went with them). 81519 of 82758 production lines (98.5%) sit
outside any `unsafe` block; 0 sites inside enforced crates. **70 of 97 crates**
forbid — the 97th component, `akuma-svm-amd64`, arrived with the kvm-ladder
merge and starts at 0 sites like every new crate.

The run before, earlier the same day, added **`akuma-fdtable`**
([`subsystems/fdtable.md`](subsystems/fdtable.md)): the fd table's state
machine out of `akuma-exec`'s `SharedFdTable`, **239 production lines, 0
`unsafe` sites, carrying the ban from its first commit**
([`AKUMA_FDTABLE_EXTRACTION.md`](../archive/AKUMA_FDTABLE_EXTRACTION.md)).

The run before, 2026-10-18, headline **not** regenerated, added
**`akuma-dns`** (forbids; the DNS client, `akuma_net::dns::resolve_ipv4`) and
**`akuma-port`**, which cannot: it is the only crate that executes `in`/`out`, so
its `unsafe` is four `asm!` blocks in `src/raw.rs` (4 sites, 16 lines) behind the
crate's one `#[allow(unsafe_code)]` under `#![deny(unsafe_code)]` — every device
type in the crate is safe. It replaced `crates/akuma-kernel-amd64/src/port.rs` and the `unsafe` block
at each of its 22 call sites: tree-wide `unsafe` went 812 -> 789 sites and
2838 -> 2745 lines (`cloc_akuma.py src crates amd64`; amd64 alone 342 -> 315
sites). Regenerated 2026-10-16
 with
`python3 scripts/cloc_akuma.py src crates`: **66 of 86 crates** forbid
`unsafe` (80333 of 82093 production lines, 97.9% safe). Added in this run,
four crates of the touchpad stack
([`AKUMA_AMD64_TOUCHPAD_I2C_HID.md`](../archive/AKUMA_AMD64_TOUCHPAD_I2C_HID.md)),
each from its first commit: **`akuma-hid`** (755 production lines, 0 sites —
the OpenBSD/NetBSD `hid.c` report-descriptor parser port, see its `NOTICE`),
**`akuma-touchpad`** (950, 0 — the clickpad policy: soft button areas,
two-finger scroll with natural direction, the event ring, the PTP decoder, and
the pointer-to-xterm-mouse encoder `tty`), **`akuma-i2c-hid`** (202, 0 — the
HID-over-I²C transport decisions), **`akuma-dwi2c`** (215, 0 — the DesignWare
I²C register map, timings and abort decode). The 2026-10-12 run (62 of 82)
added **`akuma-cmos-rtc`**
(the PC CMOS clock's decode — UIP wait, BCD/binary, 12/24-hour, century,
civil-to-Unix, plausibility — 0 sites; the two port accesses stay in
`crates/akuma-kernel-amd64/src/clock.rs`). The 2026-10-06 run (fourth that day) counted 59 of
79; it added **`akuma-ieee80211`**
(233 production lines, 0 sites): beacons, information elements, the RSN
element, for wifi stage W2; and `akuma-rtw89` grew to 1393 production lines
(the recorded-start replay `script` and the RX descriptor `rx`), still 0
sites. The run before added **`akuma-rtw89`**: the RTL8852CE power-on, DMA
setup and firmware download for wifi stage W1, replayed in host tests
against Linux's register trace of the same card. Its MMIO/DMA half is
`crates/akuma-kernel-amd64/src/rtw89.rs` ([`subsystems/wifi.md`](subsystems/wifi.md)). Before that, **`akuma-wifi`**
(the `/dev/wifi0` protocol and the simulated radio, 0 sites;
[`subsystems/wifi.md`](subsystems/wifi.md)). Earlier the same day, also carrying the ban
from its first commit: **`akuma-nvme`** (582 production lines, 0 sites). That is
the NVMe register/queue/Identify/PRP/GPT logic, with a partition window every
access is checked against. Its MMIO/DMA half is `crates/akuma-drivers-amd64/src/nvme.rs`, which
is not counted here (`overlays/ryzen/`,
[`AKUMA_AMD64_ON_RYZEN_LAPTOP.md`](../archive/AKUMA_AMD64_ON_RYZEN_LAPTOP.md)
§ 9). Most of the other six new forbidding crates since 2026-09-06
(`akuma-fbcon`, `akuma-pty`, `akuma-hda`, …) arrived without a regeneration.
**Open (closed 2026-10-31, all three read 0):** the script flagged one `unsafe` site each inside three forbidding crates
(`akuma-net-rtl8169`, `akuma-usb`, `akuma-pci`). `forbid` would not compile a
real one, so these are counter hits, probably the word in a comment. They have
not been chased.

The run before, 2026-09-06, also with
`python3 scripts/cloc_akuma.py src crates` after four extractions in one
session: **`akuma-dmesg`** (console history + `syslog(2)` decode),
**`akuma-procfs`** (`/proc/<pid>` byte formats), **`akuma-user-space`** (the
frame ledger out of `akuma_mmu::UserAddressSpace`) and **`akuma-cow`** (the
copy-on-write write-fault decision). All four read **0 `unsafe` sites, 100.0%
safe** and carry the ban from their first commit. **49 of 69 crates** forbid.

Two of them are the reason the *other* numbers moved: `akuma-user-space` took
three of `UserAddressSpace`'s five fields, and `akuma-cow` took a decision that
had never been written down in one place. Neither made `akuma-mmu` able to
forbid — it is a page-table walker and never will — but both shrank what it has
to justify. See [`AKUMA_USER_SPACE_LEDGER.md`](../archive/AKUMA_USER_SPACE_LEDGER.md)
and [`AKUMA_AMD64_COW.md`](../archive/AKUMA_AMD64_COW.md).

Also this session: **`akuma-el0-entry` now compiles for `x86_64-unknown-none`**.
Its gate was `#[cfg(target_os = "none")]`, written when bare-metal and AArch64
were the same thing; `x86_64-unknown-none` *is* `target_os = "none"`, so it
selected the AArch64 assembly arm and failed on `invalid register x30` while a
perfectly good host stub sat unreachable beside it. **Worth grepping for: that
`cfg` shape is no longer a safe spelling anywhere in the tree.**
([`AKUMA_ELF_ARCH_NEUTRAL.md`](../archive/AKUMA_ELF_ARCH_NEUTRAL.md))

The run before it, on 2026-09-02, was with
`python3 scripts/cloc_akuma.py src crates` after **`akuma-exec` took
`#![forbid(unsafe_code)]`** — the last group of
[`AKUMA_EXEC_AUDIT.md`](../archive/AKUMA_EXEC_AUDIT.md) §6.E. At **9,311
production lines it is the largest crate in the tree**, and it now reads **0
`unsafe` sites, 100.0% safe**. Group 3 (the two decoupled-pointer sites) turned
out to be non-problems: `fork`'s `demote_range_to_ro` `parent_l0`/`parent_as`
were only ever "independent" in the test — in production the live TTBR0 *is* the
leader's AS, so the raw `*const u64` param went away and the demote is a
`&mut self` method on `UserAddressSpace` (`akuma-mmu` +1); the vfork-prefault
"lock A, record in B" edge shares one L0 between A and B, so the special case
was deleted and the page tracks against the leader. **`akuma-exec` 2 → 0**;
`akuma-mmu` 70 → 71. **32 of 52 crates** forbid.

The run before it, the same day, was
`python3 scripts/cloc_akuma.py src crates` after Phase 7f groups 2a+2b
([`AKUMA_EXEC_AUDIT.md`](../archive/AKUMA_EXEC_AUDIT.md) §6.E): the
`execve`/first-run destructive window stopped needing a `&mut Process`
synthesised from a raw pointer. `Process::{state,exited,exit_code,entry_point,
initial_brk,process_info_phys,clear_child_tid,sigaltstack_*}` and the five
`ProcessMemory` scalars became atomics (the §5a call); `name`/`args`/`context`
moved behind one `Spinlock<ProcessImage>`; `replace_image` and `Process::run`
take `&self`. `table::{get_process_ptr,with_process_exclusive}` and
`SlotTable::active_exclusive` are gone. **`akuma-exec` 7 → 2** `unsafe` sites;
`akuma-slot-table` **11 → 9**.

The run before it, earlier the same day,
`python3 scripts/cloc_akuma.py src crates` after `akuma-slot-table` was carved
out of `akuma_exec::process::table` (§6.D). The lock-free `*mut Process` slot
store — the FREE/ACTIVE/RETIRED state array, the reuse generation, the retire
timestamp, and every deref — became a generic `SlotTable<T, N>` primitive that
never names `Process`, the move `akuma-locks-rw-cell`/`akuma-gic` made.
`akuma-exec` **25 → 7** `unsafe` sites (the identity cache's
`own_ptr`/`tgid_ptr` fields went too — `identity_get` derives the pointer from
`SlotTable::ref_if_current(slot, generation)`); the new `akuma-slot-table`
carried **11**, behind one stated contract.

The run before it, 2026-09-01, was
`python3 scripts/cloc_akuma.py src crates` after the `src/` boot-entry cleanup
([`SRC_BOOT_ENTRY_UNSAFE_CLEANUP.md`](../archive/SRC_BOOT_ENTRY_UNSAFE_CLEANUP.md)).
`src/` production fell **11 -> 3** and `crates/` rose only **411 -> 413**, so the
tree total fell **422 -> 415**: **seven production sites are genuinely gone**,
not relocated, and no crate was added. `src/`'s **test** `unsafe` fell **77 ->
70** in the same run. **23 of 39 crates** forbid, unchanged.

Only **one** of `src/`'s three remaining sites is a real operation
(`akuma_fdt::locate`); the other two are `unsafe extern "C"` declaration blocks.
Of the 70 test sites, the reductions were six repeats of the same waker/`Pin`
defect plus one `msr fpcr` that became `akuma_cpu::sysreg::set_fpcr` — **the rest
are the tests' subject matter and should stay**
([`SRC_BOOT_ENTRY_UNSAFE_CLEANUP.md`](../archive/SRC_BOOT_ENTRY_UNSAFE_CLEANUP.md)
§6, which also records why a `crates/akuma-tests` split does not follow from
them).

This is the run where the campaign's usual move — extract the obligation into a
crate that owns it — was tried, measured, and **reverted in favour of deleting
the operation**. An `akuma-qemu` crate briefly existed to hold the semihosting
exit; the measurement that justified it also showed the mechanism does not work
on the accelerator everybody runs, and PSCI already did the job from a crate the
tree had. See ["The one that did not need a crate"](#no-crate) below.

Six of the seven went away because an obligation was *discharged* rather than
moved, and the pattern is worth copying:

- **`mmu::rebuild_boot_device_table` was `unsafe` only to make the caller promise
  two derivations still agreed.** It took the device L3's physical address; the
  caller got it from `src/boot.rs`, which computed it from the `boot_page_tables`
  linker symbol ("the device L3 is page 5"). Two descriptions of one table. It
  now walks the boot TTBR0 for `L0[1] -> L1[0] -> L2[0]` — which *is* the callee's
  stated precondition — so there is no wrong table a caller can pass, the
  parameter is gone, and so is `boot::boot_device_l3_phys()` and the `unsafe
  extern` block inside it. Two `unsafe` blocks in `main.rs`, one in `boot.rs`.
- **`mmu::ensure_boot_identity_covers` / `rebuild_boot_device_table` are
  boot-phase-only, and the boot phase is observable.** Their obligation ("boot
  page table, single-threaded, before any other address space exists") is exactly
  the window that closes at `mmu::init`, so both now check `is_initialized()`
  themselves instead of asserting it in a `# Safety` block the caller re-copies
  at each site. This is the third time in the campaign a `# Safety` clause turned
  out to be a runtime-checkable predicate; see
  [`SYSCALL_UNSAFE_CLEANUP.md`](../archive/SYSCALL_UNSAFE_CLEANUP.md).
- **`boot_x0_at_entry` stopped being an extern static.** The boot assembly's
  `str x0, [x1]` is a plain aligned 64-bit store, so the storage can be a Rust
  `AtomicU64` that a relaxed load may read with no `unsafe` at all. It carries
  `#[unsafe(link_section = ".data.boot")]` deliberately: the store happens at
  `_boot + 4`, *before* the `.bss` clear at the top of `_boot_code`, so a `.bss`
  home would be zeroed back out — verify with `nm` that the symbol reads `D`.
- **`Waker::from_raw` became `Waker::noop()`.** The async main loop never parks
  on a waker, so the hand-rolled `RawWakerVTable` of four empty closures was
  reproducing a safe `const` stdlib item.

`src/` production `unsafe` is now **3 sites in 2 files**: `src/main.rs` (2 — the
`unsafe extern "C"` linker-symbol block and `akuma_fdt::locate`) and
`src/smp_shared.rs` (1, the same kind of declaration block). **Exactly one of the
three is a real operation**: `akuma_fdt::locate`, which dereferences a
firmware-supplied pointer and is irreducible for the reason `akuma-fdt` exists.
The `#![forbid(unsafe_code)]`-across-`src/` goal is now blocked only on the
`global_asm!` and `#[unsafe(no_mangle)]` attributes the boot and secondary
trampolines need — a lint question, not a soundness one.

<a id="no-crate"></a>
### The one that did not need a crate: the semihosting exit

`src/main.rs`'s last `asm!` was `hlt #0xf000` with `SYS_EXIT_EXTENDED` — ARM
semihosting, which ends the QEMU process **with an exit code**. That code is the
only thing it can do that PSCI `SYSTEM_OFF` cannot, so it looked like a crate:
27 lines, one instruction, on the `akuma-uart` model.

Measuring it before writing the doc is what killed it. The matrix, 2026-09-01,
with a temporary `halt()` probe at the top of `rust_start`:

| mechanism | `HVF=1` (the default on Apple silicon) | `HVF=0` (TCG) | carries an exit code |
|---|---|---|---|
| semihosting `hlt #0xf000` | **wedges the vCPU** | exits 42 | yes |
| PSCI `SYSTEM_OFF` | exits 0 | exits 0 | no |

Three things fall out of that table, in order of how badly each was assumed
wrong:

1. **Under HVF the `hlt` does not fall through — it wedges.** The instruction
   never retires, so the vCPU sits on it forever. The `wfi` loop written
   underneath it as a "fallback if semihosting is unavailable" was never reached
   on the default accelerator, and neither was anything else placed after it. A
   panic on a stock `cargo run` hung the VM instead of stopping it.
2. **Therefore ordering cannot rescue it.** The natural design — semihosting
   first for the exit code, PSCI second for everything else — was built and
   measured, and it hangs under HVF for exactly the reason above: step 2 is
   unreachable. Reversing the order makes PSCI unconditional and semihosting
   dead, because PSCI never fails where QEMU runs.
3. **Nothing reads the exit code.** Every harness under `scripts/` that judges a
   run detects a panic by grepping the log for `[PANIC]`; the `returncode == 0`
   checks in `forktest_smp_matrix.py` and `quick_forktest.py` are on *guest*
   binaries run over ssh, not on QEMU. `sched_audit_matrix.py` prints QEMU's rc
   and does not branch on it.

So the crate held a mechanism that works only on a non-default accelerator, buys
a signal nothing consumes, and — by being first in the chain — actively
prevented the mechanism that does work. `src/main.rs` now calls
`akuma_psci::call(SYSTEM_OFF, …)` and parks, `halt_with_code` is gone (it could
not honour a code any more, and a discarded parameter is a lie), and the crate
was deleted.

**The transferable lesson is about the extraction reflex, not about
semihosting.** "Which crate should own this `unsafe`?" is the second question.
The first is "does this operation still do anything?", and it is cheap to
answer: one probe, two accelerators, ten minutes. Had the crate landed without
it, the tree would carry a 39th crate whose sole function is to hang the default
build.

If exit-code fidelity is ever genuinely needed — a CI that wants a panic to be
`$?` rather than a log grep — the answer is semihosting **under `HVF=0` only**,
selected by the harness, not by the kernel. The kernel cannot tell the two
accelerators apart without reading `MIDR_EL1` and guessing.

The run before it, the same day, was
`python3 scripts/cloc_akuma.py src crates` after the exception path left `src/`
as `akuma-exceptions`
([`AKUMA_EXCEPTIONS_EXTRACTION.md`](../archive/AKUMA_EXCEPTIONS_EXTRACTION.md)).
This is the one the previous four runs were clearing the way for. `src/`
production fell **91 -> 11** while `crates/` rose **331 -> 411**, and the tree
total held at **422**: 80 sites moved, none added, none deleted. **23 of 39
crates** forbid — `akuma-exceptions` is the sixteenth that cannot, and unlike
most of them there is no version of it that could. A vector table and
register-restore trampolines are what the crate *is*.

`src/` production `unsafe` is now **11 sites in 3 files**: `src/main.rs` (9 —
the boot entry, DTB location, boot device-table rebuild), `src/boot.rs` (1) and
`src/smp_shared.rs` (1), the last two being `unsafe extern "C"` linker-symbol
declarations. The `#![forbid(unsafe_code)]`-across-`src/` goal has stopped being
a question of volume and become a question of the boot entry point — 80 of the
91 were one file.

The extraction also surfaced the `target_os`-not-`target_arch` trap for the
second time (`akuma-cpu`'s "Host builds" note is the first). Every crate under
`crates/` is clippied at `-D warnings` against the *host* by the pre-commit
hook, so a bare-metal crate that lives there must build for `aarch64-apple-darwin`.
Three EL1 control-flow register writes — `msr vbar_el1`, `msr tpidr_el1` and two
`msr elr_el1` — **assemble** on that host and would have gone green with live
EL1 instructions in them; only the vector table's Mach-O-invalid
`.section .text.exceptions` failed loudly enough to surface the rest. All are
now `target_os = "none"`-gated, at zero added `unsafe` sites.

The run before it, the same day, was
`python3 scripts/cloc_akuma.py src crates` after the PSCI conduit left `src/` as
`akuma-psci` ([`AKUMA_SMP_SHARED_SPLIT.md`](../archive/AKUMA_SMP_SHARED_SPLIT.md)
step 3). `src/` production fell **92 -> 91** while `crates/` rose **329 -> 331**:
splitting `psci_call(use_hvc, …)` into `smc_call`/`hvc_call` turns one `unsafe`
block into two, which is expected — each is now a single fixed instruction with
no branch inside the asm, and the win is that `src/` is one closer to zero, not
arithmetic. **23 of 38 crates** forbid. `akuma-boot` **kept** its ban and gained
`system_reset`/`system_off`: the conduit is a sibling crate precisely so the
`smc`/`hvc` did not cost it (the `akuma-net` / `akuma-net-nic` split, same
reason).

**`src/smp_shared.rs` now holds zero `unsafe` operations** — 8 in August, via
`akuma-fdt` (→4), the GIC consolidation (→1) and this (→0). It still **cannot**
carry `#![forbid(unsafe_code)]`: the lint also rejects `unsafe extern` blocks,
`global_asm!` and `#[unsafe(no_mangle)]`, and it needs all three for the
secondary trampoline. That distinction matters for the endgame — `src/exceptions.rs`
has two `global_asm!` blocks and five `#[unsafe(no_mangle)]` handlers, so cleaning
its blocks in place would still not let `src/` forbid. It has to move to a crate.

The run before it, the same day, was
`python3 scripts/cloc_akuma.py src crates` after the GIC consolidation
([`AKUMA_GIC_CONSOLIDATION.md`](../archive/AKUMA_GIC_CONSOLIDATION.md)): the
GICv3 driver, previously run from `src/gic.rs`, `src/gic_v3.rs` and the
redistributor half of `src/smp_shared.rs`, became `akuma-gic`. `src/` production
fell **104 -> 92** while `crates/` rose only **324 -> 329**: twelve blocks left,
five arrived, and the missing seven are genuinely gone — four were a GICv2
backend no profile enabled and HVF could not run, three were a byte-identical
second copy of `mmio_w32`/`mmio_r32` and the `GICR_WAKER_*` bits that the crate
already had. **23 of 37 crates** forbid; `akuma-gic` is one that cannot, by
construction, and its five blocks sit behind a single stated MMIO contract in the
shape `akuma-net-nic` uses for DMA. `src/smp_shared.rs` went **4 `unsafe` blocks
to 1** — the PSCI SMC/HVC conduit call, and nothing else. The largest remaining
holder is unchanged and is now essentially the whole problem:
`src/exceptions.rs` at **77 of the 92**.

The run before it, the same day, was
`python3 scripts/cloc_akuma.py src crates` after the file-page cache left `src/`
as `akuma-fpcache`
([`AKUMA_FPCACHE_EXTRACTION.md`](../archive/AKUMA_FPCACHE_EXTRACTION.md)):
500 lines holding **zero** `unsafe`, so neither production
count moved — `src/` stayed at **104** and `crates/` at **324**. **23 of 36
crates** forbid: numerator and denominator both rose by one, which is the shape
an extraction has when the thing extracted was already safe. What it bought is
one fewer file in `src/` for the `#![forbid(unsafe_code)]` goal and one fewer
`crate::` edge out of `src/exceptions.rs` — the file holding **77 of the 97**
`unsafe` blocks left in `src/` production code, and therefore the whole of that
goal. The one behavioural change is that `SHARED_FILE_PAGES_ENABLED` stopped
being a const-folded gate and became a relaxed atomic load, because the tunables
are `src/config.rs` `const`s and the crate sits below the module that owns them;
A/B'd on `extreme-size` at **+304 bytes `.text`, +16 bytes `.bss`, and 0 bytes of
image** (724,328 B on both arms).

Earlier the same day, after
[`AKUMA_FDT_EXTRACTION.md`](../archive/AKUMA_FDT_EXTRACTION.md): the six
`unsafe` operations that turned a boot pointer into a device tree — spread over
`src/main.rs`, `src/platform.rs` and `src/smp_shared.rs` — became one, in the new
`akuma-fdt`. `src/` production fell **113 -> 104** while `crates/` rose **321 ->
324**: nine sites removed, three relocated, which is the usual shape (see "The
allocator is a quarantine" below) except that here the count genuinely drops,
because five of the nine were duplicates of each other. **22 of 35 crates**
forbid — `akuma-fdt` is the crate that cannot, by construction and on purpose.
`src/smp_shared.rs` went 8 `unsafe` blocks to 4 in the same pass, the other two
being an `adrp` symbol load that `&raw const` expresses safely in edition 2024
and a `msr vbar_el1` that duplicated `exceptions::init`'s.

The run before it, 2026-08-31 (second run that day), used
`python3 scripts/cloc_akuma.py src crates` after
[`SYSCALL_UNSAFE_CLEANUP.md`](../archive/SYSCALL_UNSAFE_CLEANUP.md): `src/syscall/`
reached **zero** `unsafe` and took `#![forbid(unsafe_code)]` as a *module*
attribute — the first enforced ban outside `crates/`, which is why the crate
tally and the ban tally are no longer the same number (see
"The one enforced subtree in `src/`" below). The run before it, the same day, was
[`AKUMA_EXT2_CLEANUP.md`](../archive/AKUMA_EXT2_CLEANUP.md) §5 step 4: ext2
adopted the recoverable lock, its last three `unsafe` sites left, and the value
half landed as `akuma-locks-rw-cell`. **22 of 35 crates** forbid (the counter's figure; `akuma-alloc` and `akuma-uart` both joined 2026-08-31 as non-forbidding crates, so the denominator moved twice and the numerator did not). The three
runs before it were 2026-08-30 — the networking split
(`archive/AKUMA_NET_SPLIT.md`) in the morning, then steps 1–3 (the ext2 on-disk
codec) and `akuma-locks-rw` in the evening. Every number below comes from a run;
none was incremented by hand. Previously measured
2026-08-28 by grepping every
`crates/*/src/` tree and confirmed by building each crate with the ban in force
(`cargo clippy -p <crate> --target $HOST -- -D warnings`, 0 errors). `akuma-mmap`
was added 2026-08-29 and verified the same way; the `unsafe` counts in the second
table are unchanged from 2026-08-28.

**Correction (2026-08-29):** the count sentence below read "Ten of the eighteen"
while the two tables already listed 12 and 9 crates respectively. Both figures were
stale — re-derived here by counting `forbid(unsafe_code)` in every
`crates/*/src/lib.rs` (13 of 22, `akuma-mmap` included) rather than by incrementing
the old number.

**Twenty-two of the thirty-five** extracted crates are **unsafe-free and enforced so** (`enforced unsafe-free ... 22 of 35 crates`, straight from the counter). Each
carries a crate-level attribute in its `lib.rs`:

```rust
#![forbid(unsafe_code)]
```

`forbid`, not `deny`: `deny` can be switched back off by a module-local
`#[allow(unsafe_code)]`, `forbid` cannot. Adding an `unsafe` block to any crate
in the first table is a hard compile error, which is the point — these are the
crates whose whole value is that they are pure logic you can reason about and
host-test.

## Enforced unsafe-free

| crate | what it holds |
|---|---|
| `akuma-exec` | the process table, `fork`/`vfork`/`clone`/`execve`, the `Process` lifecycle, fds, signals, channels, CoW-fork region algebra — **9,311 production lines, the largest crate in the tree**. Every `unsafe` operation it once carried moved to a crate that owns what it pokes ([`AKUMA_EXEC_AUDIT.md`](../archive/AKUMA_EXEC_AUDIT.md) §6). Re-exports `akuma-threading`, `akuma-el0-entry`, `akuma-user-access`, `akuma-mmu`, `akuma-slot-table` so its ~500 downstream call sites are unchanged |
| `akuma-exec-core` | the unsafe-free half: `Process`/`Thread` data types, `UserContext`, `ProcessState` (+ `AtomicProcessState`), stack-sizing policy |
| `akuma-boot` | Linux `reboot(2)` ABI decode |
| `akuma-isolation` | box/namespace path confinement (`subdir_fs`) |
| `akuma-kacho` | the shared observe/decide/hysteresis layer for self-tuning policies |
| `akuma-locks-rw` | the recoverable reader/writer lock: release **is** abandon (orphaned-lock recovery as a CAS on the lock's own word), plus its host model checker |
| `akuma-ext2` | the ext2 driver: on-disk codec, block cache, directory and inode operations, deferred frees |
| `akuma-net-yarn` | the socket readiness wait loop as a pure state machine |
| `akuma-mmap` | `MmapRegion`, CoW-fork region inheritance, `munmap`'s clip-and-split, and the PTE permission vocabulary they speak |
| `akuma-syscalls-mem` | the memory family's decisions: mmap's mapping-kind plan and `MAP_FIXED` validation, mremap's move-vs-expand, madvise's advice decode and `MADV_DONTNEED`'s per-page rule, munmap's sizing, membarrier's command decode |
| `akuma-rump` | device-independent orchestration for the rump raw-L2 path |
| `akuma-scheduler` | discrete-event simulator for placement / netpoll wake policy |
| `akuma-syscalls` | the shape of a syscall excursion (prologue/epilogue decisions, identity-slot model) |
| `akuma-user-tree` | the CoW fork's per-entry decisions over a 4-level user tree (skip / refuse / descend / copy / share-and-demote), the free order, and the `SharedSpans` policy; plans only, no walker |
| `akuma-syscalls-proc` | the process family's decisions: `clone` flag kinds, `exit` scope, the wait status encoding, execve's argument budget |
| `akuma-user-layout` | a user address space's layout for an eagerly mapping kernel: regions, the `brk` window, the mmap slab's cursor and hole table, writable shared file mappings |
| `akuma-runtime-tokio` | the syscall surface a tokio program needs: the allow-list of glue's calls by feature, glue's setup, the dispatch |
| `akuma-fpu-amd64` | the amd64 FPU save area as pure byte algebra: `fxsave`/`xsave` sizes and offsets, the power-on image, and the `sanitize` rule that makes a program-supplied image safe to `xrstor` |
| `akuma-syscalls-signal` | the signal bookkeeping: the `rt_sigaction` table and its wire image, execve reset, `rt_sigprocmask` algebra (no delivery) |
| `akuma-syscalls-sync` | the futex family: op decode, waiter table, deadline algebra, `WAKE_OP`, wait-loop outcome |
| `akuma-syscalls-poll` | the epoll/poll/select family: the fd-state → event-bits readiness map, the interest list and its `epoll_ctl` errno set, the `EPOLLET` armed-state decision, the `ppoll`/`pselect6` wire marshalling |
| `akuma-tty` | termios vocabulary, session line discipline, Unix98 pty state machine |
| `akuma-net-nic` | the NIC: DMA frame arenas, the virtio-net wrapper, the Realtek and rump glue, smoltcp's `Device` impls (since 2026-12-05) |
| `akuma-virtio` | the virtio-mmio transport and the blk/net/rng drivers over slot windows (since 2026-12-05) |
| `akuma-kernel-wasm-core` | the whole wasm64 kernel without its machine: processes, files, pipes, sockets, signals, the terminal (since 2026-12-05) |
| `akuma-syscalls-time` | time syscalls + the boot-time SNTP client |
| `akuma-vfs` | the `Filesystem` trait and common FS types |
| `akuma-net` | the smoltcp stack (`smoltcp_net/`, 14 modules), the AF_INET socket table, DNS |
| `akuma-net-unix` | the AF_UNIX state machine — codec, name table, rendezvous, framing, shutdown, credentials, datagram resolution |
| `akuma-syscalls-linux` | the Linux ABI: syscall numbers, `repr(C)` wire structs and their layout assertions, flag tables |
| `akuma-firecracker` | FDT parsing for the Firecracker microVM device map |
| `akuma-bkl` | the BKL protocol, the spinlocks under it, and `policy` — the decision to take it or skip it (the runtime BKL phase toggles, the per-syscall opt-out bitmap) |
| `akuma-elf` | the ELF64 parser and program-header walk |
| `akuma-fpcache` | the shared file-page cache: physical frames for read-only file-backed mappings, keyed `(inode, mount id, offset)` and reference-counted through the CoW refcount |

`akuma-locks-rw` (2026-08-30) was born into the list, and it carries the list's
sharpest lesson: the plan (`AKUMA_EXT2_CLEANUP.md` §4.5) sketched a
*value-carrying* `RecoverableRwLock<T>` behind `forbid`, which stable Rust
cannot express — minting `&mut T` from `&self` needs an `UnsafeCell` deref. So
the crate locks **no value**: the recoverable protocol (flag word, owner cell,
per-tid reader holds, `abandon_tid`, the backstop kicker) is pure atomics and
`forbid` is real, and a consumer composes its own `UnsafeCell<T>` against the
tickets — the exclusivity proof the deref needs lives beside the value's owner.
It is also core-only: the plan's global reap registry became a per-lock
`abandon_tid` driven by whoever owns the locks (`src/vfs/ext2.rs`'s mount
registry, since step 4), which removed the crate's only reason to allocate.

`akuma-ext2` joined on **2026-08-31**, completing the plan, and the last step is
where the "who owns the thing being vouched for" law bit back. A consumer
composing `UnsafeCell<Ext2State>` *literally in ext2*, as the sentence above
prescribes, would have cost ext2 its own ban — so the composition went into
`akuma-locks-rw-cell`, **parametric over `T`**. That is the same trade `lock_api`
already makes for every `spinning_top` lock in this tree: the obligation is
about the lock word, not the payload, so it can be discharged once for all `T`
without the adapter ever naming `Ext2State` (which stays `pub(crate)`). Net
effect: two enforced crates and one 206-line unenforced one, instead of one
enforced crate and a 3,043-line unenforced driver.

`akuma-isolation` joined this list on 2026-08-28 rather than being born into it.
It had exactly one `unsafe`: a `core::str::from_utf8_unchecked` over a path
buffer built by concatenating two `&str`s. That is valid UTF-8 by construction,
so the unchecked call bought only the skipped validation pass — a walk over a
few tens of bytes. Replacing it with a checked `from_utf8(...).unwrap_or("")`
costs nothing measurable and removed the crate's last `unsafe`.

`akuma-mmap` (2026-08-29) was born into the list. It carries the stronger property
that `forbid(unsafe_code)` only implies: an **empty `[dependencies]` table**. It
cannot lock, allocate from the PMM, or name a `Process`, because there is nothing
to call — see [`AKUMA_EXTRACT_MMAP.md`](../archive/AKUMA_EXTRACT_MMAP.md) §3.

## How much of the tree is enforced-safe

Generated by `scripts/cloc_akuma.py src crates` (2026-09-02, after `akuma-exec`
took `#![forbid(unsafe_code)]` — [`AKUMA_EXEC_AUDIT.md`](../archive/AKUMA_EXEC_AUDIT.md) §6):

| | |
|---|---|
| enforced unsafe-free crates | **32 of 52** |
| code in those crates | **50,743 of 68,675** lines under `crates/` (73.9%) |
| `unsafe` sites across `crates/` | **384** (374 production, 10 test), of which **0** are inside an enforced crate |

The **62.1% -> 73.9%** step is `akuma-exec` alone: at 5,505 production lines it
is the single largest crate to make the move, and the campaign that got it
there (`AKUMA_EXEC_AUDIT.md` §6, ~10 extraction docs) is the largest single
piece of this table's history. `akuma-exec-core` (its unsafe-free data-type
half) was already enforced and is now listed too.

The earlier jump from **23 of 39 / 51.6%** came from three crates carved out of the
binary the same day — `akuma-syscalls-log`, `akuma-syscalls-ipc` and
`akuma-vfs-glue` — all three `#![forbid(unsafe_code)]`, none of them adding an
`unsafe` site anywhere, joined later the same day by
[`akuma-config`](../archive/AKUMA_CONFIG_EXTRACTION.md): `src/config.rs`'s 1,216
lines of tunables, minus 14 dead consts that a module-level
`#![allow(dead_code)]` had been hiding since the built-in SSH server was removed.
It forbids `unsafe` too — it is nothing but `const`s.

The 54.0% -> **62.1%** step is
[`akuma-syscalls-glue`](../archive/AKUMA_SYSCALLS_GLUE_EXTRACTION.md): ~17,000
lines of syscall dispatcher and family implementations, the largest thing that
was left in the binary, all of it already `#![forbid(unsafe_code)]` as a module
attribute and now enforced as a crate. It cost seven function pointers and made
`extreme-size` 4,088 bytes **smaller**. `src/` production `unsafe` did not move —
it was 3 before and after, because none of what left held any. They moved to break the `src/syscall/` ↔ `src/vfs/`
dependency cycle rather than to localise anything unsafe; the ratio improving is
a side effect of ~3,300 lines crossing from "bin" to "enforced crate". The `src`
row is unchanged at **3**, because none of what moved held any.
[`SRC_SYSCALL_EXTRACTION.md`](../archive/SRC_SYSCALL_EXTRACTION.md) §7.

**That 423 is right, and has been independently checked.** It was challenged as
"wildly inaccurate" against a `grep -c unsafe`, which reads 593 lines under
`crates/`; ~170 of those are comments (this codebase writes *about* `unsafe`
constantly) and 10 are `#[unsafe(…)]` attributes the script excludes on purpose,
because they mark a declaration rather than an operation. A separately written
lexer lands on 423 exactly. The 10 test sites are all in inline `#[cfg(test)] mod`
blocks — no `*_tests.rs` file under `crates/` contains any `unsafe` at all, which
is why that column looks so much smaller than `src/`'s 70.

`scripts/cloc_akuma.py --self-test` now carries **24 lexer cases and 6 structural
invariants** covering that reasoning, including "every crate under `crates/`
appears in the report" — the failure this table has actually had, when
`akuma-gic` and `akuma-psci` went missing from it. Writing the cases found one
real bug: `r#unsafe`, the raw-identifier escape and the one spelling of those six
letters that is *not* the keyword, was being counted as a site.

Both percentages fell, and neither is a regression: 3,120 lines of exception
handling and 80 `unsafe` sites arrived under `crates/` in one move, enlarging
the denominator of the first ratio and the numerator of the second. The tree is
in exactly the state it was the day before, described more honestly — which is
the recurring hazard with these two numbers and the reason the run notes carry
the `src/` side as well. Read the ratios against the *tree* row of the scope
table below, not against `crates/` alone.

`cloc_akuma.py` also reports a second, different safety number: **95.6% of
production code under `crates/` sits outside any `unsafe` block.** The two answer
different questions and quoting only one misleads — the first is a *guarantee*
(the compiler refuses `unsafe` in that crate at all), the second a *measurement*
(lines that happen not to be in a block, in crates where one still could be
added). A crate with a single three-line block in three thousand lines scores 0%
on the first and 99.9% on the second.

### Production vs test `unsafe`

The counter splits the two, because a kernel test that pokes a page table is not
the same liability as a site on a live syscall path:

| scope | total | production | test |
|---|---:|---:|---:|
| `crates/` | 422 | 411 | 11 |
| `src/` | 88 | **11** | **77** |
| ├─ `src/syscall/` (enforced) | **0** | **0** | 0 |
| ├─ `src/console.rs` (enforced) | **0** | **0** | 0 |
| tree | **510** | **422** | **88** (17%) |

Regenerated 2026-09-01
([`AKUMA_EXCEPTIONS_EXTRACTION.md`](../archive/AKUMA_EXCEPTIONS_EXTRACTION.md)).
`src/` production **91 -> 11**, `crates/` **331 -> 411**, tree production
unchanged at **422**. The largest single relocation this table has recorded, and
the cleanest: the counts on the two sides sum exactly, so nothing was quietly
rewritten under cover of a move. `src/`'s remaining 11 are listed in the head
entry; its 77 test sites are untouched and are still the boot suite forging trap
frames by hand, which is the job.

The run before it, 2026-09-01 (`AKUMA_FDT_EXTRACTION.md`), read `crates/`
335/324/11 and `src/` 181/104/77, tree **516/428/88**. `src/` production 113 ->
**104**, `crates/` 321 -> **324**. Unlike every earlier row in this section the
tree total actually *falls* (434 -> 428) rather than holding while sites
relocate: three of the nine `src/` sites removed were the same
`Fdt::from_ptr` call written out three times, and two more were the same
speculative magic-check written twice. Deduplication, not just relocation — the
only kind of `unsafe` reduction that costs nothing to reason about.

This whole table is now emitted by the counter (`unsafe sites by scope`) rather
than assembled by hand from two runs, and **`src/` is in the per-crate table
above too**, marked `bin`. It had been omitted on the grounds that a bin crate
can never be `forbid`-enforced — which is true, and which left the tree's single
largest concentration of `unsafe` off the one table that measures `unsafe`.
Added 2026-08-31 (`INLINE_ASM_CLEANUP.md` §6).

Regenerated 2026-08-31 (third run that day) after `src/allocator.rs` became
[`akuma-alloc`](../archive/AKUMA_ALLOC_EXTRACTION.md) — see "The allocator is a
quarantine, not a cleanup" below. `src/` production fell 137 -> **116** while `crates/` rose
300 -> **320**: a move, not a removal, and that is the whole intent. The run
before it, the same day, read `crates/` 311/300/11 and `src/` 214/137/77 after
the framebuffer removal
([`FRAMEBUFFER_REMOVED.md`](../archive/FRAMEBUFFER_REMOVED.md)).

The run before that (earlier on 2026-08-31) read `crates/` 304/293/11 and
`src/` 239/162/77, tree **543/455/88**. `src/` fell 17 while `crates/` rose 7,
and the asymmetry is the point: the operations did not disappear, they moved
behind named functions in the crate that owns the thing being poked. Seven
crate-side sites replaced seventeen call-site ones, and the obligation is now
stated once instead of at every call.

The run before *that* (2026-08-30) read `crates/` 330/319/11 and `src/`
315/199/116, tree **645/518/127**. That drop was the `akuma-cpu` migration: 183
`asm!` sites that each carried a trivially-dischargeable `unsafe` block became
safe calls.

`src/`'s boot suite still holds most of its test share — the in-kernel tests
build page tables and forge trap frames by hand, which is the job. Production
density is **7.7 sites per kloc** of production code (was 8.6, and 9.8 before
that).

### The enforced subtrees in `src/`

There are two, as of 2026-08-31. `src/console.rs` joined `src/syscall/` when its
three PL011 register accesses became one `unsafe` in `crates/akuma-uart`
([`AKUMA_UART_EXTRACTION.md`](../archive/AKUMA_UART_EXTRACTION.md)). It is a
single file rather than a directory, but the mechanism is identical — a
module-level `#![forbid(unsafe_code)]` — and the motive is sharper: it is the
file that has to keep working when the allocator is what broke.


`src/syscall/` (23 files, 11,443 lines) carries `#![forbid(unsafe_code)]` in its
`mod.rs` since 2026-08-31 and reads **0 sites, 100.0% safe**. A bin crate can
never be `forbid`-enforced as a whole — page-table and trap-frame work is the
job there — but a *module* can, and this is the module that runs with
userspace-controlled arguments on every call.

*Written when `src/exceptions.rs` held 87 of the bin crate's sites and was
offered as the reason a bin crate can never carry the ban. It left for
`akuma-exceptions` on 2026-09-01 and `src/` production is now 11 sites; the
claim about bin crates still holds, but it now rests on `src/main.rs`'s boot
entry and two `unsafe extern "C"` blocks rather than on volume.*

The ban means no `unsafe` is written there. It does **not** mean the syscall
layer is proven sound: the genuinely-unsafe operations moved into
`akuma-cpu`/`akuma-mmu`/`akuma-pmm`/`akuma-exec`, three of them gaining a real
runtime check on the way (a PMM-managed-range bounds check, an installed-TTBR0
check, an SPSR-targets-EL0 check) and one — `with_own_process_exclusive` —
discharging two of its three clauses and resting on an enumerated call site for
the third. Full accounting:
[`SYSCALL_UNSAFE_CLEANUP.md`](../archive/SYSCALL_UNSAFE_CLEANUP.md).

`crates/`'s *test* `unsafe` fell 29 -> 16 on 2026-08-30: 12 of those were
`akuma-syscalls-linux`'s layout transmutes, rewritten as `offset_of!`.

**Resolved 2026-08-30 — and the option recorded here was the wrong one.** This
said `akuma-syscalls-linux` could not take a plain `#![forbid(unsafe_code)]`
because its 12 `transmute` layout assertions lived in `#[test]` bodies, and
proposed `#![cfg_attr(not(test), forbid(unsafe_code))]` to ban only production
`unsafe`. That would have preserved the tests as written. Rewriting them was
better: `offset_of!` + `size_of_val` state the same facts *directly*, and a
failure names the field instead of reporting a byte mismatch at an index. The
crate now carries a plain `forbid`.

Rewriting them also surfaced a real defect the transmutes were hiding — `MsgHdr`
was the one struct in the crate with *implicit* padding (56 bytes, 52 named), so
`transmute`ing it to `[u8; 56]` read four uninitialised bytes. See
[`AKUMA_NET_SPLIT.md`](../archive/AKUMA_NET_SPLIT.md) §6.5.

The last row is the one worth re-reading after any change: `forbid` makes it a
compile error, so a non-zero value there would mean the *counter* is wrong, not
that the ban was bypassed. The script says so itself if it ever prints one.

### The 55.1% is the flattering denominator

It is measured against `crates/` only, and **this document has never counted
`src/` at all** — which is where the kernel actually is. Including it:

| scope | total code | in enforced-safe crates | |
|---|---:|---:|---:|
| `crates/` | 45,709 | 25,194 | 55.1% |
| `crates/` + `src/` | 88,987 | 25,194 | **28.3%** |
| production only (no test code) | 52,871 | 15,069 | **28.5%** |

Refreshed 2026-09-01 from the same run as the tables above; the enforced-crate
production subtotal is the sum of the `prod code` column over the 22 crates the
counter marks `forbid`.

And `src/` carries **181 `unsafe` sites** — none of which appear in either table
above. The second table's 324 is the `crates/` production subtotal, not the
kernel's.

Two things follow. The enforced-safe crates are numerous but *small*, because the
property is easiest to keep in a leaf. And the honest headline for the tree is
**28.3% enforced-safe**, not 55.1% — the extraction programme moves that number
up one leaf at a time, but it starts from a bin crate that is a large share of
the codebase.

The heading and the headline both name a figure that moves; both were stale by
one run when this was refreshed on 2026-09-01 (they read 45.4% / 22.3%, from
2026-08-30). If you edit either number, edit both, and take them from a run.

Two jumps in one day, all on **2026-08-30**:

- Emptying `akuma-net` of `unsafe` (the device layer left for `akuma-net-nic`,
  and the two `SocketHandle` transmutes were deleted outright) took `crates/`
  from 31.2% to 36.8%, and `akuma-firecracker` carried it to 37.9% — 23.3% ->
  37.9% in one branch, tree-wide 11.3% -> 18.5%.
- Splitting `akuma-exec` (`AKUMA_EXEC_SPLIT_AGAIN.md`) took it 37.9% -> **45.4%**,
  tree-wide 18.5% -> **22.3%**. That crate went from 209 `unsafe` sites to 128,
  and two of the crates carved out of it — `akuma-bkl` and `akuma-elf` — reached
  `forbid` after first being judged irreducible.
- The ext2 on-disk codec (`AKUMA_EXT2_CLEANUP.md` §5 steps 1–2) emptied
  `akuma-ext2`'s blit and symlink families — 16 of its 18 production sites — and
  the orphaned-lock protocol landed as `akuma-locks-rw` (§5 step 3): enforced
  crates 20 -> 21, `crates/` 45.4% -> **45.9%**, tree-wide 22.3% -> **22.9%**.
  ext2's residual sites are the lock-recovery ones §5 step 4 removes.
- §5 step 4 removed them (2026-08-31): `akuma-ext2` swapped
  `spinning_top::RwSpinlock<Ext2State>` for `akuma-locks-rw-cell`'s
  `RecoverableCell<Ext2State>`, the three `force_unlock_write` sites and the
  thread hooks that fed them were deleted, and the crate took `forbid`. Enforced
  crates 21 -> **22 of 32**; `akuma-ext2`'s 3,043 production lines moved from
  unenforced to enforced, the largest single crate to make the move so far.
  Cost, measured (`scripts/benchmarks/locks_rw_ab.sh`): **+1.2 ns** per
  uncontended write acquire and **+0.8 ns** per read, against filesystem
  operations that cost microseconds.

## Not enforceable, and why

These crates contain `unsafe` that is not an artifact of convenience — removing
it would mean removing the crate's reason to exist.

**Counts are generated, not grepped** (2026-08-30):

```bash
HOST=$(rustc -vV | sed -n 's/^host: //p')
cargo build --release --manifest-path userspace/devtools/Cargo.toml --target $HOST
userspace/devtools/target/$HOST/release/akuma-cloc src crates   # "Unsafe by crate" section, in seconds
userspace/devtools/target/$HOST/release/akuma-cloc --self-test  # before trusting a surprising number
```

The safety ratchets run the same Rust counter via `scripts/akuma-cloc`. Older measurements below name the retired Python implementation.

**Pass exactly `src crates`, and no narrower path alongside them.** Until
2026-08-31 the walker appended every file under every root argument with no
deduplication, so overlapping roots (`src crates src/syscall`) or a repeated one
double-counted the shared files — every column doubling in lockstep, which reads
as a plausible number rather than an obvious fault: `src/syscall` reported 46
files / 22,886 code against a true 23 / 11,443. The walker deduplicates now and
prints a `note:` when arguments overlap, and `--self-test` pins it. The
git-revision path (`walk_rev`) never had the bug — it filters one `git ls-tree`
listing, which names each path once.

`cloc_akuma.py` counts `unsafe` tokens lexed in **code** context, so a mention in
a doc comment, a string literal or an `asm!` body does not count — which a grep
cannot distinguish. The check that this works: every crate in the first table
reports **0 sites** despite several of them containing the word (in their own
`#![forbid(unsafe_code)]` line, if nothing else), and `forbid` makes a real
`unsafe` there a hard compile error.

The one figure that changed when the counts became generated is `akuma-exec`:
~216 (grep, 2026-08-28) → 221 (lexer, 2026-08-29). The old number came from
`grep -c`, which counts *lines containing* `unsafe`; 232 lines in that crate
mention it, 221 are real sites, and the two errors happened to partly cancel.

**Regenerated 2026-09-01** (after
[`AKUMA_EXCEPTIONS_EXTRACTION.md`](../archive/AKUMA_EXCEPTIONS_EXTRACTION.md)).
The whole `sites` column is from that one run, not just the new rows. Three rows
were **missing entirely** until this regeneration: `akuma-gic` and `akuma-psci`
had been created later on the day of the previous run, and `src (bin)` had been
promised by the "Production vs test `unsafe`" section above and never added.
A hand-maintained column hides drift in both directions — the previous run
caught `akuma-cpu` 19 -> 32 and `akuma-primitives` 14 -> 4 moving opposite ways;
this one caught three rows that simply were not there. Sorted by site count, so
the shape of the list is visible: a short head of genuinely hardware-facing
crates and a long tail holding one obligation each.

| crate | sites | why it is irreducible |
|---|---:|---|
| `akuma-slot-table` | 9 | the lock-free per-slot `*mut Process` store under the process table — FREE/ACTIVE/RETIRED state, the reuse generation, the retire timestamp, and every deref of those pointers. Generic `SlotTable<T, N>`, never names `Process`. One stated contract at the top of `lib.rs`: a slot's `Box<T>` is dropped only by `reclaim_retired` after a cooldown that outlasts any held stale pointer, and within a generation the pointer is immutable. The shape `akuma-locks-rw-cell`/`akuma-gic` use |
| `akuma-exceptions` | 29 | the vector table, the EL0/EL1 trap handlers and the fault repair behind them. Irreducible in the strongest sense on this list: `forbid` rejects `global_asm!` and `#[unsafe(no_mangle)]` outright, and this crate is a vector table plus the five handlers it `bl`s. One stated contract at the top of `lib.rs` covers all of them, the shape `akuma-gic` uses. Was 80 in an older run, 38 just before 2026-10-21, when the nine call-site `unsafe` blocks around `map_user_page` left with the mmu facade ([`AKUMA_MMU_SAFE_FACADE.md`](../archive/AKUMA_MMU_SAFE_FACADE.md)) |
| `akuma-mmu` | 20 | page tables, `UserAddressSpace`, ASIDs, the per-core TTBR free gate. Was 64; the `oof-part-2` branch moved ~6 raw-pointer sites in as safe helpers for `akuma-exec` (`write_phys`, `read_current_user_val`, `with_phys_bytes_mut`, `write_current_user_val`, and 2026-09-02 `UserAddressSpace::demote_range_to_ro`, walking `self.l0_frame`, so `akuma-exec`'s CoW-fork path holds no `unsafe`). Was 71 until 2026-10-21: the facade made the free `map_user_page{,_no_flush}` safe (`#[must_use]` obligations, not `unsafe`), deleted the raw-pointer free `demote_range_to_ro` and the `usize → fn` shootdown transmutes, and merged the TTBR0 installs into one leaf ([`AKUMA_MMU_SAFE_FACADE.md`](../archive/AKUMA_MMU_SAFE_FACADE.md)). What remains: the one walk `unsafe` (`table`/`table_phys`), the TTBR0 and CR3 leaves, linker symbols, and the named user-access helpers' internals |
| `akuma-cpu` | 32 | `asm!` is unconditionally unsafe; the crate exists so ~160 tree-wide sites don't each have to say so |
| `akuma-alloc` | 20 | the `GlobalAlloc` impl, raw span claiming into Talc, and the canary reads/writes either side of every user pointer. **Deliberately quarantined rather than reduced** — see below |
| `src` (bin) | 3 | not a crate and never `forbid`-able as a whole: `akuma_fdt::locate` plus one `unsafe extern "C"` linker-symbol block each in `src/main.rs` and `src/smp_shared.rs`. **Only the first is an operation.** Was 91 before the exception path left, 11 before the boot-entry cleanup. Its two enforced *subtrees* (`src/syscall/`, `src/console.rs`) read 0 |
| `akuma-locks-rw-cell` | 8 | the `UnsafeCell<T>` derefs that turn an `akuma-locks-rw` ticket into `&T` / `&mut T`, plus the two `Send`/`Sync` impls that let the cell cross cores. Stable Rust cannot mint `&mut T` from `&self` without them, which is exactly why `akuma-locks-rw` carries no value and this crate exists. Irreducible *and* deliberately tiny: 206 lines, generic over `T`, so the obligation is discharged once for every consumer — the same bargain `lock_api` makes |
| `akuma-gic` | 5 | the whole GICv3 driver — distributor, redistributor, the `ICC_*_EL1` CPU interface. Every address passed to `mmio_w32`/`mmio_r32` is a device-mapped GIC register; do not lower those to `write_volatile`, which may emit a writeback form and make QEMU's HVF backend assert |
| `akuma-not-even-once` | 5 | `UnsafeCell` boot-registration cells; the safe alternative (`Spinlock<Option<T>>`) is a lock on the hottest indirection in the kernel |
| `akuma-primitives` | 4 | IRQ masking, per-CPU registers, the console writer |
| `akuma-fdt` | 3 | materialising the boot DTB: the eight-byte header probe and the `from_raw_parts` that follows it. **The whole crate exists to be these three**, so that `main.rs`, `platform.rs` and `smp_shared.rs` need none — see below |
| `akuma-pmm` | 3 | the physical frame allocator's own bookkeeping — the invariant that justifies them is this crate's own bitmap state, so they cannot move |
| `akuma-psci` | 2 | `smc_call` and `hvc_call`, one fixed instruction each with no branch inside the asm. **Deliberately not in `akuma-cpu`**: `smc` with `SYSTEM_OFF` halts the machine and with `CPU_ON` starts a core at an address you supply, so putting it in the crate every module depends on would let any safe code in the tree power the box off. Note the distinction — the *crate's own* `call`/`hvc_call`/`smc_call` are safe `pub fn`s, because the obligation being discharged is the `asm!` keyword; what stays out of `akuma-cpu` is the instruction, not the safety. Since 2026-09-01 this is also the kernel's **only** way to stop a machine: `halt()` calls `SYSTEM_OFF` |
| `akuma-timer` | 1 | CNTV/PL031 register access |
| `akuma-uart` | 1 | the single statement that `DEV_UART_VA` is a mapped PL011 window. The crate exists to hold exactly this |

**`akuma-fdt` was born into this table on 2026-09-01**, and it is the clearest
case in it of a crate whose *only* product is a discharged obligation. Before it,
"this pointer holds a complete FDT" was asserted six times in three files — twice
as a speculative `read_volatile` looking for the magic, and three times as
`Fdt::from_ptr` — because `fdt::Fdt::new(&[u8])` is safe and only the
pointer-to-slice step is not. Finding the blob's length once turns every consumer
into safe code: `platform::install_fdt_device_map` stopped being an `unsafe fn`
in the same change, and `smp_shared::probe_dtb` lost both of its blocks.

Two things came out of it that the duplication had been hiding. The replaced
sites disagreed about validation — two did none at all when the bootloader
supplied a pointer, one checked the magic but not the declared size — and
`Fdt::from_ptr` itself bounds `totalsize` not at all, so a wild pointer yields a
multi-gigabyte slice. And `fdt::Fdt::new` accepts any blob with a good header,
while `Fdt::memory()` and `Fdt::cpus()` **panic** on a missing node; this kernel
calls both and builds `panic = "abort"`. `Dtb::parse` checks for both nodes, so
the fallbacks the consumers already had ("using default 256MB", "staying
single-core") are what a malformed tree gets instead of a dead kernel.

**Three crates left this table on 2026-08-30**, all from the `akuma-exec` split:

- **`akuma-bkl`** (would have been listed at 4). Three sites were a hand-rolled
  `RawRwSpinlock` with **no consumers at all** — it shadowed
  `spinning_top::RwSpinlock` by name, so every grep for call sites found the
  *other* type's. A `#[deprecated]` probe settled it in one build. The fourth,
  `current_core_id`'s `mrs mpidr_el1`, moved to `akuma-primitives`.
- **`akuma-elf`** (would have been listed at 6). All six were "put these bytes in
  that frame" through `phys_to_virt`; they became
  `UserAddressSpace::write_page_bytes`, where `&mut self` is a real exclusivity
  proof.
- **`akuma-net`**, below.

The pattern in both new cases: the first analysis asked whether the *operation*
could be made safe and concluded no. The question that worked was **who owns the
thing being vouched for** — and in both cases the owner was already in scope.

**`akuma-net` left this table on 2026-08-30.** It was listed at ~43 sites for
"DMA-visible buffers and virtio descriptor rings" — a correct description of the
code, but of code that did not have to live in the same crate as the TCP/IP
stack. Splitting `akuma-net-nic` out moved every one of those sites into a crate
that is *only* the device, and `akuma-net` now carries `forbid`. The lesson
generalises: "irreducible" is a property of a body of code, not of a crate, and
a crate is irreducible only until someone draws the seam in the right place.
See [`AKUMA_NET_SPLIT.md`](../archive/AKUMA_NET_SPLIT.md) §5.1c.

**`akuma-net-nic` and `akuma-virtio` left it on 2026-12-05**, listed until then as "DMA-visible frame
arenas ..." and "MMIO and DMA by definition". Neither turned out to be: each `unsafe` vouched for a
fact some owner could hold as a value (a leased DMA slot, a validated MMIO window), and once the owner
held it the callers were safe ([`AKUMA_NET_NIC_FORBID.md`](../archive/AKUMA_NET_NIC_FORBID.md)).
| `akuma-syscalls-linux` | 12 | `transmute` layout assertions that pin `repr(C)` ABI types against Linux headers — **all 12 are in `#[test]` bodies**; the production half is unsafe-free (see above) |
| `akuma-timer` | ~8 | `mrs`/`msr` on CNTV/PL031 |
| `akuma-pmm` | ~6 | volatile reads/writes to physical frames |
| `akuma-firecracker` | ~2 | `pub unsafe fn describe_ptr` takes a raw FDT pointer from the caller — the unsafety is the *contract*, not the body |

**Two of these are worth re-checking as they shrink**, but neither is close
today: `akuma-firecracker`'s two sites are one genuinely-unsafe public signature
plus its own body, and `akuma-syscalls-linux`'s are layout assertions that could
in principle move to a checked byte-comparison.

### The allocator is a quarantine, not a cleanup

Full record: [`AKUMA_ALLOC_EXTRACTION.md`](../archive/AKUMA_ALLOC_EXTRACTION.md).

`akuma-alloc` (2026-08-31) is the first crate extracted with **no intention of
ever making it `forbid`**, and it is worth being explicit about why, because
every other entry in this document is about driving `unsafe` down.

It reports the lowest safe percentage in the tree — **57.0%**, 20 sites in 605
production lines — and that is the successful outcome. The goal was not to
reduce the kernel's total `unsafe`; the counter above shows it did not (`src/`
production 137 -> 116, `crates/` 300 -> 320). The goal was to get 20 trusted but
genuinely difficult sites — the `GlobalAlloc` impl, raw span claiming into Talc,
canary reads and writes either side of every user pointer — **out of the bin
crate**, where they sat amongst code that has no business being near them, and
into something with a name, a stated contract and a dependency list you can
read in one screen.

The dependency list is the part that actually earns the move. The pre-move file
reached into `akuma-exec` and, worse, into `crate::syscall` — an allocator
depending on the syscall layer *that allocates*. What is left depends only on
`akuma-primitives`, `akuma-pmm`, `talc` and `spinning_top`.

**How that inversion was removed matters, because the first attempt got it
wrong.** All five offending call sites were initially preserved as `OnceCopy`
hooks the bin registered at boot. That is worth recording as an anti-pattern: it
kept the inverted dependency — merely inverted *again*, through a function
pointer — and charged a registration step and 62 lines of machinery for the
privilege. Hooks are the right tool when a lower layer genuinely must call back
into a higher one (`PmmHooks`' reclaim ladder). They are the wrong tool when the
code simply belongs somewhere else.

None of the five was part of allocating. Four went where they belonged and the
fifth was deleted:

| was in the allocator | now |
|---|---|
| `#[global_allocator]` | `src/main.rs`. A **binary-level declaration**: a library that makes it decides the allocator for everything linking it. The crate exports `KernelAllocator`; the bin installs it |
| `#[alloc_error_handler]` + `current_process_shared` + `return_to_kernel` | `src/main.rs`. Also binary-level, and its body is OOM *policy* — "kill the process, not the kernel" — which needs the process table the heap should not know about |
| `syscall_counters::dump()` on allocation failure | that same handler. Returning null from `alloc` reaches it immediately, so the dump lost nothing by moving to where whole-kernel diagnostics belong |
| `current_syscall_nr()` + `current_thread_id()` on the `[HEAP]` line | **deleted.** Attribution on a 5 MB-boundary progress print did not justify an allocator knowing about syscalls or threads. The line still reports the size that drove the growth |

Zero hooks, and the crate needs no unstable feature. It is a plain `no_std`
library, so it is in `default-members` and builds for the host — which the hooked
version could not do (`#[alloc_error_handler]` "conflicts with allocation error
handler in: std"). Getting the layering right was what made it host-buildable;
that was a consequence, not the goal.

Expect more crates shaped like this one. "Isolate the trusted-but-difficult
`unsafe` so most of the kernel can stay safe" is a different objective from the
`forbid` tables above, and a crate that scores badly on those tables can still
be the right answer.

## Why the ban lives in `lib.rs` and not `Cargo.toml`

Cargo's `[lints]` table cannot express it per-crate here. Every crate inherits
the workspace lint set with:

```toml
[lints]
workspace = true
```

and Cargo rejects mixing that with crate-local lints outright:

```
cannot override `workspace.lints` in `lints`, either remove the overrides
or `lints.workspace = true` and manually specify the lints
```

So spelling the ban in `Cargo.toml` would mean dropping the inherit and copying
the whole ~45-entry `[workspace.lints]` table into each of ten manifests — ten
copies to drift out of step, which is the exact class of duplication
[`../archive/TRIM_FAT_EMBARASSING_DUPLICATIONS.md`](../archive/TRIM_FAT_EMBARASSING_DUPLICATIONS.md)
exists to remove. The crate-level attribute is one line, is scoped to the crate,
and composes with the inherited lints.

If a future Cargo grows additive crate lints, moving the ban into the manifests
is mechanical.

## Adding a crate to the list

1. `grep -rn '\bunsafe\b' crates/<name>/src/ --include='*.rs'` — check the hits
   are code, not doc comments (`akuma-rump`'s only hit was a doc comment).
2. Add `#![forbid(unsafe_code)]` after any existing `#![...]` attributes.
3. `cargo clippy -p <name> --target $HOST -- -D warnings` and
   `cargo test -p <name> --target $HOST`.
4. Add a row above.

## Budgets: `unsafe`, copies and `mut`

Three per-component counts, each with a gate that fails on growth (a component with no
entry starts at 0) and a `--update` that writes the increase into a budget file, so the
increase is reviewed beside the code that needed it. A decrease never fails and `--update`
ratchets it down. All three are counted by `scripts/cloc_akuma.py`'s lexer, in production
code only (not comments, strings, `#[cfg(test)]` items or test files).

| measure | gate | budget | counts |
|---|---|---|---|
| `unsafe` | `scripts/check_unsafe_budget.py` | `unsafe-budget.json` | `unsafe` keyword sites; also that a `forbid` crate still forbids |
| copies | `scripts/check_budgets.py copy` | `copy-budget.json` | `.clone()`, `.cloned()`, `.to_vec()`, `.to_owned()`, `.to_string()` calls, and calls to the whole-`FileDescriptor` copiers `get_fd(`/`table_get(` |
| `mut` | `scripts/check_budgets.py mut` | `mut-budget.json` | `mut` keywords: `let mut`, `&mut`, `mut self`, `static mut` |

The copy measure is wider than `.clone()` on purpose: the costliest copies in the tree were a
whole `FileDescriptor` copied with `.cloned()` on the syscall path, and a `.clone()`-only count
would not move when they are fixed. A copy that must stay (an `Arc` handed out of a locked
static, a snapshot taken under a lock before I/O) is a reason in the budget diff, not a
violation. Background: [`../archive/CLONE_AND_MUT_BUDGETS.md`](../archive/CLONE_AND_MUT_BUDGETS.md).
