//! AArch64 instructions that are **safe to execute**, behind safe functions.
//!
//! # Why this crate exists
//!
//! `core::arch::asm!` is unconditionally `unsafe`, so every barrier, cache
//! maintenance op and system-register read in the tree carried an `unsafe` block.
//! Every one of those blocks vouches for the same fact: that executing `dsb ish`
//! cannot violate memory safety.
//!
//! The tree was migrated onto this crate on **2026-08-31**
//! (`docs/archive/INLINE_ASM_CLEANUP.md`): **218 `asm!` sites outside this crate
//! became 35**, and `unsafe` sites fell 645 -> 543 tree-wide (production 518 ->
//! 455), as counted by `scripts/cloc_akuma.py`. What is left outside is
//! the exclusion list below, plus raw MMIO `ldr`/`str`, the GICv3 `ICC_*` writes,
//! the PSCI `hvc`/`smc` conduit, `adrp` symbol loads, and `global_asm!`.
//!
//! It cannot. Neither can `isb`, `wfi`, `ic iallu`, a `dc cvau` on any address,
//! or reading `ESR_EL1`. These are `unsafe` for a *syntactic* reason, not a
//! semantic one, and an `unsafe` block that is always trivially discharged is
//! worse than none: it trains the eye to skip exactly the construct that is
//! supposed to stop it.
//!
//! This is the same argument `akuma_primitives::mmio` makes for device registers
//! — "`unsafe` marking the wrong thing" — applied to the instruction set. The
//! obligation is discharged **once, here**, instead of at every call site.
//!
//! # What is deliberately NOT here
//!
//! Instructions whose effect is a change of control flow or address space, where
//! the caller genuinely does have a proof obligation:
//!
//! - `msr ttbr0_el1` — swaps the address space out from under live pointers.
//! - `msr elr_el1` / `msr spsr_el1` — the resolve-and-retry mechanism; writing
//!   these redirects where the CPU returns to.
//! - `msr vbar_el1` — installs the vector table.
//! - `msr tpidr_el1` / `tpidrro_el0` — re-points every per-thread static: the
//!   kernel's own per-thread base, and the thread id `current_tid` indexes every
//!   per-slot static with. (`tpidr_el0` — userspace's TLS base, which the kernel
//!   never reads through — moved *into* the crate as
//!   [`sysreg::set_tpidr_el0`]; see its doc for why the three registers are not
//!   one rule.)
//! - `mov sp, x` and `mov x30, x` — retarget every later stack access, and the
//!   next `ret`. Reading both is in [`reg`]; writing neither is.
//! - `dc zva` — unlike every other `dc`, it **writes** the block it names.
//! - Raw `ldr`/`str` (device MMIO), and the GICv3 `ICC_*` writes that gate
//!   interrupt delivery for a whole PE.
//!
//! Those stay `unsafe` at their call sites, where the argument for them is
//! specific. Reading `TTBR0_EL1` is here; writing it is not — the asymmetry is
//! the point, and mirrors the seam `akuma_primitives::preempt` already documents
//! for `TPIDRRO_EL0` ("reading moves, writing does not").
//!
//! Two modules sit deliberately *inside* the line rather than outside it —
//! [`daif`] (the interrupt mask) and [`vtimer`] (the timer comparator). Both
//! change control flow, so both look excludable; neither is, because the
//! obligation they can break is a **discipline** property of the surrounding
//! code (unmasking inside a critical section, arming a deadline the tick policy
//! did not choose) that no `unsafe` block at the call site could discharge. Each
//! module header states the argument, and names the type that does enforce it.
//!
//! # Inlining
//!
//! Every function is `#[inline(always)]`. These wrap a single instruction on the
//! hottest paths in the kernel (the fault handler, the TLB shootdown, the idle
//! loop); a call would cost more than the instruction. Cross-crate that needs the
//! attribute, not a hope — the same lesson `akuma_mmu::as_trace` learned when it
//! stopped folding after moving to another crate.
//!
//! # Host builds
//!
//! Off `all(target_os = "none", target_arch = "aarch64")` every function is a
//! no-op (or returns 0), so host unit tests in consuming crates link and run.
//!
//! **The gate is the conjunction, and both halves were learned the hard way.**
//!
//! *Not `target_arch` alone.* This was written as `cfg(target_arch = "aarch64")`
//! first, which is a trap on this project: the development host *is*
//! `aarch64-apple-darwin`, so the gate was true under `cargo test` and the
//! wrappers really executed — `tlbi`, `dc cvau` and `mrs esr_el1` are EL1
//! instructions, and the first host test died with `SIGILL`.
//!
//! *Not `target_os` alone.* That was the gate here until 2026-09-03, and it was
//! correct for exactly as long as this tree had one bare-metal target.
//! `x86_64-unknown-none` is also `target_os = "none"`, so the moment an amd64
//! target existed (`amd64/`) every one of these functions tried to emit AArch64
//! instructions into x86 codegen. The symptom was not subtle — `invalid
//! instruction mnemonic 'mrs'` — but the blast radius was: because
//! `akuma-primitives` calls into this crate and nearly everything calls into
//! `akuma-primitives`, **39 of 52 crates failed to build for x86_64 and 13
//! passed**. Fixing the gate alone took that to 34 passing, with the remaining
//! 18 blocked by genuinely AArch64-specific code elsewhere. Measured
//! 2026-09-03; regenerate with the loop in
//! `docs/archive/REDUCING_PLATFORM_DEPENDENCY.md` §0.1.
//!
//! The lesson generalises to every other bare-metal gate in the tree —
//! `akuma_primitives::preempt::current_tid` among them — and those are still
//! `target_os`-only. They are latent duplicates of this bug: harmless while
//! nothing on x86 calls them, wrong the moment something does.
//!
//! # What x86_64 gets today
//!
//! The host stub plus real x86 arms — [`barrier`], [`park`] (the idle
//! brackets and `halt`), [`daif`] — the read-only [`ctlreg`] control registers
//! **plus their named writers** (`enable_fpu`, `enable_xsave`,
//! `enable_smep_smap`, `set_cr0_wp`; no raw write), [`interrupts`] (`on` /
//! `off`), [`rng`], and the `msr` closed set — and a **placeholder, not a port**, everywhere else: a no-op `dsb_ish` and a
//! `park::wfi` that does not park are wrong on real x86 hardware.
//!
//! [`daif`] went real on 2026-09-08 for the amd64 C1 process-table step
//! (`proposals/NEXT_AGENT_AMD64_STEP6_AND_5B.md`): `mask_irq`/`unmask_irq`/
//! `restore`/`read` are `cli`/`sti`/`pushfq`-`popfq`, and making them real is
//! what turns every `IrqGuard` in `akuma-primitives`' callers from a silent
//! no-op into a working mask on this target. **The one thing the arm does not
//! do is normalise polarity** — AArch64's `DAIF.I` (set = masked) and x86's
//! `RFLAGS.IF` (set = enabled) disagree, and the module header records the
//! divergence at [`daif::read`] rather than papering over it, because a
//! normalised `read` could not carry enough state back through `restore`.
//! Callers that only round-trip never see the difference. The rest — `tlb`,
//! `vtimer`, `sysreg`, `cache` — still leak AArch64 encodings and want the
//! neutral vocabulary `docs/archive/REDUCING_PLATFORM_DEPENDENCY.md` §3
//! describes.

#![cfg_attr(not(test), no_std)]
#![allow(clippy::inline_always, clippy::must_use_candidate)]

/// x86_64 control registers: every read, and the writes the kernels need as
/// **named functions**.
///
/// `mov reg, crN` copies a register into a local: it dereferences nothing and has
/// no side effect, so every read is safe to execute — the same judgement the
/// system registers in [`sysreg`] make for AArch64.
///
/// A **raw** write is not here and will not be: `mov cr0, rax` can turn paging
/// or write-protection off, `mov cr3, rax` switches the address space under the
/// running code, and `mov cr4, rax` flips SMAP/SMEP/PAE — the same asymmetry as
/// `TTBR0_EL1` (read here, written elsewhere). What the two kernels actually
/// need to write is a handful of fixed semantics — enable the FPU/SSE, enable
/// XSAVE, enable SMEP/SMAP, set WP — and each is here as a named function that
/// read-modify-writes exactly its own bits, the closed-set design [`msr`] and
/// `akuma-port` already draw: a `write_cr0(bits)` would let safe code turn
/// paging off; [`set_cr0_wp`] cannot.
///
/// Off x86_64 bare metal every read returns 0 and every writer does nothing,
/// like the rest of the crate's host stubs.
pub mod ctlreg {
    /// `CR0`: `PE`, `WP`, `PG`, …
    #[inline(always)]
    pub fn cr0() -> u64 {
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        {
            let v: u64;
            // SAFETY: a register copied into a local; no memory, no side effect.
            unsafe {
                core::arch::asm!("mov {}, cr0", out(reg) v, options(nomem, nostack, preserves_flags));
            };
            v
        }
        #[cfg(not(all(target_os = "none", target_arch = "x86_64")))]
        0
    }

    /// `CR2`: the faulting linear address after a page fault.
    #[inline(always)]
    pub fn cr2() -> u64 {
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        {
            let v: u64;
            // SAFETY: as `cr0`.
            unsafe {
                core::arch::asm!("mov {}, cr2", out(reg) v, options(nomem, nostack, preserves_flags));
            };
            v
        }
        #[cfg(not(all(target_os = "none", target_arch = "x86_64")))]
        0
    }

    /// `CR3`: the active top-level page table and its PCID/flag bits.
    #[inline(always)]
    pub fn cr3() -> u64 {
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        {
            let v: u64;
            // SAFETY: as `cr0`.
            unsafe {
                core::arch::asm!("mov {}, cr3", out(reg) v, options(nomem, nostack, preserves_flags));
            };
            v
        }
        #[cfg(not(all(target_os = "none", target_arch = "x86_64")))]
        0
    }

    /// `CR4`: `PAE`, `SMEP`, `SMAP`, `PCIDE`, …
    #[inline(always)]
    pub fn cr4() -> u64 {
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        {
            let v: u64;
            // SAFETY: as `cr0`.
            unsafe {
                core::arch::asm!("mov {}, cr4", out(reg) v, options(nomem, nostack, preserves_flags));
            };
            v
        }
        #[cfg(not(all(target_os = "none", target_arch = "x86_64")))]
        0
    }

    // The raw writers. Private on purpose: the public surface is the named
    // semantics below — a raw `write_crN(bits)` is exactly what must not be
    // callable from safe code.

    /// `mov cr0, rax`.
    #[inline(always)]
    fn write_cr0(v: u64) {
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: writes back the register's own read with only a named
        // function's bits changed; the semantic obligation is that caller's.
        unsafe {
            core::arch::asm!("mov cr0, {}", in(reg) v, options(nomem, nostack, preserves_flags));
        };
        #[cfg(not(all(target_os = "none", target_arch = "x86_64")))]
        let _ = v;
    }

