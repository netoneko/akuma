// SPDX-License-Identifier: BSD-2-Clause
// Copyright (C) 2026 Akuma contributors
//! The host machine the tests boot the kernel on: a real `akuma-pmm` over a leaked host arena (the physmap is the
//! identity off amd64 bare metal, so a host address is a physical one), a [`Host`] that captures the console, and a
//! fake [`Cpu`] that runs a [`Program`].
//!
//! A program is one Rust function per instruction slot, indexed by `(pc - ENTRY) / 4`. A slot that makes a syscall
//! does what `SVC` does: sets `x8` and the arguments, steps `pc` past itself and returns [`Event::Syscall`]. So when
//! the kernel restarts a blocked call by rewinding `pc` onto the `SVC`, the same slot runs again, as on hardware.
//! A slot that branches sets `pc` itself. User memory is read only through the program's own syscalls (`write`
//! copies it onto the captured console), so the tests need no `unsafe`.
//!
//! Every test file is its own binary with one test: the kernel's state is `static`, and one boot is one process.
#![allow(dead_code)] // each test binary uses a different part of the harness

use std::sync::Mutex;

use akuma_kernel_wasm_core::host::Host;
use akuma_kernel_wasm_core::kernel::{self, Step};
use akuma_kernel_wasm_core::machine::{Cpu, Event, Regs};
use akuma_mmu::sv48::Mmu;
use akuma_primitives::addr::VirtAddr;

/// Where the image is linked, and the address of slot 0.
pub const BASE: u64 = 0x40_0000;
pub const ENTRY: u64 = BASE + 0x1000;
/// Bytes of the image's one segment that the file supplies (the rest is zero, `.bss`-style).
pub const DATA: u64 = BASE + 0x100;
/// A writable page in the segment, past the file's bytes.
pub const SCRATCH: u64 = BASE + 0x2000;

pub type Insn = fn(&mut Regs) -> Event;

/// `svc #0` with `nr` and `args`.
pub fn svc(r: &mut Regs, nr: u64, args: &[u64]) -> Event {
    r.x[8] = nr;
    r.x[..args.len()].copy_from_slice(args);
    r.pc += 4;
    Event::Syscall
}

/// A branch to slot `to`.
pub fn goto(r: &mut Regs, to: usize) {
    r.pc = ENTRY + 4 * to as u64;
}

pub mod nr {
    pub const CLOSE: u64 = 57;
    pub const PIPE2: u64 = 59;
    pub const READ: u64 = 63;
    pub const WRITE: u64 = 64;
    pub const EXIT: u64 = 93;
    pub const EXIT_GROUP: u64 = 94;
    pub const GETPID: u64 = 172;
    pub const CLONE: u64 = 220;
    pub const WAIT4: u64 = 260;
}

static PROGRAM: Mutex<&'static [Insn]> = Mutex::new(&[]);
static CONSOLE: Mutex<Vec<u8>> = Mutex::new(Vec::new());

struct FakeCpu {
    icount: u64,
    root: u64,
}

impl Mmu for FakeCpu {
    fn set_root(&mut self, root: u64) {
        self.root = root;
    }
    fn flush(&mut self, _: VirtAddr, _: VirtAddr) {}
}

impl Cpu for FakeCpu {
    fn run(&mut self, regs: &mut Regs, _budget: u64) -> Event {
        assert_ne!(self.root, 0, "ran a process with no address space active");
        let program = *PROGRAM.lock().unwrap();
        let slot = regs.pc.checked_sub(ENTRY).map(|o| (o / 4) as usize);
        let Some(insn) = slot.and_then(|s| program.get(s)) else {
            return Event::Illegal { insn: 0 };
        };
        self.icount += 1;
        insn(regs)
    }
    fn icount(&self) -> u64 {
        self.icount
    }
    fn clear_reservation(&mut self) {}
}

