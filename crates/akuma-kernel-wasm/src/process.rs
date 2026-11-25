//! One process: load a static aarch64 ELF, then drive kwemu in slices and serve what it traps on.
//!
//! This is the whole of the "user-mode seam" for the PoC. On hardware Akuma enters EL0 with `eret` and an
//! exception vector brings it back; here `kw_run` returns an [`Event`] and the loop below is the vector. The
//! decisions about the image (`akuma-elf-exec::program`) and the initial stack (`stack::build_stack`) are the
//! shared crates'; the mapping is [`crate::sv48`]'s.

use crate::fs::{self, Fd};
use crate::host;
use crate::kw::{Cpu, Event, Regs};
use crate::mem::{self, Global, PAGE};
use akuma_primitives::addr::{PhysAddr, VirtAddr};
use crate::sv48::{AddressSpace, PROT_R, PROT_W, PROT_X};
use crate::syscall;
use akuma_elf_exec::stack::{self, AT_CLKTCK, AT_ENTRY, AT_EXECFN, AT_HWCAP, AT_PAGESZ, AT_PHDR, AT_PHENT, AT_PHNUM, AT_RANDOM, AT_SECURE};
use akuma_elf_exec::{LoadSeg, PF_W, PF_X};

/// Instructions per `kw_run` call: the timer-tick point.
const SLICE: u64 = 2_000_000;
/// Top of the user stack (`mmap` grows down from `MMAP_BASE`, the stack from here).
const STACK_TOP: u64 = 0x3f_ffff_0000;
const STACK_SIZE: u64 = 8 << 20;
const MMAP_BASE: u64 = 0x3f_0000_0000;
/// Most `argv` + `envp` strings.
const MAX_STRINGS: usize = 256;
/// Most `PT_LOAD` segments.
const MAX_SEGS: usize = 16;
/// The initial stack block (strings and vectors), written in the kernel and copied to the user stack.
const STACK_BLOCK: usize = 64 << 10;
/// Where Akuma's kernel maps the read-only `ProcessInfo` page (`libakuma::PROCESS_INFO_ADDR`): `pid: u32`, `ppid:
/// u32`, `box_id: u64`, then zeroes, 1024 bytes in all. libakuma's `getpid` reads it instead of making a syscall.
const PROCESS_INFO_ADDR: u64 = 0x1000;
/// `HWCAP_FP | HWCAP_ASIMD`: what every kwemu build runs.
const HWCAP: u64 = 3;
/// Consecutive faults at one place before the loop calls it a fault loop. A first touch is legitimately three:
/// populate, accessed, dirty.
const FAULT_LOOP: u32 = 8;

/// Debug flags set by the host through `akuma_trace`; bit 0 traces syscalls and faults.
pub static TRACE: Global<u32> = Global::new(0);

static BLOCK: Global<[u8; STACK_BLOCK]> = Global::new([0; STACK_BLOCK]);

pub const SIGILL: i32 = 4;
pub const SIGTRAP: i32 = 5;
pub const SIGBUS: i32 = 7;
pub const SIGSEGV: i32 = 11;

#[derive(Default)]
pub struct Stats {
    pub syscalls: u64,
    pub faults: u64,
    pub slices: u64,
}

pub struct Process {
    pub cpu: Cpu,
    pub space: AddressSpace,
    pub regs: Regs,
    pub brk_start: u64,
    pub brk: u64,
    pub mmap_top: u64,
    pub exit: Option<i32>,
    pub fds: [Fd; fs::NFD],
    pub rng: u64,
    /// Nanoseconds slept so far, added to the host clock (see `syscall::nanosleep`).
    pub clock_skew_ns: u64,
    pub stats: Stats,
}

#[must_use]
pub fn page_up(v: u64) -> u64 {
    (v + PAGE - 1) & !(PAGE - 1)
}

/// A guest address from a register value.
#[must_use]
pub fn gva(v: u64) -> VirtAddr {
    VirtAddr::new(v as usize)
}

fn page_down(v: u64) -> u64 {
    v & !(PAGE - 1)
}

/// Why a boot failed, as the status `akuma_run` returns.
fn fail(code: i32, msg: core::fmt::Arguments<'_>) -> i32 {
    host::print(format_args!("[akuma] {msg}\n"));
    code
}