    /// `mov cr4, rax`.
    #[inline(always)]
    fn write_cr4(v: u64) {
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: as `write_cr0`.
        unsafe {
            core::arch::asm!("mov cr4, {}", in(reg) v, options(nomem, nostack, preserves_flags));
        };
        #[cfg(not(all(target_os = "none", target_arch = "x86_64")))]
        let _ = v;
    }

    // The bits the named writers below touch, spelt once.
    const CR0_MP: u64 = 1 << 1;
    const CR0_EM: u64 = 1 << 2;
    const CR0_WP: u64 = 1 << 16;
    const CR4_MCE: u64 = 1 << 6;
    const CR4_OSFXSR: u64 = 1 << 9;
    const CR4_OSXMMEXCPT: u64 = 1 << 10;
    const CR4_OSXSAVE: u64 = 1 << 18;
    const CR4_SMEP: u64 = 1 << 20;
    const CR4_SMAP: u64 = 1 << 21;

    /// Rewrite `CR3` with its own value: the architectural flush of every non-global TLB entry on this core.
    ///
    /// No mapping changes and the root stays the live one; the walk simply happens again on the next access. This is the
    /// receiving half of a shootdown IPI. (Switching address spaces is `CR3` with *another* root, which is not here.)
    #[inline(always)]
    pub fn flush_non_global() {
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: reloading the CR3 already active changes no mapping.
        unsafe {
            core::arch::asm!("mov rax, cr3", "mov cr3, rax", out("rax") _, options(nostack));
        };
    }

    /// Make the FPU and SSE usable on this core.
    ///
    /// `CR0.EM=0`, `CR0.MP=1`, `CR4.OSFXSR=1`, `CR4.OSXMMEXCPT=1` — exactly the four bits `boot.s`
    /// installs on the BSP in long mode (so an AP or a whole kernel that
    /// skipped `boot.s`'s step matches it), every other bit of both registers
    /// written back as read.
    ///
    /// Without them an SSE instruction takes `#UD` and `x87`/SSE state is not
    /// context-switched by `fxsave`/`xsave` — SIGILL for a ring-3 program that
    /// did nothing wrong. With them, SIMD exceptions arrive as `#XM` (vector
    /// 19) rather than `#UD`, which is what a handler can decode.
    ///
    /// CR0.NE (native exceptions, bit 5) is deliberately not among them: the
    /// boot paths this mirrors never set it, and changing that fact here would
    /// be a behaviour change for the BSP/AP pair, not a move.
    pub fn enable_fpu() {
        write_cr0((cr0() & !CR0_EM) | CR0_MP);
        write_cr4(cr4() | CR4_OSFXSR | CR4_OSXMMEXCPT);
    }

    /// Enable XSAVE on this core: `CR4.OSXSAVE=1` (bit 18), then `XCR0=xcr0`
    /// through `xsetbv` — in that order, because `xsetbv` is legal only once
    /// `OSXSAVE` is set (the reverse order `#GP`s).
    ///
    /// The caller owes the CPUID facts, which this crate cannot read for it:
    /// leaf 1 `ECX` bit 26 must say XSAVE exists, leaf `0xD` subleaf 0 `EAX`
    /// must say every bit of `xcr0` is supported, and bit 0 (x87) of `xcr0`
    /// must be set (architecturally required). A violation faults (`#GP` /
    /// `#UD`); it is not memory-unsafe, which is why the obligation is a doc
    /// and not an `unsafe` block.
    pub fn enable_xsave(xcr0: u64) {
        write_cr4(cr4() | CR4_OSXSAVE);
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: `OSXSAVE` was just set, so `xsetbv` is legal; the value's
        // validity is the caller's CPUID obligation above.
        unsafe {
            core::arch::asm!(
                "xsetbv",
                in("ecx") 0u32,
                in("eax") xcr0 as u32,
                in("edx") (xcr0 >> 32) as u32,
                options(nostack, preserves_flags)
            );
        };
        #[cfg(not(all(target_os = "none", target_arch = "x86_64")))]
        let _ = xcr0;
    }

    /// Enable machine-check exceptions on this core: `CR4.MCE=1`.
    ///
    /// With the bit clear (its value after `INIT`, so on every AP) a machine check does not
    /// raise vector 18: the CPU shuts down, and the machine resets with nothing printed (APM
    /// Vol. 2, 9.3.2). The caller has a vector-18 handler installed and has checked CPUID leaf 1
    /// `EDX` bit 7.
    pub fn enable_machine_check() {
        write_cr4(cr4() | CR4_MCE);
    }

    /// Enable `CR4.SMEP` and/or `CR4.SMAP` on this core.
    ///
    /// Bits 20 and 21, each only when asked — the two flags are what CPUID.01H:EBX bits 7 and
    /// 20 confirmed, and enabling a bit the part does not implement is
    /// reserved-bit-set in CR4, which faults on the next use.
    ///
    /// SMEP makes ring 0 *executing* a user page fault; SMAP makes ring 0
    /// *accessing* one fault unless `RFLAGS.AC` is set (see [`smap`]). Every
    /// other CR4 bit is written back as read.
    pub fn enable_smep_smap(smep: bool, smap: bool) {
        let mut cr4 = cr4();
        if smep {
            cr4 |= CR4_SMEP;
        }
        if smap {
            cr4 |= CR4_SMAP;
        }
        write_cr4(cr4);
    }

    /// Set `CR0.WP` (bit 16) on this core.
    ///
    /// From here a **ring-0 write** to a read-only page faults instead of
    /// silently succeeding — without it
    /// `.rodata` protection is a fiction and copy-on-write is impossible to
    /// reason about, because the supervisor bit alone grants write access.
    /// Every other CR0 bit is written back as read.
    pub fn set_cr0_wp() {
        write_cr0(cr0() | CR0_WP);
    }
}

/// x86_64 model-specific registers: the closed set this kernel touches.
///
/// # Why an enum and not `rdmsr(u32)`
///
/// Three files each carried their own `unsafe fn wrmsr(msr: u32, val: u64)` and
/// two their own `rdmsr`, with a different "the writes here set X and nothing
/// else" doc comment on each — a promise about the *callers* that nothing checked.
/// `wrmsr` with an arbitrary number is the most powerful instruction in the
/// architecture; with this closed set the number cannot be arbitrary, and the
/// obligation attaches to the register instead of to the file that happens to
/// define the wrapper. (The same shape as `akuma-port`: devices, not port numbers.)
///
/// # Which operations are safe
///
/// * **Every read.** `rdmsr` of one of these copies a register into a local; all
///   nine exist on every x86-64 part.
/// * **The two user bases, through a canonical check** ([`set_fs_base`],
///   [`set_user_gs_base`]). `wrmsr` of a non-canonical address to `FS_BASE` or
///   `KERNEL_GS_BASE` raises `#GP` *in ring 0*, so an unchecked
///   `arch_prctl(ARCH_SET_FS, 0x8000_0000_0000_0000)` was a user-triggerable kernel
///   fault. These two are what the program owns and the kernel never dereferences,
///   the same judgement as `sysreg::set_tpidr_el0`.
/// * **A one-entry PAT edit** ([`set_pat_entry_wc`]): one byte becomes write-combining,
///   the other seven are written back as read, and the obligation that no live
///   mapping selects that entry is a boot-order fact of the caller, stated at the
///   function. A wrong choice changes a memory type (a coherency hazard); it does not
///   hand safe code a pointer.
/// * **Nothing else.** [`write`] is `unsafe`: `GS_BASE` is the per-CPU base the kernel
///   dereferences on every per-CPU read, so a wrong value is a wrong pointer;
///   `LSTAR`/`STAR`/`EFER` re-point the syscall path, `APIC_BASE` enables the
///   interrupt controller, and a raw `PAT` write can re-type memory a live mapping
///   still selects.
///
/// Off x86_64 bare metal every read returns 0 and every write does nothing, like
/// the rest of the crate's host stubs.
pub mod msr {
    /// The registers.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    #[repr(u32)]
    pub enum Msr {
        /// `IA32_APIC_BASE`: LAPIC base address and the global enable.
        ApicBase = 0x1B,
        /// `IA32_PAT`: the page-attribute table.
        Pat = 0x277,
        /// `IA32_EFER`: `SCE`, `LME`, `NXE`.
        Efer = 0xC000_0080,
        /// `IA32_STAR`: the `syscall`/`sysret` segment selectors.
        Star = 0xC000_0081,
        /// `IA32_LSTAR`: the `syscall` entry point.
        Lstar = 0xC000_0082,
        /// `IA32_FMASK`: `RFLAGS` bits cleared on `syscall` entry.
        Fmask = 0xC000_0084,
        /// `IA32_FS_BASE`: the program's TLS base.
        FsBase = 0xC000_0100,
        /// `IA32_GS_BASE`: in ring 0, this core's per-CPU block.
        GsBase = 0xC000_0101,
        /// `IA32_KERNEL_GS_BASE`: parked by `swapgs`; the *program's* `%gs` while
        /// the kernel runs.
        KernelGsBase = 0xC000_0102,
        /// `VM_HSAVE_PA`: the SVM host save area base (APM Vol 2 §15.30.4).
        /// 4 KiB-aligned physical address, low 12 bits clear, never the VMCB
        /// page; contents are CPU-private, format is not to be relied on.
        VmHsavePa = 0xC001_0117,
        /// `VM_CR`: SVM control; bit 4 `SVMDIS` set means VMRUN is disabled
        /// (APM Vol 2 §15.11). Only safe to read once CPUID advertises SVM —
        /// an rdmsr of an unimplemented MSR `#GP`s.
        VmCr = 0xC001_0114,
        /// `RAPL_PWR_UNIT` (AMD PPR, `MSRC001_0299`): bits 12:8 are the energy
        /// status unit. Read-only. Only safe to read once CPUID `8000_0007h`
        /// EDX bit 14 advertises RAPL — an rdmsr of an absent MSR `#GP`s.
        RaplPwrUnit = 0xC001_0299,
        /// `PKG_ENERGY_STAT` (AMD PPR, `MSRC001_029B`): package energy, 32-bit
        /// wrapping count in `RaplPwrUnit` units. Read-only; same CPUID gate.
        PkgEnergyStat = 0xC001_029B,
        /// `CStateBaseAddr` (AMD PPR, `MSRC001_0073`): bits 15:0 are the first
        /// of the I/O ports a read of which enters a C-state
        /// (`akuma_port::CStateIo`). Read-only here. AMD family 17h+ on bare metal.
        CStateBaseAddr = 0xC001_0073,
        /// `CStateConfig` (AMD PPR, `MSRC001_0294`): which C-state each of the
        /// three I/O entry actions requests. Read-only here, reported raw.
        CStateConfig = 0xC001_0294,
        /// `CPPC_CAPABILITY_1` (AMD, `MSRC001_02B0`): the core's highest,
        /// nominal, lowest-nonlinear and lowest performance levels, 8 bits each
        /// (`akuma_cppc_amd64::Caps`). Read-only. Only safe to read where
        /// [`cppc_supported`] — an rdmsr of an absent MSR `#GP`s.
        CppcCaps1 = 0xC001_02B0,
        /// `CPPC_ENABLE` (`MSRC001_02B1`): bit 0 hands this core's clock and
        /// voltage to CPPC; it cannot be cleared again before a reset. Written
        /// only through [`enable_cppc`]; same CPUID gate for reads.
        CppcEnable = 0xC001_02B1,
        /// `CPPC_REQUEST` (`MSRC001_02B3`): EPP, desired, min and max
        /// performance, 8 bits each; bits 63:32 reserved. Written only through
        /// [`set_cppc_request`]; same CPUID gate for reads.
        CppcRequest = 0xC001_02B3,
        /// `IA32_MPERF` (`0xE7`): counts at the core's fixed reference (P0) rate
        /// while it is in C0. Only safe to read where [`eff_freq_supported`].
        Mperf = 0xE7,
        /// `IA32_APERF` (`0xE8`): counts at the core's actual clock while in C0;
        /// `ΔAPERF / ΔMPERF` is the effective clock over the reference rate.
        /// Only safe to read where [`eff_freq_supported`].
        Aperf = 0xE8,
    }

