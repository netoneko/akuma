// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! The kwemu contract (`include/kw_emu.h`, ABI 4) as Rust: the two `repr(C)` structs, the events, and a safe
//! [`Cpu`] over the C functions.
//!
//! The layouts are the header's, byte for byte, and checked at compile time below. `struct kw_cpu`'s public head
//! is eight words; the rest of its `KW_CPU_SIZE` bytes (TLBs, decoded blocks) belong to the emulator and are
//! never named here.

use crate::mem::Global;
use akuma_primitives::addr::{PhysAddr, VirtAddr};

/// The ABI this module was written against. `kw_abi_version()` must agree, as in the Linux kernel's `tlb.c`.
pub const ABI_VERSION: u32 = 4;
/// Bytes the emulator needs for one CPU.
pub const KW_CPU_SIZE: usize = 9 * 1024 * 1024;

/// `struct kw_regs`: one task's A64 register state.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct Regs {
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub nzcv: u32,
    pub fpcr: u32,
    pub fpsr: u32,
    /// Padding in the header's layout; keep it zero.
    pub pad: u32,
    pub tpidr_el0: u64,
    pub v: [[u64; 2]; 32],
}

impl Regs {
    pub const ZERO: Self = Self { x: [0; 31], sp: 0, pc: 0, nzcv: 0, fpcr: 0, fpsr: 0, pad: 0, tpidr_el0: 0, v: [[0; 2]; 32] };
}

/// `struct kw_event`.
#[repr(C)]
#[derive(Clone, Copy)]
struct RawEvent {
    kind: u32,
    access: u32,
    addr: u64,
    insn: u64,
}

/// The public head of `struct kw_cpu`.
#[repr(C)]
struct RawCpu {
    phys_base: u64,
    pgd: u64,
    irq_pending: *const u32,
    budget: u64,
    icount: u64,
    ev: RawEvent,
    jit_busy: u32,
    flush_all: u32,
}

const _: () = {
    assert!(core::mem::size_of::<Regs>() == 800);
    assert!(core::mem::offset_of!(Regs, sp) == 248);
    assert!(core::mem::offset_of!(Regs, pc) == 256);
    assert!(core::mem::offset_of!(Regs, nzcv) == 264);
    assert!(core::mem::offset_of!(Regs, tpidr_el0) == 280);
    assert!(core::mem::offset_of!(Regs, v) == 288);
    assert!(core::mem::size_of::<RawEvent>() == 24);
    assert!(core::mem::offset_of!(RawCpu, ev) == 40);
    assert!(core::mem::size_of::<RawCpu>() == 72);
};

/// Why `kw_run` returned (`enum kw_event_kind`, with its details).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The instruction budget is used up: the timer-tick point.
    Budget,
    /// `SVC`: number in `x8`, arguments in `x0..x5`; `pc` is already past it.
    Syscall,
    /// A page fault; `pc` is at the faulting instruction.
    Fault { addr: u64, access: Access },
    /// Unallocated or unimplemented encoding, `UDF`, `HLT`, `HVC`, `SMC`, a system register EL0 may not touch.
    Illegal { insn: u64 },
    Breakpoint { insn: u64 },
    Misaligned { addr: u64 },
    /// `*irq_pending` became non-zero.
    Interrupt,
    Unknown(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
    Exec,
}

unsafe extern "C" {
    fn kw_cpu_init(cpu: *mut RawCpu);
    fn kw_run(cpu: *mut RawCpu, regs: *mut Regs) -> u32;
    fn kw_set_pgd(cpu: *mut RawCpu, pgd: u64);
    fn kw_flush_tlb_range(cpu: *mut RawCpu, start: u64, end: u64);
    fn kw_clear_reservation(cpu: *mut RawCpu);
    fn kw_abi_version() -> u32;
}

/// The emulator's storage: `KW_CPU_SIZE` bytes, 16-aligned (the header asks for 8).
#[repr(C, align(16))]
struct CpuStorage([u8; KW_CPU_SIZE]);

static STORAGE: Global<CpuStorage> = Global::new(CpuStorage([0; KW_CPU_SIZE]));

/// One emulated CPU. There is exactly one storage block, so there is exactly one `Cpu` ([`Cpu::take`]).
pub struct Cpu {
    raw: *mut RawCpu,
}

impl Cpu {
    /// Initialises the emulator on the static storage. `None` if the linked kwemu speaks another ABI, or if the
    /// CPU was already taken.
    pub fn take(phys_base: PhysAddr) -> Option<Self> {
        static TAKEN: Global<bool> = Global::new(false);
        if *TAKEN.get() {
            return None;
        }
        // SAFETY: a pure query of a linked function.
        if unsafe { kw_abi_version() } != ABI_VERSION {
            return None;
        }
        *TAKEN.get() = true;
        let raw = STORAGE.addr() as *mut RawCpu;
        // SAFETY: `raw` is the 16-aligned, `KW_CPU_SIZE`-byte static block that `take` hands out once, so
        // nothing else names it; `kw_cpu_init` zeroes and initialises all of it.
        unsafe {
            kw_cpu_init(raw);
            (*raw).phys_base = phys_base.get();
        }
        Some(Self { raw })
    }

    /// Switches the address space to the table at physical address `pgd`: drops the TLB and the exclusive monitor.
    pub fn set_pgd(&mut self, pgd: PhysAddr) {
        // SAFETY: `self.raw` is the live CPU; `pgd` is only walked later, by `kw_run`, under the contract that it
        // names a root table in RAM (the address space keeps that true).
        unsafe { kw_set_pgd(self.raw, pgd.get()) }
    }

    /// Forgets translations (and decoded code) for `start..end`. Required after every PTE change that could be
    /// cached, and after the kernel writes code.
    pub fn flush_range(&mut self, start: VirtAddr, end: VirtAddr) {
        // SAFETY: `self.raw` is the live CPU.
        unsafe { kw_flush_tlb_range(self.raw, start.get() as u64, end.get() as u64) }
    }

    /// As `ERET` does on hardware: a store-exclusive after a trap return must fail.
    pub fn clear_reservation(&mut self) {
        // SAFETY: `self.raw` is the live CPU.
        unsafe { kw_clear_reservation(self.raw) }
    }

    /// Instructions retired so far.
    #[must_use]
    pub fn icount(&self) -> u64 {
        // SAFETY: `self.raw` is the live CPU and `icount` is in the public head.
        unsafe { (*self.raw).icount }
    }

    /// Runs `regs` for at most `budget` instructions, until an event.
    pub fn run(&mut self, regs: &mut Regs, budget: u64) -> Event {
        // SAFETY: `self.raw` is the live CPU, `regs` a valid 16-aligned `kw_regs`; `kw_run` never re-enters the
        // kernel and reads guest memory only through the page tables `set_pgd` named.
        let (kind, ev) = unsafe {
            (*self.raw).budget = budget;
            let kind = kw_run(self.raw, regs);
            (kind, (*self.raw).ev)
        };
        match kind {
            0 => Event::Budget,
            1 => Event::Syscall,
            2 => Event::Fault {
                addr: ev.addr,
                access: match ev.access {
                    0 => Access::Read,
                    1 => Access::Write,
                    _ => Access::Exec,
                },
            },
            3 => Event::Illegal { insn: ev.insn },
            4 => Event::Breakpoint { insn: ev.insn },
            5 => Event::Misaligned { addr: ev.addr },
            6 => Event::Interrupt,
            k => Event::Unknown(k),
        }
    }
}