#[must_use]
pub fn boot_and_run(image: &[u8], args: &[u8], argc: usize) -> i32 {
    let Some(mut cpu) = Cpu::take(PhysAddr::new(0)) else { return fail(-2, format_args!("kwemu ABI is not {}", crate::kw::ABI_VERSION)) };
    let Some(space) = AddressSpace::new(&mut cpu) else { return fail(-1, format_args!("out of memory")) };

    let mut strings: [&str; MAX_STRINGS] = [""; MAX_STRINGS];
    let mut n = 0;
    for s in args.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        let Ok(s) = core::str::from_utf8(s) else { return fail(-3, format_args!("argument is not UTF-8")) };
        if n == MAX_STRINGS {
            return fail(-3, format_args!("too many arguments"));
        }
        strings[n] = s;
        n += 1;
    }
    let argc = argc.min(n);
    let (argv, envp) = strings[..n].split_at(argc);

    let mut p = Process {
        cpu,
        space,
        regs: Regs::ZERO,
        brk_start: 0,
        brk: 0,
        mmap_top: MMAP_BASE,
        exit: None,
        fds: fs::new_table(),
        rng: 0x9e37_79b9_7f4a_7c15,
        clock_skew_ns: 0,
        stats: Stats::default(),
    };
    if let Err(why) = p.load(image, argv, envp) {
        return fail(-3, format_args!("cannot load the program: {why}"));
    }
    let t0 = host::now_ns();
    let status = p.run();
    let dt = host::now_ns().saturating_sub(t0).max(1);
    host::print(format_args!(
        "[akuma] exit={status} instret={} time={}ms syscalls={} faults={} frames={}\n",
        p.cpu.icount(),
        dt / 1_000_000,
        p.stats.syscalls,
        p.stats.faults,
        mem::frames_used()
    ));
    status
}

impl Process {
    /// Maps the segments, builds the initial stack and points `regs` at the entry.
    fn load(&mut self, image: &[u8], argv: &[&str], envp: &[&str]) -> Result<(), &'static str> {
        // `program` does not look at `e_machine`; kwemu runs aarch64 and nothing else.
        if image.get(18..20) != Some(&[183, 0]) {
            return Err("not an aarch64 image");
        }
        if let Ok(Some(_)) = akuma_elf_exec::interp_path(image) {
            return Err("dynamically linked images need an interpreter (static only for now)");
        }
        let mut segs = [LoadSeg { vaddr: 0, offset: 0, filesz: 0, memsz: 0, flags: 0 }; MAX_SEGS];
        let (prog, nsegs) = akuma_elf_exec::program(image, &mut segs).map_err(|_| "malformed ELF")?;
        for seg in &segs[..nsegs] {
            let start = page_down(seg.vaddr);
            let end = page_up(seg.vaddr.checked_add(seg.memsz).ok_or("segment wraps")?);
            let prot = PROT_R | if seg.flags & PF_W != 0 { PROT_W } else { 0 } | if seg.flags & PF_X != 0 { PROT_X } else { 0 };
            if !self.space.reserve(&mut self.cpu, gva(start), gva(end), prot, true) {
                return Err("cannot map a segment");
            }
            let from = seg.offset as usize;
            let bytes = image.get(from..from + seg.filesz as usize).ok_or("segment outside the image")?;
            if !self.space.poke(gva(seg.vaddr), bytes) {
                return Err("cannot write a segment");
            }
        }
        if !self.map_process_info() {
            return Err("cannot map the process info page");
        }
        self.brk_start = page_up(prog.end);
        self.brk = self.brk_start;