    /// A 64-bit address is canonical when bits 63:47 are all equal (48-bit
    /// virtual addresses).
    #[must_use]
    pub const fn is_canonical(va: u64) -> bool {
        // Bits 63:47 are 17 bits: all zero, or all one.
        matches!(va >> 47, 0 | 0x1_ffff)
    }

    /// A base address that is not canonical, and so would `#GP` the `wrmsr`.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub struct NonCanonical;

    /// One machine-check bank's error registers.
    #[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
    pub struct McaBank {
        /// `MCi_STATUS`: bit 63 set means the rest describes an error.
        pub status: u64,
        /// `MCi_ADDR`, or 0 when `status` says it holds nothing (`ADDRV`, bit 58).
        pub addr: u64,
        /// `MCi_MISC0`, or 0 when `status` says it holds nothing (`MISCV`, bit 59).
        pub misc: u64,
    }

    /// Banks this core has (`MCG_CAP` bits 7:0), at most 32. The caller has checked CPUID leaf 1
    /// `EDX` bit 14 (MCA); without it the registers do not exist and reading them is `#GP`.
    #[must_use]
    pub fn mca_banks() -> u32 {
        (read_raw(0x179) & 0xFF).min(32) as u32
    }

    /// Bank `bank` of this core, or `None` past [`mca_banks`]. Reads only; the CPU keeps the
    /// error, across a warm reset too, until software clears it. The same CPUID gate.
    #[must_use]
    pub fn mca_bank(bank: u32) -> Option<McaBank> {
        if bank >= mca_banks() {
            return None;
        }
        // `MC0_CTL` is 0x400, four registers a bank: control, status, address, misc. Scalable-MCA
        // parts keep these as aliases for banks 0-31 (AMD PPR, "MCA Legacy Registers").
        let base = 0x400 + bank * 4;
        let status = read_raw(base + 1);
        let addr = if status >> 58 & 1 == 1 { read_raw(base + 2) } else { 0 };
        let misc = if status >> 59 & 1 == 1 { read_raw(base + 3) } else { 0 };
        Some(McaBank { status, addr, misc })
    }

    /// Clear bank `bank`'s status, so an error already reported is not reported again. Does
    /// nothing past [`mca_banks`].
    pub fn mca_clear(bank: u32) {
        if bank < mca_banks() {
            #[cfg(all(target_os = "none", target_arch = "x86_64"))]
            // SAFETY: `MCi_STATUS` of a bank `MCG_CAP` says exists; writing 0 is its
            // architectural clear and touches no memory.
            unsafe {
                core::arch::asm!("wrmsr", in("ecx") 0x401 + bank * 4, in("eax") 0u32, in("edx") 0u32,
                                 options(nomem, nostack, preserves_flags));
            };
        }
    }

    /// Read `msr`.
    #[inline(always)]
    pub fn read(msr: Msr) -> u64 {
        read_raw(msr as u32)
    }

    /// The one `rdmsr`. Private: a register a caller may name is an [`Msr`] or a function here.
    #[inline(always)]
    fn read_raw(msr: u32) -> u64 {
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        {
            let (lo, hi): (u32, u32);
            // SAFETY: copies a register the caller knows exists on this part into
            // locals; no memory, no side effect.
            unsafe {
                core::arch::asm!("rdmsr", in("ecx") msr, out("eax") lo, out("edx") hi,
                                 options(nomem, nostack, preserves_flags));
            };
            (u64::from(hi) << 32) | u64::from(lo)
        }
        #[cfg(not(all(target_os = "none", target_arch = "x86_64")))]
        {
            let _ = msr;
            0
        }
    }

    /// Write `msr`.
    ///
    /// # Safety
    /// The register's own contract — see the module header for what each one
    /// re-points. `val` must be valid for `msr` (canonical for a base or the
    /// `LSTAR` target; reserved bits clear for `EFER`/`PAT`), or the instruction
    /// raises `#GP` in ring 0.
    #[inline(always)]
    pub unsafe fn write(msr: Msr, val: u64) {
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: the caller's obligation, above.
        unsafe {
            core::arch::asm!("wrmsr", in("ecx") msr as u32, in("eax") val as u32,
                             in("edx") (val >> 32) as u32,
                             options(nostack, preserves_flags));
        };
        #[cfg(not(all(target_os = "none", target_arch = "x86_64")))]
        let _ = (msr, val);
    }

    /// Load `%fs` base: the scheduler restores an incoming task's TLS pointer with
    /// it, and `arch_prctl(ARCH_SET_FS)` sets it.
    ///
    /// `Err` for a non-canonical `base`, **without writing**: the `wrmsr` would
    /// `#GP` in ring 0.
    pub fn set_fs_base(base: u64) -> Result<(), NonCanonical> {
        if !is_canonical(base) {
            return Err(NonCanonical);
        }
        // SAFETY: a canonical linear address for `%fs:` accesses; a bad (unmapped)
        // one only faults the program's own TLS reads, as on Linux.
        unsafe { write(Msr::FsBase, base) };
        Ok(())
    }

    /// Set the *program's* `%gs` base, which lives in `IA32_KERNEL_GS_BASE` while
    /// the kernel runs (what `swapgs` installs on the way back to ring 3). Never
    /// `IA32_GS_BASE`: in ring 0 that is the per-CPU block.
    ///
    /// `Err` for a non-canonical `base`, without writing.
    pub fn set_user_gs_base(base: u64) -> Result<(), NonCanonical> {
        if !is_canonical(base) {
            return Err(NonCanonical);
        }
        // SAFETY: the parked half of the `%gs` pair; the kernel never dereferences
        // it, so a canonical-but-unmapped value only faults the program's own
        // `%gs:` accesses.
        unsafe { write(Msr::KernelGsBase, base) };
        Ok(())
    }

    /// `IA32_APIC_BASE.EN` (bit 11): the xAPIC global-enable bit.
    pub const APIC_GLOBAL_ENABLE: u64 = 1 << 11;

    /// Set `IA32_APIC_BASE.EN` on this core and return the value now in the MSR.
    ///
    /// One bit is added; the base-address field and every other bit are written back as read, so the page the
    /// APIC answers on does not move. Hardware leaves a started core's APIC enabled; a hypervisor's model may not.
    /// The caller still maps the register page before touching it. That mapping, not this write, is what a stale
    /// or wrong base would break, and it has its own `unsafe` vouch (`MmioWindow::new`).
    pub fn enable_apic_global() -> u64 {
        let v = read(Msr::ApicBase) | APIC_GLOBAL_ENABLE;
        // SAFETY: one architectural bit set, the address field as found.
        unsafe { write(Msr::ApicBase, v) };
        v
    }

    /// Rewrite one PAT entry to write-combining: entry `index` (0..8) becomes
    /// `WC` (`0x01`), the other seven stay exactly as firmware left them.
    ///
    /// The PAT is per-core, so a caller that wants WC anywhere runs this on the
    /// BSP at init and on every AP that joins (the framebuffer path's
    /// `WC_ON` handshake). The obligation, a liveness fact the caller states, is
    /// that **no live mapping on this core selects `index`**, or its memory type
    /// changes underneath it; the
    /// framebuffer's index is chosen precisely because nothing else selects it.
    /// Mappings created *after* this with that index get WC by construction.
    pub fn set_pat_entry_wc(index: u32) {
        assert!(index < 8, "PAT has eight entries");
        let shift = index * 8;
        let pat = (read(Msr::Pat) & !(0xFF << shift)) | (0x01 << shift);
        // SAFETY: one PAT byte rewritten to a valid encoding (WC) and the
        // other seven preserved; a translation only changes type if a live
        // mapping selects `index`, which the caller owes not to be true.
        unsafe { write(Msr::Pat, pat) };
    }

    /// This CPU has no CPPC (CPUID `8000_0008h` EBX bit 27 clear), so the
    /// write was not attempted: the MSRs would `#GP`.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub struct NoCppc;

    /// CPUID `6` ECX bit 0 (EffFreq / `HW_FEEDBACK` on AMD; "hardware
    /// coordination feedback" on Intel): `APERF` and `MPERF` exist. `false` off
    /// x86_64 bare metal.
    #[must_use]
    pub fn eff_freq_supported() -> bool {
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        {
            core::arch::x86_64::__cpuid(0).eax >= 6 && core::arch::x86_64::__cpuid(6).ecx & 1 != 0
        }
        #[cfg(not(all(target_os = "none", target_arch = "x86_64")))]
        false
    }

    /// CPUID `8000_0008h` EBX bit 27: AMD's CPPC MSRs exist. `false` off x86_64
    /// bare metal and on CPUs whose extended leaves stop short of `8000_0008h`.
    #[must_use]
    pub fn cppc_supported() -> bool {
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        {
            core::arch::x86_64::__cpuid(0x8000_0000).eax >= 0x8000_0008
                && core::arch::x86_64::__cpuid(0x8000_0008).ebx & (1 << 27) != 0
        }
        #[cfg(not(all(target_os = "none", target_arch = "x86_64")))]
        false
    }

    /// Hand this core's clock and voltage to CPPC (`CPPC_ENABLE` bit 0).
    ///
    /// One way: the bit stays set until a reset. Per logical CPU, so each core
    /// runs it for itself. `Err` without writing where [`cppc_supported`] is false.
    pub fn enable_cppc() -> Result<(), NoCppc> {
        if !cppc_supported() {
            return Err(NoCppc);
        }
        // SAFETY: the MSR exists (CPUID gate above) and bit 0 is its only
        // defined bit. What it changes is performance policy (which P-state
        // the core picks), not any address the kernel dereferences.
        unsafe { write(Msr::CppcEnable, 1) };
        Ok(())
    }

