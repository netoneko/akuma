// SPDX-License-Identifier: BSD-2-Clause
// Copyright (C) 2026 Akuma contributors
//! The CPU this kernel runs processes on: an EL0 AArch64 core that executes until an event, behind [`Cpu`].
//!
//! [`Regs`] is the register file in `kw_regs`'s layout (unkernel's `include/kw_emu.h`), which is also a plain
//! description of the EL0 user state, so a machine that is not kwemu can use it as is; the machine half checks the
//! layout against its own header (`akuma-kernel-wasm`'s `kw.rs` does).

pub use akuma_mmu::sv48::Access;

/// One process's A64 user register state.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct Regs {
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    /// `PSTATE.{N,Z,C,V}` in bits 31..28, as `MRS NZCV` reads it.
    pub nzcv: u32,
    pub fpcr: u32,
    pub fpsr: u32,
    /// Padding in the layout; keep it zero.
    pub pad: u32,
    pub tpidr_el0: u64,
    pub v: [[u64; 2]; 32],
}

impl Regs {
    pub const ZERO: Self = Self { x: [0; 31], sp: 0, pc: 0, nzcv: 0, fpcr: 0, fpsr: 0, pad: 0, tpidr_el0: 0, v: [[0; 2]; 32] };
}

/// Why [`Cpu::run`] returned.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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
    /// An interrupt the machine raised.
    Interrupt,
    Unknown(u32),
}

/// The CPU, and (through `akuma_mmu::sv48::Mmu`) the page-table root and TLB it walks the address spaces with.
pub trait Cpu: akuma_mmu::sv48::Mmu + Send {
    /// Runs `regs` for at most `budget` instructions, until an event.
    fn run(&mut self, regs: &mut Regs, budget: u64) -> Event;
    /// Instructions retired so far.
    fn icount(&self) -> u64;
    /// As `ERET` does on hardware: a store-exclusive after a trap return must fail.
    fn clear_reservation(&mut self);
}