        if !self.space.reserve(&mut self.cpu, gva(STACK_TOP - STACK_SIZE), gva(STACK_TOP), PROT_R | PROT_W, false) {
            return Err("cannot map the stack");
        }
        let aux = [
            (AT_PHDR, prog.phdr_va),
            (AT_PHENT, akuma_elf_exec::PHENT),
            (AT_PHNUM, prog.phnum),
            (AT_PAGESZ, PAGE),
            (AT_ENTRY, prog.entry),
            (AT_HWCAP, HWCAP),
            (AT_CLKTCK, 100),
            (AT_SECURE, 0),
            (AT_RANDOM, 0),
            (AT_EXECFN, 0),
        ];
        let need = stack::stack_block_len(argv, envp, aux.len());
        let block = BLOCK.get();
        if need > block.len() {
            return Err("arguments do not fit the initial stack");
        }
        // Linux keeps the strings off the very top of the stack, and libc may read a little past a string's end.
        let top = STACK_TOP - 16;
        let sp = stack::build_stack(&mut block[..need], top, argv, envp, &aux);
        if !self.space.poke(gva(top - need as u64), &block[..need]) {
            return Err("cannot write the initial stack");
        }
        self.regs.pc = prog.entry;
        self.regs.sp = sp;
        Ok(())
    }

    /// The `ProcessInfo` page native Akuma programs read their pid from. Read-only to the program.
    fn map_process_info(&mut self) -> bool {
        let mut info = [0u8; 16];
        info[..4].copy_from_slice(&1u32.to_le_bytes()); // pid 1 (there is one process); ppid and box_id are 0
        self.space.reserve(&mut self.cpu, gva(PROCESS_INFO_ADDR), gva(PROCESS_INFO_ADDR + PAGE), PROT_R, false)
            && self.space.poke(gva(PROCESS_INFO_ADDR), &info)
    }

    /// Terminates the process as a fatal signal would.
    pub fn die(&mut self, sig: i32, why: core::fmt::Arguments<'_>) {
        host::print(format_args!("[akuma] {why} (signal {sig}) pc=0x{:x}\n", self.regs.pc));
        self.exit = Some(128 + sig);
    }

    /// The event loop: `kw_run` in slices until the program exits.
    fn run(&mut self) -> i32 {
        let mut last_fault = (u64::MAX, 0u64);
        let mut repeats = 0u32;
        while self.exit.is_none() {
            match self.cpu.run(&mut self.regs, SLICE) {
                Event::Budget | Event::Interrupt => self.stats.slices += 1,
                Event::Syscall => {
                    self.stats.syscalls += 1;
                    if *TRACE.get() & 1 != 0 {
                        host::print(format_args!("[trace] syscall {} ({:#x}, {:#x}, {:#x}) pc={:#x}\n", self.regs.x[8], self.regs.x[0], self.regs.x[1], self.regs.x[2], self.regs.pc));
                    }
                    syscall::dispatch(self);
                    self.cpu.clear_reservation();
                }
                Event::Fault { addr, access } => {
                    self.stats.faults += 1;
                    if *TRACE.get() & 1 != 0 {
                        host::print(format_args!("[trace] fault {access:?} at {addr:#x} pc={:#x}\n", self.regs.pc));
                    }
                    repeats = if last_fault == (self.regs.pc, addr & !(PAGE - 1)) { repeats + 1 } else { 0 };
                    last_fault = (self.regs.pc, addr & !(PAGE - 1));
                    if repeats > FAULT_LOOP {
                        self.die(SIGSEGV, format_args!("fault loop at 0x{addr:x}"));
                    } else if !self.space.fault(&mut self.cpu, gva(addr), access) {
                        self.die(SIGSEGV, format_args!("segfault ({access:?}) at 0x{addr:x}"));
                    }
                    self.cpu.clear_reservation();
                }
                Event::Illegal { insn } => self.die(SIGILL, format_args!("illegal instruction 0x{insn:x}")),
                Event::Breakpoint { insn } => self.die(SIGTRAP, format_args!("breakpoint 0x{insn:x}")),
                Event::Misaligned { addr } => self.die(SIGBUS, format_args!("misaligned access at 0x{addr:x}")),
                Event::Unknown(k) => self.die(SIGILL, format_args!("unknown kwemu event {k}")),
            }
        }
        self.exit.unwrap_or(0)
    }

    /// Monotonic nanoseconds: the host clock plus what the program slept.
    #[must_use]
    pub fn now_ns(&self) -> u64 {
        host::now_ns().saturating_add(self.clock_skew_ns)
    }

    pub fn random(&mut self) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }

    pub fn mmap_anon(&mut self, hint: u64, len: u64, prot: u64, fixed: bool) -> Result<u64, u64> {
        if len == 0 {
            return Err(syscall::EINVAL);
        }
        let len = page_up(len);
        let va = if fixed {
            if hint & (PAGE - 1) != 0 {
                return Err(syscall::EINVAL);
            }
            self.space.unmap(&mut self.cpu, gva(hint), gva(hint + len));
            hint
        } else {
            self.mmap_top = self.mmap_top.checked_sub(len).ok_or(syscall::ENOMEM)?;
            self.mmap_top
        };
        if self.space.reserve(&mut self.cpu, gva(va), gva(va + len), prot, false) { Ok(va) } else { Err(syscall::ENOMEM) }
    }

    pub fn set_brk(&mut self, want: u64) -> u64 {
        if want < self.brk_start {
            return self.brk;
        }
        let (old_end, new_end) = (page_up(self.brk), page_up(want));
        if new_end > old_end {
            if !self.space.reserve(&mut self.cpu, gva(old_end), gva(new_end), PROT_R | PROT_W, false) {
                return self.brk;
            }
        } else if new_end < old_end {
            self.space.unmap(&mut self.cpu, gva(new_end), gva(old_end));
        }
        self.brk = want;
        self.brk
    }
}