    /// Write this core's `CPPC_REQUEST`. The argument is the defined low 32
    /// bits (EPP, desired, min, max), so the reserved upper half cannot be set.
    /// `Err` without writing where [`cppc_supported`] is false.
    pub fn set_cppc_request(req: u32) -> Result<(), NoCppc> {
        if !cppc_supported() {
            return Err(NoCppc);
        }
        // SAFETY: the MSR exists (CPUID gate above) and every value of the
        // four 8-bit fields is valid (the hardware clamps the window to its
        // capabilities); reserved bits are zero by the type. Performance
        // policy only, as for `enable_cppc`.
        unsafe { write(Msr::CppcRequest, u64::from(req)) };
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn cppc_writes_are_refused_without_the_cpuid_bit() {
            // The host stub reports no CPPC, so both are refused before any write.
            assert!(!cppc_supported());
            assert_eq!(enable_cppc(), Err(NoCppc));
            assert_eq!(set_cppc_request(0x8000_1ac4), Err(NoCppc));
            assert_eq!(Msr::CppcCaps1 as u32, 0xC001_02B0);
            assert_eq!(Msr::CppcRequest as u32, 0xC001_02B3);
        }

        #[test]
        fn canonical_is_sign_extension_of_bit_47() {
            assert!(is_canonical(0));
            assert!(is_canonical(0x0000_7fff_ffff_ffff));
            assert!(is_canonical(0xffff_8000_0000_0000));
            assert!(is_canonical(u64::MAX));
            assert!(!is_canonical(0x0000_8000_0000_0000));
            assert!(!is_canonical(0x8000_0000_0000_0000));
            assert!(!is_canonical(0xdead_0000_0000_0000));
            assert!(!is_canonical(0xffff_7fff_ffff_ffff));
        }

        #[test]
        fn a_non_canonical_base_is_refused_before_the_write() {
            assert_eq!(set_fs_base(0x8000_0000_0000_0000), Err(NonCanonical));
            assert_eq!(set_user_gs_base(0x0001_0000_0000_0000), Err(NonCanonical));
            assert_eq!(set_fs_base(0x7f00_0000), Ok(()));
            assert_eq!(set_user_gs_base(0), Ok(()));
        }

        #[test]
        fn msr_numbers_are_the_architectural_ones() {
            assert_eq!(Msr::Efer as u32, 0xC000_0080);
            assert_eq!(Msr::FsBase as u32, 0xC000_0100);
            assert_eq!(Msr::KernelGsBase as u32, 0xC000_0102);
            assert_eq!(Msr::Pat as u32, 0x277);
        }
    }
}

/// The x86_64 time-stamp counter.
///
/// `rdtsc` reads a counter into `edx:eax`: no memory, no side effect, so it is
/// safe to execute. It is **not** ordered against the work it measures — the CPU
/// may execute it before earlier instructions finish or after later ones start —
/// which is the x86 form of the trap `sysreg::cntvct_el0_ordered` documents for
/// AArch64. Every caller in the tree wants a coarse cycle count (a spin deadline,
/// a per-fault cost sum), where that skew is noise; a caller timing a handful of
/// instructions needs `lfence; rdtsc` and must say so itself.
///
/// Off x86_64 bare metal this returns 0, like the rest of the crate's host stubs.
pub mod tsc {
    /// The time-stamp counter, unordered.
    #[inline(always)]
    pub fn rdtsc() -> u64 {
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        {
            // SAFETY: unprivileged (`CR4.TSD` is clear), reads no memory.
            unsafe { core::arch::x86_64::_rdtsc() }
        }
        #[cfg(not(all(target_os = "none", target_arch = "x86_64")))]
        0
    }
}

/// x86_64 hardware randomness: `RDRAND`.
///
/// One 64-bit word from the hardware RNG, retrying transient failures ten
/// times (Intel's RDRAND usage note: a single attempt may legitimately fail
/// under entropy exhaustion; ten clears it in practice), `None` when the
/// hardware stays out of entropy after those retries. The instruction reads
/// no memory and writes one register plus `CF`.
///
/// **The CPUID gate is the caller's**, on purpose: `rdrand` without
/// `CPUID.01H:ECX` bit 30 is `#UD`, so the caller must have checked — but the
/// two callers in the tree each pair that check with a *different* stated-weak
/// fallback policy for a machine without the feature, and the pair (gate +
/// fallback) is the caller's decision, not the instruction's. A caller that
/// gates can never fault; the `Option` here carries only the
/// out-of-entropy-after-retries case.
///
/// Off x86_64 bare metal this returns `None`, like the rest of the crate's
/// host stubs.
pub mod rng {
    /// One word from `RDRAND`, ten transient-failure retries, `None` if the
    /// hardware stays out of entropy.
    pub fn rdrand() -> Option<u64> {
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        {
            for _ in 0..10 {
                let mut value: u64 = 0;
                let mut ok: u8 = 0;
                // SAFETY: `rdrand` writes a general register and sets `CF`;
                // it reads no memory and faults only on a CPU without the
                // feature, which the caller's CPUID gate excludes.
                // `preserves_flags` is omitted on purpose: `CF` is a flag
                // this instruction writes.
                unsafe {
                    core::arch::asm!(
                        "rdrand {v}", "setc {ok}",
                        v = out(reg) value, ok = out(reg_byte) ok,
                        options(nomem, nostack),
                    );
                }
                if ok != 0 {
                    return Some(value);
                }
            }
            None
        }
        #[cfg(not(all(target_os = "none", target_arch = "x86_64")))]
        None
    }

    /// Whether this AArch64 core implements `RNDR` (`FEAT_RNG`, ARMv8.5):
    /// `ID_AA64ISAR0_EL1.RNDR`, bits 63:60, non-zero. `false` everywhere else.
    #[must_use]
    pub fn has_rndr() -> bool {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        {
            let isar0: u64;
            // SAFETY: a read of a read-only identification register: no memory
            // access, no side effect, readable at EL1 on every ARMv8 core.
            unsafe {
                core::arch::asm!(
                    "mrs {}, id_aa64isar0_el1",
                    out(reg) isar0,
                    options(nomem, nostack, preserves_flags),
                );
            }
            isar0 >> 60 != 0
        }
        #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
        false
    }

    /// One word from `RNDR`, or `None` without the feature or out of entropy.
    ///
    /// Ten retries. The AArch64 counterpart of [`rdrand`], and the only
    /// entropy source on a machine with no virtio-rng (an EC2 Graviton).
    #[must_use]
    pub fn rndr() -> Option<u64> {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        {
            if !has_rndr() {
                return None;
            }
            for _ in 0..10 {
                let value: u64;
                let ok: u64;
                // SAFETY: `RNDR` (`s3_3_c2_c4_0`) writes a general register and
                // NZCV (`Z` set means failure); it reads no memory and is
                // undefined only on a core without `FEAT_RNG`, which the check
                // above excludes. `preserves_flags` is omitted on purpose.
                unsafe {
                    core::arch::asm!(
                        "mrs {v}, s3_3_c2_c4_0", "cset {ok}, ne",
                        v = out(reg) value, ok = out(reg) ok,
                        options(nomem, nostack),
                    );
                }
                if ok != 0 {
                    return Some(value);
                }
            }
            None
        }
        #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
        None
    }
}

/// x86_64 `RFLAGS.AC` housekeeping for SMAP: `clac`, the half that is safe.
///
/// `clac` clears the alignment-check / access-control flag, which can only make
/// the CPU's checks of ring-0 accesses to user pages *stricter*; it cannot make
/// an access succeed that would otherwise have faulted. `stac`, which can, is
/// deliberately absent - it lives inside the user-copy loop's fixup region in
/// `akuma-user-access`, where a fault between it and its `clac` cannot leak `AC`.
///
/// The caller owes one thing: only run it on a CPU with SMAP, where the
/// instruction exists (on others it is `#UD`). That is a liveness obligation, not
/// a soundness one, which is why this is a safe function.
///
/// Off x86_64 bare metal this does nothing.
pub mod smap {
    /// `clac`: clear `RFLAGS.AC`.
    #[inline(always)]
    pub fn clac() {
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: clears `RFLAGS.AC`; nothing else. Touches no memory, and only
        // tightens the SMAP check. `preserves_flags` is omitted on purpose: `AC`
        // is a flag this instruction changes.
        unsafe {
            core::arch::asm!("clac", options(nomem, nostack));
        }
    }
}

/// x86_64 debug-status register, the part that is safe to touch.
///
/// `DR6` records why the last `#DB` fired and the hardware **never clears it**, so
/// the `#DB` handler reads it and clears it or the next trap is misattributed.
/// Reading is a register copy; writing zero clears sticky condition bits and has
/// no other effect. What is deliberately absent is `DR0`-`DR3`/`DR7`: writing
/// those arms hardware breakpoints, which re-points where the CPU traps, and
/// nothing in this kernel arms them.
///
/// Off x86_64 bare metal `dr6` returns 0 and `clear_dr6` does nothing.
pub mod debugreg {
    /// `DR6`: `B0`-`B3`, `BD`, `BS` (single-step), `BT`.
    #[inline(always)]
    pub fn dr6() -> u64 {
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        {
            let v: u64;
            // SAFETY: a register copied into a local; no memory, no side effect.
            unsafe {
                core::arch::asm!("mov {}, dr6", out(reg) v, options(nomem, nostack, preserves_flags));
            };
            v
        }
        #[cfg(not(all(target_os = "none", target_arch = "x86_64")))]
        0
    }

    /// Write `0` to `DR6`: clear the sticky status bits.
    #[inline(always)]
    pub fn clear_dr6() {
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: `DR6` is a status register; zeroing it clears condition bits and
        // arms nothing (that is `DR7`).
        unsafe {
            core::arch::asm!("mov dr6, {}", in(reg) 0u64, options(nomem, nostack, preserves_flags));
        };
    }
}