/// A static aarch64 `ET_EXEC`: one RWX `PT_LOAD` at [`BASE`] of `0x3000` bytes, with `data` at [`DATA`].
#[must_use]
pub fn image(data: &[u8]) -> Vec<u8> {
    let file_len = 0x100 + data.len();
    let mut f = vec![0u8; file_len];
    f[..4].copy_from_slice(b"\x7fELF");
    f[4] = 2; // ELFCLASS64
    f[5] = 1; // little-endian
    f[6] = 1; // EV_CURRENT
    let put16 = |f: &mut [u8], at: usize, v: u16| f[at..at + 2].copy_from_slice(&v.to_le_bytes());
    let put32 = |f: &mut [u8], at: usize, v: u32| f[at..at + 4].copy_from_slice(&v.to_le_bytes());
    let put64 = |f: &mut [u8], at: usize, v: u64| f[at..at + 8].copy_from_slice(&v.to_le_bytes());
    put16(&mut f, 16, 2); // ET_EXEC
    put16(&mut f, 18, 183); // EM_AARCH64
    put32(&mut f, 20, 1);
    put64(&mut f, 24, ENTRY);
    put64(&mut f, 32, 64); // e_phoff
    put16(&mut f, 52, 64); // e_ehsize
    put16(&mut f, 54, 56); // e_phentsize
    put16(&mut f, 56, 1); // e_phnum
    // The program header.
    put32(&mut f, 64, 1); // PT_LOAD
    put32(&mut f, 68, 7); // PF_R | PF_W | PF_X
    put64(&mut f, 72, 0); // p_offset
    put64(&mut f, 80, BASE); // p_vaddr
    put64(&mut f, 88, BASE); // p_paddr
    put64(&mut f, 96, file_len as u64); // p_filesz
    put64(&mut f, 104, 0x3000); // p_memsz
    put64(&mut f, 112, 0x1000); // p_align
    f[0x100..].copy_from_slice(data);
    f
}

fn ensure_pmm() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        const ARENA: usize = 32 << 20;
        // Page-aligned frames: one spare page lets the base round up.
        let arena: &'static mut [u64] = Box::leak(vec![0u64; (ARENA + 4096) / 8].into_boxed_slice());
        let base = (arena.as_ptr() as usize).next_multiple_of(4096);
        akuma_pmm::register_config(akuma_pmm::PmmConfig { cow_ref_ledger: false, pmm_uaf_quarantine: false, pmm_premature_free_check: false });
        akuma_pmm::register_hooks(akuma_pmm::PmmHooks { heap_reclaim: || 0, drain_retired: || 0, evict_clean_file_pages: |_| 0, shrink_page_cache: |_| 0 });
        akuma_pmm::init(base, ARENA, base);
    });
}

fn now_ns() -> u64 {
    use std::time::Instant;
    static T0: Mutex<Option<Instant>> = Mutex::new(None);
    let t0 = *T0.lock().unwrap().get_or_insert_with(Instant::now);
    t0.elapsed().as_nanos() as u64
}

fn console_write(fd: i32, bytes: &[u8]) {
    if fd == 1 {
        CONSOLE.lock().unwrap().extend_from_slice(bytes);
    } else {
        eprint!("{}", String::from_utf8_lossy(bytes));
    }
}

/// What pid 1 printed on stdout so far.
#[must_use]
pub fn stdout() -> Vec<u8> {
    CONSOLE.lock().unwrap().clone()
}

/// Boots `program` as pid 1 of an image carrying `data`, and runs the machine until pid 1 exits: its status.
#[must_use]
pub fn boot(program: &'static [Insn], data: &[u8]) -> i32 {
    ensure_pmm();
    akuma_kernel_wasm_core::host::install(Host {
        write: console_write,
        now_ns,
        wall_ns: || 0,
        net_connect: |_, _, _| {},
        net_send: |_, _| {},
        net_close: |_| {},
        net_udp: |_, _, _, _| {},
    });
    *PROGRAM.lock().unwrap() = program;
    let cpu: &'static mut dyn Cpu = Box::leak(Box::new(FakeCpu { icount: 0, root: 0 }));
    let rc = kernel::start(cpu, &image(data), b"init\0", 1);
    assert_eq!(rc, 0, "kernel::start");
    for _ in 0..10_000 {
        match kernel::step() {
            Step::Done(status) => return status,
            Step::Busy => {}
            Step::Idle(at) => panic!("machine idle (until {at:?}) with nothing on the host to wake it"),
        }
    }
    panic!("pid 1 did not exit in 10000 steps");
}