/// Barriers.
///
/// Ordering instructions. They constrain when *this* core's accesses become
/// visible; they never dereference anything.
///
/// # x86_64 mapping, and where it is lossy
///
/// | | AArch64 | x86_64 | exact? |
/// |---|---|---|---|
/// | [`dsb_ish`] | `dsb ish` | `mfence` | yes, and stronger than needed |
/// | [`dsb_ishst`] | `dsb ishst` | `sfence` | yes |
/// | [`dsb_sy`] | `dsb sy` | `mfence` | yes |
/// | [`isb`] | `isb` | `lfence` | **no — see below** |
///
/// The data barriers are the easy half. x86-TSO reorders only store→load, so
/// `mfence` is at least as strong as `dsb ish` in every case the kernel uses it,
/// and the shareability domain has no x86 counterpart because x86 cache
/// coherence is not optional.
///
/// **`isb` → `lfence` is an approximation and the one to distrust.** `isb`
/// flushes the pipeline and guarantees that context-changing operations before
/// it are visible to every instruction after it. `lfence` is a dispatch barrier,
/// not an architecturally serialising instruction — only `cpuid`, `iret` and
/// writes to control registers are. In practice the gap rarely bites, because
/// the x86 operations this kernel would put an `isb` after (`mov %cr3`,
/// `wrmsr`) are *themselves* serialising, so the barrier is redundant rather
/// than insufficient. It is chosen over `cpuid` because `cpuid` clobbers four
/// registers on what is meant to be a single-instruction wrapper. **If a
/// self-modifying-code or CR-write path ever depends on this, promote it to
/// `cpuid` at that call site rather than widening this one.**
pub mod barrier {
    /// `dsb ish` — full data synchronisation barrier, inner-shareable.
    #[inline(always)]
    pub fn dsb_ish() {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: a barrier orders accesses; it touches no memory itself.
        unsafe {
            core::arch::asm!("dsb ish", options(nostack, preserves_flags));
        };
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: a fence orders accesses; it touches no memory itself.
        unsafe {
            core::arch::asm!("mfence", options(nostack, preserves_flags));
        };
    }

    /// `dsb ishst` — store-only data synchronisation barrier, inner-shareable.
    #[inline(always)]
    pub fn dsb_ishst() {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: as `dsb_ish`.
        unsafe {
            core::arch::asm!("dsb ishst", options(nostack, preserves_flags));
        };
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: as the full fence, store-ordering only.
        unsafe {
            core::arch::asm!("sfence", options(nostack, preserves_flags));
        };
    }

    /// `dsb sy` — full system data synchronisation barrier.
    #[inline(always)]
    pub fn dsb_sy() {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: as `dsb_ish`.
        unsafe {
            core::arch::asm!("dsb sy", options(nostack, preserves_flags));
        };
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: as the inner-shareable fence; x86 fences have no shareability domain.
        unsafe {
            core::arch::asm!("mfence", options(nostack, preserves_flags));
        };
    }

    /// `isb` — instruction synchronisation barrier: flush the pipeline so
    /// context-changing operations before it are seen by instructions after it.
    #[inline(always)]
    pub fn isb() {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: flushing the pipeline cannot violate memory safety. Note this
        // makes a *prior* unsafe change (a TTBR write) take effect — the
        // obligation belongs to that write, which is not in this crate.
        unsafe {
            core::arch::asm!("isb", options(nostack, preserves_flags));
        };
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: a speculation/dispatch barrier; it touches no memory.
        unsafe {
            core::arch::asm!("lfence", options(nostack, preserves_flags));
        };
    }
}

/// Cache maintenance.
///
/// Every one of these takes a virtual address, and none of them dereferences it:
/// a `dc`/`ic` on an unmapped or garbage address faults or is ignored per the
/// architecture, it does not read or write through the pointer. That is what
/// makes an arbitrary `usize` a safe argument.
///
/// # x86_64: the no-op is the *correct* implementation, not a stub
///
/// This module is the one place where x86_64 falling through to the shared
/// non-AArch64 arm is right on the merits rather than merely tolerated, and it
/// is worth stating so nobody "fixes" it later.
///
/// x86 caches are coherent by architecture. Data caches are kept coherent by the
/// hardware, and the instruction cache snoops stores, so making written bytes
/// fetchable requires no explicit maintenance — only a serialising instruction
/// on the fetching core, which is [`super::barrier::isb`]'s job and not this
/// module's. `clflush`/`clwb` exist but are for persistent memory and
/// non-coherent DMA, neither of which is what these five functions are called
/// for. So `dc_cvau`, `dc_cvac`, `ic_ivau` and `ic_iallu` doing nothing on x86 is
/// the architecture, not a gap.
///
/// [`line_size`] is the exception worth watching: it returns the shared fallback
/// of 64, which is correct on every x86-64 part shipped so far but is a constant
/// rather than a `CPUID` leaf 1 read. If a caller ever uses it for anything more
/// load-bearing than loop striding, read `CPUID` properly.
pub mod cache {
    /// `dc cvau` — clean one data cache line to the point of unification.
    #[inline(always)]
    pub fn dc_cvau(va: usize) {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: cache maintenance by VA does not access the line's contents.
        unsafe {
            core::arch::asm!("dc cvau, {}", in(reg) va, options(nostack, preserves_flags));
        };
        #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
        let _ = va;
    }

    /// `dc cvac` — clean one data cache line to the point of coherency.
    #[inline(always)]
    pub fn dc_cvac(va: usize) {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: as `dc_cvau`.
        unsafe {
            core::arch::asm!("dc cvac, {}", in(reg) va, options(nostack, preserves_flags));
        };
        #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
        let _ = va;
    }

    /// `clflush` — write back and invalidate the data cache line holding `va`
    /// (amd64; the clean+invalidate counterpart of [`dc_cvac`]). For DMA to a
    /// device that does not snoop. Off amd64 bare metal, a no-op.
    #[inline(always)]
    pub fn clflush(va: usize) {
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: as `dc_cvau` - cache maintenance by address writes back what the
        // line already holds and changes no value the program can observe.
        unsafe {
            core::arch::asm!("clflush [{}]", in(reg) va, options(nostack, preserves_flags));
        };
        #[cfg(not(all(target_os = "none", target_arch = "x86_64")))]
        let _ = va;
    }

    /// `ic ivau` — invalidate one instruction cache line by VA.
    #[inline(always)]
    pub fn ic_ivau(va: usize) {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: as `dc_cvau`.
        unsafe {
            core::arch::asm!("ic ivau, {}", in(reg) va, options(nostack, preserves_flags));
        };
        #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
        let _ = va;
    }

    /// `ic iallu` — invalidate the entire instruction cache to PoU.
    #[inline(always)]
    pub fn ic_iallu() {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: discarding cached instructions is always safe; the next fetch
        // re-reads memory.
        unsafe {
            core::arch::asm!("ic iallu", options(nostack, preserves_flags));
        };
    }

    /// Cache line size in bytes, from `CTR_EL0`.
    #[inline(always)]
    pub fn line_size() -> usize {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        {
            let ctr: u64;
            // SAFETY: `CTR_EL0` is a read-only ID register.
            unsafe {
                core::arch::asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack));
            };
            // DminLine (bits 19:16) is log2 of words; a word is 4 bytes.
            4 << ((ctr >> 16) & 0xf)
        }
        #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
        64
    }
}

/// TLB maintenance.
///
/// Invalidating a translation only forces a re-walk of the page tables. It can
/// never make an access succeed that would otherwise fault, so no argument is
/// unsafe.
pub mod tlb {
    /// `tlbi vmalle1` — invalidate all stage-1 entries for EL1.
    #[inline(always)]
    pub fn vmalle1() {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: invalidation forces a re-walk; it cannot grant access.
        unsafe {
            core::arch::asm!("tlbi vmalle1", options(nostack, preserves_flags));
        };
    }

    /// `tlbi vmalle1is` — the same, broadcast to the inner-shareable domain.
    #[inline(always)]
    pub fn vmalle1is() {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: as `vmalle1`.
        unsafe {
            core::arch::asm!("tlbi vmalle1is", options(nostack, preserves_flags));
        };
    }

    /// `tlbi vaae1` — invalidate one VA, all ASIDs, EL1.
    ///
    /// Takes the architectural operand (VA >> 12), not a byte address.
    #[inline(always)]
    pub fn vaae1(va_page: u64) {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: as `vmalle1`.
        unsafe {
            core::arch::asm!("tlbi vaae1, {}", in(reg) va_page, options(nostack, preserves_flags));
        };
        #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
        let _ = va_page;
    }

    /// `tlbi vaae1is` — the same, broadcast to the inner-shareable domain.
    #[inline(always)]
    pub fn vaae1is(va_page: u64) {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: as `vmalle1`.
        unsafe {
            core::arch::asm!("tlbi vaae1is, {}", in(reg) va_page, options(nostack, preserves_flags));
        };
        #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
        let _ = va_page;
    }

    /// `tlbi aside1is` — invalidate every entry for one ASID, inner-shareable.
    #[inline(always)]
    pub fn aside1is(asid: u16) {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: as `vmalle1`.
        unsafe {
            core::arch::asm!(
                "tlbi aside1is, {}",
                in(reg) (u64::from(asid) << 48),
                options(nostack, preserves_flags)
            );
        };
        #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
        let _ = asid;
    }

    /// `tlbi aside1` — invalidate every entry for one ASID, this core only.
    ///
    /// The core-local twin of [`aside1is`]: the non-`smp-shared` builds use it
    /// because no peer core is running the address space being invalidated.
    #[inline(always)]
    pub fn aside1(asid: u16) {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: as `vmalle1`.
        unsafe {
            core::arch::asm!(
                "tlbi aside1, {}",
                in(reg) (u64::from(asid) << 48),
                options(nostack, preserves_flags)
            );
        };
        #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
        let _ = asid;
    }

    /// `invlpg` — invalidate the TLB entry for one page, this core only.
    ///
    /// The x86 counterpart of `vaae1`/`vaae1is` above, and the concrete gap
    /// `docs/archive/REDUCING_PLATFORM_DEPENDENCY.md` §3 named: x86 has no
    /// broadcast invalidation instruction at all. A multi-core x86 kernel needs
    /// an IPI-based shootdown to reach peer cores, and on amd64 that now
    /// exists — `akuma_mmu::flush_tlb_*`'s `AllCores` arms send it through the
    /// hooks `set_shootdown_hooks` registers, with the acknowledgement wait in
    /// `TlbFlush::drop`. This wrapper stays core-local only, exactly like
    /// `aside1`: callers that need peers must go through the flush API, which
    /// is what makes the target sayable at the call site.
    #[inline(always)]
    pub fn invlpg(va: usize) {
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: invalidation forces a re-walk; it cannot grant access, and it
        // does not dereference `va` itself.
        unsafe {
            core::arch::asm!("invlpg [{}]", in(reg) va, options(nostack, preserves_flags));
        };
        #[cfg(not(all(target_os = "none", target_arch = "x86_64")))]
        let _ = va;
    }
}

/// Core parking and event signalling.
///
/// # x86_64 mapping, and a pair that must move together
///
/// | | AArch64 | x86_64 |
/// |---|---|---|
/// | [`wfi`] | `wfi` | `hlt` |
/// | [`wfe`] | `wfe` | `pause` |
/// | [`sev`] | `sev` | `nop` |
/// | [`nop`] | `nop` | `pause` |
///
/// `wfi`/`hlt` is exact: both stop the core until an interrupt.
///
/// **`wfe`/`sev` is not, and the two entries are only correct together.** On
/// AArch64 `wfe` sleeps until some core executes `sev`; x86 has neither, so
/// `wfe` becomes `pause` — a spin hint that does not sleep — and `sev` therefore
/// becomes `nop`, because with nothing asleep there is nothing to wake. The pair
/// is *semantically* a busy-wait where AArch64 gets a real sleep: correct, and
/// more power-hungry. Changing one without the other breaks it. If `wfe` is ever
/// given a real x86 sleep (`monitor`/`mwait`), `sev` must become the
/// corresponding write to the monitored line in the same change.
pub mod park {
    /// `wfi` — wait for interrupt. Returns when one is taken (or spuriously).
    ///
    /// **The x86 arm returns with interrupts masked.** Callers running enabled
    /// must save/restore around it; every kernel caller on this target runs
    /// masked already, and the trailing `cli` is what keeps the post-state
    /// honest rather than leaving `IF` set as a side effect of parking.
    ///
    /// The x86 body is **`sti; hlt; cli`, not bare `hlt`**, and that is a
    /// semantics repair, not a style choice: AArch64 `wfi` wakes on a pending
    /// interrupt *even when `DAIF.I` masks it*; `hlt` with `IF=0` sleeps until
    /// an NMI and nothing else. Kernel code on this target runs with `IF`
    /// clear (`crates/akuma-kernel-amd64/src/sched.rs`: the idle loop is "the only place the
    /// scheduler re-enables it"), so a bare `hlt` there is a permanent sleep —
    /// measured as the `cowstale` probe never returning after
    /// `blocking_relax_net` → `idle_halt` went live with `kernel_bkl_smp`
    /// (2026-09-08). `sti` takes effect after the *following* instruction, so
    /// the three-instruction sequence is atomic with respect to the tick: an
    /// interrupt arriving between `sti` and `hlt` is taken, never slept past.
    #[inline(always)]
    pub fn wfi() {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: a hint that stops fetching until an interrupt. Whether it is
        // *wise* to park here is a scheduling question, not a safety one.
        unsafe {
            core::arch::asm!("wfi", options(nostack, preserves_flags));
        };
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: halts until an interrupt; `cli` afterwards restores the
        // masked state kernel code runs under. Whether it is *wise* to park
        // here is a scheduling question, not a safety one.
        unsafe {
            core::arch::asm!("sti", "hlt", "cli", options(nostack));
        };
    }

    /// `sti; mwait; cli` — the idle bracket of [`wfi`] using `MWAIT` instead of
    /// `HLT`, with the lightest hint (`EAX=0`) and no extension flags (`ECX=0`).
    ///
    /// Both registers are zeroed on purpose: a garbage hint is a
    /// firmware-defined C-state, not an idle. **No `MONITOR` is armed, and on
    /// AMD Zen 5 that makes `mwait` return at once**: measured on the yoga7
    /// (2026-12-18, `docs/archive/POWER_EXPERIMENT_YOGA7.md`), an idle loop on
    /// it spun at 15 % halted and drew 30 W of package power. It is not an
    /// idle until a monitor is armed first. **Callers must have
    /// checked `CPUID.01H:ECX.MONITOR` first**; `mwait` is `#UD` without it.
    /// That precondition is the caller's, and a violation is a fault, not a
    /// memory-safety problem.
    ///
    /// On AArch64 this is [`wfi`]: the closest thing the architecture has.
    #[inline(always)]
    pub fn wfi_mwait() {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        wfi();
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: as `wfi`; EAX/ECX are the zero hint and flags.
        unsafe {
            core::arch::asm!(
                "sti", "mwait", "cli",
                in("eax") 0u32, in("ecx") 0u32,
                options(nomem, nostack)
            );
        };
    }

    /// Sleep until `flag` stops reading `armed`, or an interrupt: `MONITOR` on the flag's line,
    /// a recheck, then `sti; mwait; cli` with the lightest hint.
    ///
    /// The point is a wake that needs no IPI: a peer that writes `flag` (a store or a CAS to the
    /// line) ends the wait by itself. The recheck after `MONITOR` closes the race with a write that
    /// landed before the monitor was armed: such a write is seen and the wait is skipped, and a
    /// write after it triggers the armed monitor, so `mwait` returns at once. Any other write to
    /// the same cache line, an interrupt (taken in the `sti` window), or the CPU's own choice
    /// also ends it, so callers loop on their own condition.
    ///
    /// **Callers must have checked `CPUID.01H:ECX.MONITOR`**; both instructions are `#UD`
    /// without it (a fault, not a memory-safety problem). On AArch64 this is [`wfi`].
    #[inline(always)]
    pub fn wait_while(flag: &core::sync::atomic::AtomicBool, armed: bool) {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        {
            if flag.load(core::sync::atomic::Ordering::SeqCst) == armed {
                wfi();
            }
        }
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        {
            // SAFETY: `MONITOR` only arms address-range monitoring on the line holding `flag`, a
            // live reference; it reads nothing and writes nothing. EAX is that address, ECX/EDX the
            // zero extensions and hints.
            unsafe {
                core::arch::asm!(
                    "monitor",
                    in("rax") flag.as_ptr(), in("ecx") 0u32, in("edx") 0u32,
                    options(nostack, preserves_flags)
                );
            }
            if flag.load(core::sync::atomic::Ordering::SeqCst) == armed {
                // SAFETY: as `wfi_mwait`; the monitor above is armed, so this is an idle that a
                // write to `flag` or an interrupt ends.
                unsafe {
                    core::arch::asm!(
                        "sti", "mwait", "cli",
                        in("eax") 0u32, in("ecx") 0u32,
                        options(nostack)
                    );
                }
            }
        }
        #[cfg(not(target_os = "none"))]
        let _ = (flag, armed);
    }

    /// `sti; nop; cli` — open the interrupt window for exactly one instruction.
    ///
    /// `sti` takes effect after the *following* instruction, so a pending
    /// interrupt is taken at the `nop` boundary and no later. Used by the spin
    /// path that must let a tick land without committing to a halt. On AArch64
    /// there is no one-instruction window; this unmasks and re-masks IRQs
    /// around a `nop`.
    #[inline(always)]
    pub fn irq_window() {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        {
            super::daif::unmask_irq();
            nop();
            super::daif::mask_irq();
        }
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: interrupts are on for exactly one instruction, then off again;
        // `cli` restores the masked state kernel code runs under.
        unsafe {
            core::arch::asm!("sti", "nop", "cli", options(nomem, nostack));
        };
    }

    /// `wfe` — wait for event.
    #[inline(always)]
    pub fn wfe() {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: as `wfi`.
        unsafe {
            core::arch::asm!("wfe", options(nostack, preserves_flags));
        };
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: a spin-loop hint; it is architecturally a nop.
        unsafe {
            core::arch::asm!("pause", options(nostack, preserves_flags));
        };
    }

    /// `sev` — signal event to all cores.
    #[inline(always)]
    pub fn sev() {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: sets a per-core event flag; touches no memory.
        unsafe {
            core::arch::asm!("sev", options(nostack, preserves_flags));
        };
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: a nop. x86 has no event-signal instruction; see the note on `sev`.
        unsafe {
            core::arch::asm!("nop", options(nostack, preserves_flags));
        };
    }

    /// `nop` — one architecturally-defined no-op, for spin backoff.
    #[inline(always)]
    pub fn nop() {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: it is a nop.
        unsafe {
            core::arch::asm!("nop", options(nomem, nostack, preserves_flags));
        };
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: a spin-loop hint, architecturally a nop.
        unsafe {
            core::arch::asm!("pause", options(nomem, nostack, preserves_flags));
        };
    }

    /// Halt this core forever, interrupts masked: the `-> !` end state for a
    /// kernel with nothing left to do (init failed, nothing to run) or
    /// nothing left to try (the panic path). Never returns.
    ///
    /// `cli; hlt` **per iteration**, not once: `hlt` still wakes on an NMI, and
    /// an NMI handler returning into this core must land in another `hlt`,
    /// not in a spin that burns the core the halt was saving. On AArch64 the
    /// same shape is mask + `wfi` — `wfi` wakes on a *pending* (masked)
    /// interrupt, so the loop re-masks and re-waits. Off bare metal this is
    /// an endless `spin_loop`, the honest host stub for a function that
    /// cannot return and has nothing to halt.
    pub fn halt() -> ! {
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        loop {
            // SAFETY: `cli; hlt` at ring 0, never to return; masking
            // interrupts permanently is the intent, not a leaked side effect.
            unsafe {
                core::arch::asm!("cli; hlt", options(nomem, nostack, preserves_flags));
            }
        }
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        loop {
            super::daif::mask_irq();
            wfi();
        }
        #[cfg(not(any(
            all(target_os = "none", target_arch = "aarch64"),
            all(target_os = "none", target_arch = "x86_64")
        )))]
        loop {
            core::hint::spin_loop();
        }
    }
}

/// x86_64 per-CPU identity, read through `%gs`.
///
/// The counterpart of [`sysreg`]'s read-only `MPIDR_EL1`: the AArch64 core
/// identity is a register read, the x86 one is a segment-relative load, and
/// both answer "which core am I" without dereferencing anything the caller
/// would have to vouch for.
///
/// # The contract, and who enforces it
///
/// The `%gs` base is `crates/akuma-kernel-amd64/src/smp.rs`'s `PERCPU[idx]`, installed by that
/// file's `install_percpu` **before any code that can reach these functions
/// runs on that core** — the same precondition `this_cpu()` there documents.
/// Before it, the base is 0 and a `gs:`-relative load faults; the one early
/// path (`ap_entry64` → `activate_unpublished`) already takes the core as an
/// argument precisely so it never has to ask.
///
/// The offsets are that file's fields — `index` at 24, `current_task` at 32 —
/// and that file's `OFFSETS_PINNED` compile-time assert is what keeps the two
/// sides honest. This crate reads fixed offsets it cannot see asserted; the
/// writer's assert is the enforcement, and moving a field there without
/// moving the offset here fails on the metal, not in review.
pub mod percpu {
    /// This core's index into the per-CPU table — `gs:[24]`, the `index` field.
    /// 0 is the BSP. Valid only after `install_percpu` (see the module header).
    #[inline(always)]
    #[must_use]
    pub fn core_id() -> u32 {
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        {
            let v: u32;
            // SAFETY: a scalar load at a fixed offset from %gs. The segment
            // base is the installed per-CPU block per the module header; the
            // load dereferences nothing else.
            unsafe {
                core::arch::asm!("mov {0:e}, dword ptr gs:[24]", out(reg) v, options(nomem, nostack, preserves_flags));
            };
            v
        }
        #[cfg(not(all(target_os = "none", target_arch = "x86_64")))]
        0
    }

    /// The task slot running on this core — `gs:[32]`, the `current_task`
    /// field.
    ///
    /// This is amd64's per-thread identity: the sched/threading slot
    /// namespace, one writer (the context switch) per core. Valid only after
    /// `install_percpu` (see the module header).
    #[inline(always)]
    #[must_use]
    pub fn current_task() -> u64 {
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        {
            let v: u64;
            // SAFETY: as `core_id`, one word wide.
            unsafe {
                core::arch::asm!("mov {0}, qword ptr gs:[32]", out(reg) v, options(nomem, nostack, preserves_flags));
            };
            v
        }
        #[cfg(not(all(target_os = "none", target_arch = "x86_64")))]
        0
    }
}

/// Reads of the two special-purpose general registers.
///
/// Not `mrs` — `mov {}, sp` and `mov {}, x30` — but the same argument: copying a
/// register into a local reads nothing through it, so an arbitrary value coming
/// back is not a safety problem. Both are diagnostic here: every caller in the
/// tree prints the value or range-checks it.
///
/// **Writing** either is deliberately absent, and is the sharpest case of the
/// asymmetry the crate header describes: `mov sp, x` retargets every subsequent
/// stack access, and `mov x30, x` retargets the next `ret`.
pub mod reg {
    /// The current stack pointer (`SP_EL1` at EL1).
    #[inline(always)]
    pub fn sp() -> usize {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        {
            let v: usize;
            // SAFETY: copies SP into a local; no access is made through it.
            unsafe {
                core::arch::asm!("mov {}, sp", out(reg) v, options(nomem, nostack));
            };
            v
        }
        #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
        0
    }

    /// The link register, `x30` — the caller's return address.
    #[inline(always)]
    pub fn lr() -> u64 {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        {
            let v: u64;
            // SAFETY: as `sp`.
            unsafe {
                core::arch::asm!("mov {}, x30", out(reg) v, options(nomem, nostack));
            };
            v
        }
        #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
        0
    }
}

/// The `DAIF` interrupt mask.
///
/// # Why masking is in this crate and not a caller's `unsafe`
///
/// Taking an interrupt is a control-flow change, so this looks like it belongs
/// in the header's exclusion list. It does not, for a reason worth stating:
/// `unsafe` cannot express the invariant these instructions can break.
///
/// The danger of `unmask_irq` is unmasking *inside* a critical section that
/// assumed IRQs were off — and that is a lock-discipline property of the
/// surrounding code, not of the instruction. No `unsafe` block at the call site
/// could discharge it, because the block cannot see the section it sits in.
/// What does enforce it is `akuma_primitives::irq::IrqGuard`: a scope whose
/// `Drop` restores the saved `DAIF`. That crate has presented all six of these
/// as **safe functions** since long before this crate existed; what moves here is
/// the `asm!`, not the safety judgement.
///
/// Callers should still reach for `IrqGuard` rather than these directly.
pub mod daif {
    /// Read the IRQ-mask state register.
    ///
    /// **The two architectures answer in opposite polarity, and the bit that
    /// carries it is not the same bit.** On AArch64 this is raw `DAIF`, whose
    /// bit 7 (`I`) is **set when IRQs are masked**. On x86_64 it is raw
    /// `RFLAGS` from `pushfq`, whose bit 9 (`IF`) is **set when IRQs are
    /// enabled**. Neither function here normalises the two — that would be a
    /// lossy encoding at a neutral seam (a `read` that kept only one bit could
    /// not be `restore`n) — so a caller that *inspects* the value must know
    /// which architecture it is on. A caller that only round-trips it through
    /// [`restore`] — which is every `IrqGuard` — needs to know nothing: each
    /// architecture's `restore` is the exact inverse of its own `read`.
    #[inline(always)]
    pub fn read() -> u64 {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        {
            let v: u64;
            // SAFETY: reading the mask has no memory effect and changes nothing.
            unsafe {
                core::arch::asm!("mrs {}, daif", out(reg) v, options(nomem, nostack));
            };
            v
        }
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        {
            let v: u64;
            // SAFETY: reading flags has no memory effect and changes nothing
            // (pushfq itself only writes the stack slot asm manages).
            unsafe {
                core::arch::asm!("pushfq", "pop {}", out(reg) v, options(nomem, nostack));
            };
            v
        }
        #[cfg(not(any(
            all(target_os = "none", target_arch = "aarch64"),
            all(target_os = "none", target_arch = "x86_64")
        )))]
        0
    }

    /// Restore the IRQ-mask state register wholesale — a value from [`read`].
    #[inline(always)]
    pub fn restore(daif: u64) {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: see the module header — the obligation this could break is a
        // lock-discipline one that `unsafe` cannot express.
        unsafe {
            core::arch::asm!("msr daif, {}", in(reg) daif, options(nomem, nostack));
        };
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: as the AArch64 arm. `popfq` restores every flag the
        // `pushfq` captured, so a save/restore pair is a pure round-trip.
        unsafe {
            core::arch::asm!("push {0}", "popfq", in(reg) daif, options(nomem, nostack));
        };
        #[cfg(not(any(
            all(target_os = "none", target_arch = "aarch64"),
            all(target_os = "none", target_arch = "x86_64")
        )))]
        let _ = daif;
    }

    /// `msr daifset, #2` / `cli` — mask IRQs.
    #[inline(always)]
    pub fn mask_irq() {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: as `restore`. Masking is the conservative direction besides.
        unsafe {
            core::arch::asm!("msr daifset, #2", options(nomem, nostack));
        };
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: as the AArch64 arm.
        unsafe {
            core::arch::asm!("cli", options(nomem, nostack, preserves_flags));
        };
    }

    /// `msr daifclr, #2` / `sti` — unmask IRQs.
    #[inline(always)]
    pub fn unmask_irq() {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: as `restore`.
        unsafe {
            core::arch::asm!("msr daifclr, #2", options(nomem, nostack));
        };
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: as `restore`.
        unsafe {
            core::arch::asm!("sti", options(nomem, nostack, preserves_flags));
        };
    }

    /// Mask IRQs, with the mask in force for every instruction after.
    ///
    /// Fused on AArch64: `msr daifset` without the barrier leaves a window in
    /// which an already-fetched instruction can still take the interrupt.
    /// x86_64 needs nothing added — `cli` blocks delivery from the instruction
    /// after it, architecturally — so the x86 arm is the plain `cli`.
    #[inline(always)]
    pub fn mask_irq_sync() {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: as `restore`.
        unsafe {
            core::arch::asm!("msr daifset, #2", "isb", options(nomem, nostack));
        };
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: as the AArch64 arm.
        unsafe {
            core::arch::asm!("cli", options(nomem, nostack, preserves_flags));
        };
    }

    /// Unmask IRQs, with the unmask in force for every instruction after.
    ///
    /// Fused on AArch64 for the same reason as [`mask_irq_sync`]. On x86_64
    /// the fused form is **load-bearing, not redundant**: bare `sti` has a
    /// one-instruction window in which interrupts stay blocked — the interrupt
    /// cannot be delivered until after the *next* instruction retires. That is
    /// an `sti;ret` hazard (the classic interrupt-storm trick), and the `nop`
    /// closes it, which is exactly what `isb` does for `msr daifclr`.
    #[inline(always)]
    pub fn unmask_irq_sync() {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: as `restore`.
        unsafe {
            core::arch::asm!("msr daifclr, #2", "isb", options(nomem, nostack));
        };
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: as `restore`.
        unsafe {
            core::arch::asm!("sti", "nop", options(nomem, nostack, preserves_flags));
        };
    }

    /// Read `DAIF`, then mask IRQs — the acquire half of an `IrqGuard`.
    #[inline(always)]
    pub fn save_and_mask_irq() -> u64 {
        let saved = read();
        mask_irq();
        saved
    }
}

/// Interrupt delivery on and off — the intent-level spelling.
///
/// [`daif`] is the *register* vocabulary (raw `DAIF` on AArch64, raw `RFLAGS`
/// on x86_64, opposite polarities, round-trippable through `restore` for
/// `IrqGuard`); this module is the two things every boot path says with it —
/// "interrupts on now" and "interrupts off now" — without naming a register or
/// learning a polarity. On x86_64 these are the same `sti`/`cli` `daif`
/// translates; on AArch64 they delegate to it.
///
/// The one thing this module cannot promise is that turning interrupts **on**
/// is safe *here*: that needs the IDT loaded and every deliverable vector
/// accounted for — a boot-order fact of the caller. That is why `on` is no
/// more `unsafe` than `daif::unmask_irq` was: the block could never check it.
pub mod interrupts {
    /// `sti` / `msr daifclr, #2` — enable maskable interrupt delivery on this
    /// core.
    ///
    /// `sti` takes effect after the *following* instruction, so a pending
    /// interrupt is delivered at the next instruction boundary and never
    /// slept past; callers that need the window closed use
    /// `daif::unmask_irq_sync`.
    #[inline(always)]
    pub fn on() {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        super::daif::unmask_irq();
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: sets `RFLAGS.IF`; it touches no memory, and what an
        // enabled interrupt may do is the handler's contract, not this
        // instruction's.
        unsafe {
            core::arch::asm!("sti", options(nomem, nostack, preserves_flags));
        }
    }

    /// `cli` / `msr daifset, #2` — disable maskable interrupt delivery on
    /// this core. The conservative direction: nothing a masked interrupt
    /// could have done becomes unsafe by not happening.
    #[inline(always)]
    pub fn off() {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        super::daif::mask_irq();
        #[cfg(all(target_os = "none", target_arch = "x86_64"))]
        // SAFETY: clears `RFLAGS.IF`; it touches no memory.
        unsafe {
            core::arch::asm!("cli", options(nomem, nostack, preserves_flags));
        }
    }
}

/// The EL1 virtual timer comparator (`CNTV_*_EL0`).
///
/// Arming the comparator schedules an interrupt; like `daif`, that is a
/// control-flow effect with no memory-safety component, and the discipline it
/// can break (arming a deadline the tick policy did not intend) is one `unsafe`
/// cannot state. `akuma-timer` owns the policy; this owns the two instructions.
///
/// Reads of `CNTVCT_EL0` / `CNTFRQ_EL0` are in [`sysreg`] with the other reads.
///
/// # Why these two omit `nomem`
///
/// Every read in [`sysreg`] carries `options(nomem, nostack)`, which is right for
/// them: the value of `ESR_EL1` does not depend on memory, so letting the
/// optimiser move the `mrs` across a load costs nothing. Arming a comparator is
/// not that. It is an **observable device effect** ordered against the memory the
/// tick path publishes alongside it (the deadline it just recorded, the policy
/// state the ISR will read), and `nomem` would license moving the `msr` across
/// exactly those stores.
///
/// The open-coded `asm!` these replaced in `akuma-timer` and `src/timer.rs`
/// carried **no options at all** — the most conservative contract there is. They
/// were first written here with `nomem, nostack` copied from the read macro,
/// which silently weakened that. `nostack` alone restores it.
pub mod vtimer {
    /// `msr cntv_cval_el0` — set the compare value, in counter ticks.
    ///
    /// **No `nomem`**, deliberately — see the module note below.
    #[inline(always)]
    pub fn set_cval(deadline: u64) {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: writes a comparator; it dereferences nothing.
        unsafe {
            core::arch::asm!("msr cntv_cval_el0, {}", in(reg) deadline, options(nostack));
        };
        #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
        let _ = deadline;
    }

    /// `msr cntv_ctl_el0` — bit 0 enables, bit 1 **masks**. `1` is armed.
    #[inline(always)]
    pub fn set_ctl(ctl: u64) {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        // SAFETY: as `set_cval`.
        unsafe {
            core::arch::asm!("msr cntv_ctl_el0, {}", in(reg) ctl, options(nostack));
        };
        #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
        let _ = ctl;
    }
}

/// Read-only system registers.
///
/// Reads only. Every one of these is `nomem, nostack` — the value is diagnostic
/// or identifying, and obtaining it changes nothing. **Writing** any of these is
/// deliberately absent; see the crate header.
pub mod sysreg {
    /// Build a `pub fn` reading one system register into a `u64`.
    macro_rules! read_only {
        ($(#[$m:meta])* $name:ident, $reg:literal) => {
            $(#[$m])*
            #[inline(always)]
            pub fn $name() -> u64 {
                #[cfg(all(target_os = "none", target_arch = "aarch64"))]
                {
                    let v: u64;
                    // SAFETY: a read of a read-only system register: no memory
                    // access, no side effect.
                    unsafe {
                        core::arch::asm!(
                            concat!("mrs {}, ", $reg),
                            out(reg) v,
                            options(nomem, nostack)
                        );
                    };
                    v
                }
                #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
                0
            }
        };
    }

    read_only!(/// `MPIDR_EL1` — core affinity.
        mpidr_el1, "mpidr_el1");
    read_only!(/// `ESR_EL1` — syndrome of the current exception.
        esr_el1, "esr_el1");
    read_only!(/// `FAR_EL1` — faulting virtual address.
        far_el1, "far_el1");
    read_only!(/// `ELR_EL1` — the address the exception will return to.
        elr_el1, "elr_el1");
    read_only!(/// `SPSR_EL1` — saved processor state.
        spsr_el1, "spsr_el1");
    read_only!(/// `TTBR0_EL1` — the user translation table base. Reading is safe;
        /// **writing is not**, and is deliberately not in this crate.
        ttbr0_el1, "ttbr0_el1");
    read_only!(/// `TTBR1_EL1` — the kernel translation table base.
        ttbr1_el1, "ttbr1_el1");
    read_only!(/// `TPIDRRO_EL0` — the current thread id.
        tpidrro_el0, "tpidrro_el0");
    read_only!(/// `TPIDR_EL1` — per-core kernel pointer.
        tpidr_el1, "tpidr_el1");
    read_only!(/// `SP_EL0` — the EL0 stack pointer.
        sp_el0, "sp_el0");
    read_only!(/// `CNTVCT_EL0` — virtual counter.
        cntvct_el0, "cntvct_el0");
    read_only!(/// `CNTFRQ_EL0` — counter frequency in Hz.
        cntfrq_el0, "cntfrq_el0");
    read_only!(/// `CTR_EL0` — cache type register.
        ctr_el0, "ctr_el0");
    read_only!(/// `DCZID_EL0` — `DC ZVA` block size.
        dczid_el0, "dczid_el0");
    read_only!(/// `SCTLR_EL1` — system control.
        sctlr_el1, "sctlr_el1");
    read_only!(/// `TPIDR_EL0` — the thread pointer EL0 runs under. Both halves
        /// of this one are here; see [`set_tpidr_el0`].
        tpidr_el0, "tpidr_el0");

    /// Set `TPIDR_EL0`, the thread pointer **EL0** runs under, and `isb` so the
    /// new base is in effect before the `eret` back to userspace.
    ///
    /// # Why this write is in the crate when the other `msr`s are not
    ///
    /// The admission test is "safe to execute", and this one is. `TPIDR_EL0` is
    /// opaque userspace state to this kernel: it is read in exactly one place in
    /// the tree (`src/exceptions.rs`, to save it into the trap frame) and is
    /// never dereferenced or indexed with. A garbage value faults EL0's own TLS
    /// accesses — in userspace, contained to the process that asked for it — and
    /// cannot touch kernel memory, translation, or privilege.
    ///
    /// **This does not generalise to its neighbours, and the difference is the
    /// point.** `TPIDRRO_EL0` holds the *thread id*:
    /// `akuma_primitives::preempt::current_tid` indexes every per-slot static in
    /// the kernel with it and halts the core if it is out of range. `TPIDR_EL1`
    /// is the kernel's own per-thread base. Writes to either re-point kernel
    /// state the kernel then dereferences, so both stay `unsafe` at their call
    /// site alongside `ttbr0_el1`/`vbar_el1`/`elr_el1`.
    ///
    /// Added 2026-08-31. `INLINE_ASM_CLEANUP.md` §2 had all three registers on
    /// one exclusion row reading "re-points every per-thread static, **or**
    /// userspace's whole TLS"; the first half is the soundness argument and
    /// belongs to the other two, the second half is a blast-radius argument and
    /// was never a reason to make the caller write `unsafe`.
    #[inline(always)]
    pub fn set_tpidr_el0(base: u64) {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        {
            // SAFETY: writes a register the kernel never reads through. The `isb`
            // orders it ahead of the return to EL0; `nomem` is accurate because no
            // memory is touched by either instruction.
            unsafe {
                core::arch::asm!(
                    "msr tpidr_el0, {}",
                    "isb",
                    in(reg) base,
                    options(nomem, nostack)
                );
            }
        }
        #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
        let _ = base;
    }
    read_only!(/// `FPCR` — floating-point control.
        fpcr, "fpcr");

    /// Write `FPCR` — floating-point control (rounding mode, exception masks,
    /// flush-to-zero).
    ///
    /// **Admitted for the same reason as [`set_tpidr_el0`], with more room to
    /// spare.** The test is "safe to execute": `FPCR` selects how the FPU
    /// *rounds*, nothing more. It re-points no state, indexes no per-slot
    /// static, names no address, and changes no translation or privilege — a
    /// garbage value can only make arithmetic wrong, which is not a
    /// memory-safety property. Contrast the registers that stay `unsafe` at
    /// their call site: `ttbr0_el1`, `vbar_el1`, `elr_el1`, `tpidr_el1` and
    /// `tpidrro_el0` all re-point something the kernel then dereferences.
    ///
    /// Added 2026-09-01. The reader above already lived here, so a bare
    /// `asm!("msr fpcr, …")` in the boot suite was the *only* `asm!` in
    /// `crates/akuma-kernel-tests-aarch64/src/tests.rs` and the asymmetry — read admitted, write open-coded — was
    /// the accident. Writes to FPCR belong here.
    #[inline(always)]
    pub fn set_fpcr(val: u64) {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        {
            // SAFETY: `msr fpcr` touches no memory and re-points no kernel
            // state; `nomem`/`nostack` are accurate.
            unsafe {
                core::arch::asm!("msr fpcr, {}", in(reg) val, options(nomem, nostack));
            }
        }
        #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
        let _ = val;
    }

    /// `CNTVCT_EL0`, preceded by an `isb`.
    ///
    /// **Use this, not [`cntvct_el0`], to time anything.** A bare `mrs
    /// cntvct_el0` is not ordered against the instructions around it, so the
    /// core may read the counter before the work being measured has issued —
    /// measured on this project, that made an 8 KB `copy_to_user` come out at
    /// **0 ns** (`docs/archive/`, "CNTVCT needs isb for timing"). The barrier is
    /// fused into the same `asm!` so no optimiser can separate them.
    ///
    /// It costs a pipeline flush, which is why the unordered read stays
    /// available for callers that only want a coarse timestamp.
    #[inline(always)]
    pub fn cntvct_el0_ordered() -> u64 {
        #[cfg(all(target_os = "none", target_arch = "aarch64"))]
        {
            let v: u64;
            // SAFETY: a barrier and a read of a counter register.
            unsafe {
                core::arch::asm!("isb", "mrs {}, cntvct_el0", out(reg) v, options(nostack));
            };
            v
        }
        #[cfg(not(all(target_os = "none", target_arch = "aarch64")))]
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The host shims must be callable, so a consuming crate's unit tests link.
    /// This is the whole of what can be asserted off the target: the point of the
    /// crate is that these are *safe to call*, and "it compiled and returned" is
    /// exactly that claim.
    #[test]
    fn every_wrapper_is_callable_on_the_host() {
        barrier::dsb_ish();
        barrier::dsb_ishst();
        barrier::dsb_sy();
        barrier::isb();
        cache::dc_cvau(0);
        cache::dc_cvac(0);
        cache::ic_ivau(0);
        cache::ic_iallu();
        tlb::vmalle1();
        tlb::vmalle1is();
        tlb::vaae1(0);
        tlb::vaae1is(0);
        tlb::aside1is(0);
        tlb::aside1(0);
        park::wfe();
        park::sev();
        park::nop();
        let _ = reg::sp();
        let _ = reg::lr();
        daif::restore(daif::save_and_mask_irq());
        daif::mask_irq();
        daif::unmask_irq();
        daif::mask_irq_sync();
        daif::unmask_irq_sync();
        vtimer::set_cval(0);
        vtimer::set_ctl(0);
        // `park::wfi()` is deliberately not called: on the host it is a no-op, but
        // a future port could make it real and hang the test runner.
    }

    /// Cache-line size must be a sane power of two on every build, because
    /// `dc_cvau` loops step by it — a zero would spin forever, and the host shim
    /// is what those loops use under `cargo test`.
    #[test]
    fn line_size_is_a_sane_power_of_two() {
        let n = cache::line_size();
        assert!((16..=2048).contains(&n), "implausible cache line size {n}");
        assert!(n.is_power_of_two(), "cache line size {n} is not a power of two");
    }

    #[test]
    fn sysreg_reads_return_zero_on_the_host() {
        assert_eq!(sysreg::mpidr_el1(), 0);
        assert_eq!(sysreg::esr_el1(), 0);
        assert_eq!(sysreg::cntfrq_el0(), 0);
        assert_eq!(sysreg::tpidr_el0(), 0);
        assert_eq!(sysreg::fpcr(), 0);
        assert_eq!(sysreg::cntvct_el0_ordered(), 0);
        assert_eq!(daif::read(), 0);
    }

    #[test]
    fn control_register_reads_return_zero_on_the_host() {
        assert_eq!([ctlreg::cr0(), ctlreg::cr2(), ctlreg::cr3(), ctlreg::cr4()], [0; 4]);
    }
}
