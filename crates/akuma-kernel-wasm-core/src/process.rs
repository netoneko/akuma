// SPDX-License-Identifier: BSD-2-Clause
// Copyright (C) 2026 Akuma contributors
//! One process: its state, and loading a static aarch64 ELF into it.
//!
//! The decisions about the image (`akuma-elf-exec::program`) and the initial stack (`stack::build_stack`) are the
//! shared crates'; the mapping is `akuma_mmu::sv48::UserAddressSpace`'s; the loop that runs processes is [`crate::kernel`]'s.

use akuma_primitives::errno::{EFAULT, EINVAL, ENOMEM};
use crate::fs::{self, Fd};
use akuma_exec_core::process::{PROCESS_INFO_ADDR, ProcessInfo};
use akuma_fdtable::{FdTable, FlagSet, Names};
use crate::host;
use crate::machine::{Cpu, Regs};
use crate::mem::{Global, PAGE};
use akuma_primitives::addr::VirtAddr;
use akuma_mmu::sv48::{PROT_R, PROT_W, PROT_X, UserAddressSpace};
use akuma_elf_exec::stack::{self, AT_CLKTCK, AT_ENTRY, AT_EXECFN, AT_HWCAP, AT_PAGESZ, AT_PHDR, AT_PHENT, AT_PHNUM, AT_RANDOM, AT_SECURE};
use akuma_elf_exec::{LoadSeg, PF_W, PF_X};
use akuma_user_layout::{Brk, Layout, page_span};
use akuma_syscalls_signal::SigTable;

/// Top of the user stack.
const STACK_TOP: u64 = 0x3f_ffff_0000;
const STACK_SIZE: u64 = 8 << 20;
/// The anonymous-`mmap` slab, below the stack: `akuma_user_layout` hands addresses out upward from its base.
pub const MMAP_BASE: u64 = 0x10_0000_0000;
const MMAP_SIZE: u64 = 0x2e_0000_0000;
/// Most holes the slab remembers (a freed range is reused first-fit).
const HOLES: usize = 64;
/// The mmap/brk layout of one process; it keeps no regions or shared-file records (page tables answer those).
pub type UserLayout = Layout<1, HOLES, 1>;
/// Most `PT_LOAD` segments.
const MAX_SEGS: usize = 16;
/// The initial stack block (strings and vectors), written in the kernel and copied to the user stack.
const STACK_BLOCK: usize = 64 << 10;
/// `HWCAP_FP | HWCAP_ASIMD`: what every kwemu build runs.
const HWCAP: u64 = 3;
/// Debug flags set by the host through `akuma_trace`; bit 0 traces syscalls and faults.
pub static TRACE: Global<u32> = Global::new(0);

static BLOCK: Global<[u8; STACK_BLOCK]> = Global::new([0; STACK_BLOCK]);

pub const SIGILL: i32 = 4;
pub const SIGTRAP: i32 = 5;
pub const SIGBUS: i32 = 7;
pub const SIGSEGV: i32 = 11;

/// What a blocked process waits for. The wait is only a hint for the scheduler: on wake the syscall runs again from
/// the top (the `SVC` is re-executed), so over-waking costs a retry and nothing else.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Wait {
    /// A timer: until the host clock reaches this many nanoseconds.
    Until(u64),
    /// Anything the host or another process did (`kernel::bump`) since generation `seen`, or the host clock passing
    /// `deadline` (0: none): what `ppoll` and the socket calls wait on.
    Event { seen: u64, deadline: u64 },
    /// `wait4`: a child with this pid, or -1 for any.
    Child(i32),
    /// `rt_sigsuspend`: only a deliverable signal ends it.
    Signal,
    /// `FUTEX_WAIT`: a `FUTEX_WAKE` (which sets `Process::futex_woken`), or the host clock passing `deadline` (0: none).
    Futex { deadline: u64 },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Free,
    Ready,
    Blocked(Wait),
    /// Exited; its parent has not collected the status.
    Zombie,
}

/// One task slot: a process, or one thread of one.
///
/// **Threads.** A thread group is several slots with one `pid` (the tgid), each with its own `tid`. Each slot keeps
/// its own *per-thread* fields: `state`, `regs`, `tid`, the signal mask and pending words, `sleep_until`,
/// `interrupted`, `suspend_mask`, the fault-loop record, `cpu_ns`, `exit`, `clear_tid`, `thread_exit`,
/// `futex_woken`. The *process* fields (those [`Process::swap_shared`] moves: the address space, the layout, the
/// descriptor table, cwd, umask, the action table, the names, the alarm) live in exactly one slot of the group, the
/// one with `holder` set, and the scheduler moves them into a slot before running it (`Kernel::run_task`). So the
/// running slot always has all of them, and everything that reads `k.me()` sees the process; code that looks at
/// *another* slot's process fields goes through `Kernel::holder`.
#[allow(clippy::struct_excessive_bools)] // four independent per-slot facts, none a state another implies
pub struct Process {
    pub state: State,
    /// The thread group id: what `getpid` answers, the same in every thread of the process.
    pub pid: i32,
    /// This thread's id (`gettid`); equals `pid` for the thread that started the process.
    pub tid: i32,
    pub ppid: i32,
    /// This slot holds the group's process fields (see above). One per live group; a zombie is its own holder.
    pub holder: bool,
    /// `CLONE_CHILD_CLEARTID` / `set_tid_address`: zeroed and futex-woken when the thread exits (`pthread_join`).
    pub clear_tid: u64,
    /// `exit` (not `exit_group`) from a thread that is not the whole group: only this slot ends.
    pub thread_exit: bool,
    /// A `FUTEX_WAKE` picked this slot: its restarted `FUTEX_WAIT` returns 0 at once (`crate::futex`).
    pub futex_woken: bool,
    pub space: UserAddressSpace,
    pub regs: Regs,
    /// Where `mmap` places things and where the break is: `akuma_user_layout`'s decisions, `Copy` across a fork.
    pub layout: UserLayout,
    /// Set when the process has terminated: its exit code or the negative fatal signal.
    pub exit: Option<i32>,
    /// The descriptor table: `akuma_fdtable`'s three parts (names, close-on-exec set, non-blocking set).
    pub names: Names<Fd>,
    pub cloexec: FlagSet,
    pub nonblock: FlagSet,
    /// The working directory (an inode this process holds a reference to).
    pub cwd: akuma_rootfs::Ino,
    pub umask: u16,
    pub rng: u64,
    /// The host-clock time a sleeping call ends at, or 0 when none is under way: the saved phase that lets a
    /// restarted `nanosleep` keep its original deadline.
    pub sleep_until: u64,
    /// The last fault `(pc, page)` and how many times in a row it repeated.
    pub last_fault: (u64, u64),
    pub repeats: u32,
    /// `rt_sigaction`'s table (`akuma_syscalls_signal`): handlers are recorded, never run, so a signal a process
    /// catches or ignores is dropped and only a default fatal one ends it ([`crate::kernel::Kernel::signal`]).
    pub sigs: SigTable,
    /// Signals blocked, pending, and (of the pending) raised by the kernel rather than `kill` (`crate::signal`).
    pub sig_mask: u64,
    pub sig_pending: u64,
    pub sig_kernel: u64,
    /// `rt_sigsuspend` under way: the mask to restore once a handler has run.
    pub suspend_mask: Option<u64>,
    /// Woken from a blocked call by a signal: delivery decides between restarting the call and `-EINTR`.
    pub interrupted: bool,
    /// `argv` as the program was started with, NUL after each (truncated at the buffer), for `/proc/<pid>/cmdline`.
    pub cmdline: [u8; CMDLINE_MAX],
    pub cmdline_len: u16,
    /// The path `execve` ran (empty for pid 1, which the host loaded), for `comm` and `/proc/<pid>/exe`.
    pub exe: [u8; EXE_MAX],
    pub exe_len: u8,
    /// Host time spent running this process, for `/proc/<pid>/stat`'s `utime`.
    pub cpu_ns: u64,
    /// `ITIMER_REAL`: the host-clock deadline (0: disarmed) and the reload interval, in nanoseconds.
    pub alarm_at: u64,
    pub alarm_every: u64,
}

const CMDLINE_MAX: usize = 256;
const EXE_MAX: usize = 128;

impl Process {
    /// The descriptor table's state machine over this process's three parts.
    pub fn table(&mut self) -> FdTable<'_, Fd> {
        FdTable::of(&mut self.names, &mut self.cloexec, &mut self.nonblock)
    }

    /// What descriptor `n` names, if anything.
    #[must_use]
    pub fn fd(&self, n: u64) -> Option<Fd> {
        self.names.get(&u32::try_from(n).ok()?).copied()
    }

    /// Moves the process fields between two slots of one thread group (the struct comment lists them). The holder
    /// flag moves with them. Every field added to `Process` is either per-thread or belongs here.
    pub fn swap_shared(a: &mut Self, b: &mut Self) {
        use core::mem::swap;
        swap(&mut a.space, &mut b.space);
        swap(&mut a.layout, &mut b.layout);
        swap(&mut a.names, &mut b.names);
        swap(&mut a.cloexec, &mut b.cloexec);
        swap(&mut a.nonblock, &mut b.nonblock);
        swap(&mut a.cwd, &mut b.cwd);
        swap(&mut a.umask, &mut b.umask);
        swap(&mut a.rng, &mut b.rng);
        swap(&mut a.sigs, &mut b.sigs);
        swap(&mut a.cmdline, &mut b.cmdline);
        swap(&mut a.cmdline_len, &mut b.cmdline_len);
        swap(&mut a.exe, &mut b.exe);
        swap(&mut a.exe_len, &mut b.exe_len);
        swap(&mut a.alarm_at, &mut b.alarm_at);
        swap(&mut a.alarm_every, &mut b.alarm_every);
        swap(&mut a.holder, &mut b.holder);
    }

    /// Replaces what the open descriptor `n` names (a file position moving), without touching its flags.
    pub fn put_fd(&mut self, n: u64, f: Fd) {
        if let Ok(n) = u32::try_from(n) {
            self.names.insert(n, f);
        }
    }

    /// Puts `f` at the lowest free descriptor `>= min` (below [`fs::NFD`]); reference counts are the caller's.
    pub fn install(&mut self, f: Fd, min: usize, cloexec: bool) -> Option<usize> {
        let mut t = self.table();
        let fd = t.free_below(u32::try_from(min).ok()?, fs::NFD as u32)?;
        t.alloc_fd_from(fd, f);
        if cloexec {
            t.set_cloexec(fd);
        }
        Some(fd as usize)
    }

    pub const EMPTY: Self = Self {
        state: State::Free,
        pid: 0,
        tid: 0,
        ppid: 0,
        holder: false,
        clear_tid: 0,
        thread_exit: false,
        futex_woken: false,
        space: UserAddressSpace::EMPTY,
        regs: Regs::ZERO,
        layout: UserLayout::new(MMAP_BASE, MMAP_SIZE),
        exit: None,
        names: Names::new(),
        cloexec: FlagSet::new(),
        nonblock: FlagSet::new(),
        cwd: akuma_rootfs::ROOT,
        umask: 0o022,
        rng: 0x9e37_79b9_7f4a_7c15,
        sleep_until: 0,
        last_fault: (u64::MAX, 0),
        repeats: 0,
        sigs: SigTable::new(),
        sig_mask: 0,
        sig_pending: 0,
        sig_kernel: 0,
        suspend_mask: None,
        interrupted: false,
        cmdline: [0; CMDLINE_MAX],
        cmdline_len: 0,
        exe: [0; EXE_MAX],
        exe_len: 0,
        cpu_ns: 0,
        alarm_at: 0,
        alarm_every: 0,
    };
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

impl Process {
    /// Maps `segs` of `image` (already rebased) and copies their file bytes in.
    fn map_segments(&mut self, cpu: &mut dyn Cpu, image: &[u8], segs: &[LoadSeg]) -> Result<(), &'static str> {
        for seg in segs {
            let start = page_down(seg.vaddr);
            let end = page_up(seg.vaddr.checked_add(seg.memsz).ok_or("segment wraps")?);
            let prot = PROT_R | if seg.flags & PF_W != 0 { PROT_W } else { 0 } | if seg.flags & PF_X != 0 { PROT_X } else { 0 };
            if !self.space.reserve(cpu, gva(start), gva(end), prot, true) {
                return Err("cannot map a segment");
            }
            let from = seg.offset as usize;
            let bytes = image.get(from..from + seg.filesz as usize).ok_or("segment outside the image")?;
            if !self.space.poke(gva(seg.vaddr), bytes) {
                return Err("cannot write a segment");
            }
        }
        Ok(())
    }

    /// Maps the segments, builds the initial stack and points `regs` at the entry. A dynamically linked `image` needs
    /// its interpreter's bytes in `interp`: they go at `INTERP_BASE`, `AT_BASE` says so, and the interpreter's entry,
    /// not the program's, is where the process starts.
    /// Records `argv` for `/proc/<pid>/cmdline`.
    pub fn set_cmdline(&mut self, argv: &[&str]) {
        let mut n = 0;
        for a in argv {
            let take = a.len().min(CMDLINE_MAX - n - 1);
            if take < a.len() && take == 0 {
                break;
            }
            self.cmdline[n..n + take].copy_from_slice(&a.as_bytes()[..take]);
            self.cmdline[n + take] = 0;
            n += take + 1;
            if n >= CMDLINE_MAX - 1 {
                break;
            }
        }
        self.cmdline_len = n as u16;
    }

    /// Records the executed path, for `comm` and `/proc/<pid>/exe`.
    pub fn set_exe(&mut self, path: &[u8]) {
        let n = path.len().min(EXE_MAX);
        self.exe[..n].copy_from_slice(&path[..n]);
        self.exe_len = n as u8;
    }

    pub fn load(&mut self, cpu: &mut dyn Cpu, image: &[u8], interp: Option<&[u8]>, argv: &[&str], envp: &[&str]) -> Result<(), &'static str> {
        // `program` does not look at `e_machine`; kwemu runs aarch64 and nothing else.
        if image.get(18..20) != Some(&[183, 0]) {
            return Err("not an aarch64 image");
        }
        let wants_interp = matches!(akuma_elf_exec::interp_path(image), Ok(Some(_)));
        if wants_interp != interp.is_some() {
            return Err("the interpreter does not match the image");
        }
        let mut segs = [LoadSeg { vaddr: 0, offset: 0, filesz: 0, memsz: 0, flags: 0 }; MAX_SEGS];
        let (prog, nsegs) = akuma_elf_exec::program(image, &mut segs).map_err(|_| "malformed ELF")?;
        self.map_segments(cpu, image, &segs[..nsegs])?;
        let (mut entry, mut base) = (prog.entry, 0);
        if let Some(ii) = interp {
            if ii.get(18..20) != Some(&[183, 0]) {
                return Err("the interpreter is not an aarch64 image");
            }
            let n = akuma_elf_exec::load_segments(ii, akuma_elf_exec::INTERP_BASE, &mut segs).map_err(|_| "malformed interpreter")?;
            self.map_segments(cpu, ii, &segs[..n])?;
            entry = akuma_elf_exec::interp_entry(ii, akuma_elf_exec::INTERP_BASE).map_err(|_| "interpreter has no entry")?;
            base = akuma_elf_exec::at_base(true, akuma_elf_exec::INTERP_BASE);
        }
        if !self.map_process_info(cpu) {
            return Err("cannot map the process info page");
        }
        // The break may grow up to the interpreter's base, which is where the next thing is mapped.
        let brk = page_up(prog.end);
        self.layout.set_brk_window(brk, akuma_elf_exec::INTERP_BASE.saturating_sub(brk));

        if !self.space.reserve(cpu, gva(STACK_TOP - STACK_SIZE), gva(STACK_TOP), PROT_R | PROT_W, false) {
            return Err("cannot map the stack");
        }
        let aux = [
            (AT_PHDR, prog.phdr_va),
            (AT_PHENT, akuma_elf_exec::PHENT),
            (AT_PHNUM, prog.phnum),
            (AT_PAGESZ, PAGE),
            (stack::AT_BASE, base),
            (AT_ENTRY, prog.entry),
            (AT_HWCAP, HWCAP),
            (AT_CLKTCK, 100),
            (AT_SECURE, 0),
            (AT_RANDOM, 0),
            (AT_EXECFN, 0),
        ];
        let need = stack::stack_block_len(argv, envp, aux.len());
        let mut block = BLOCK.get();
        if need > block.len() {
            return Err("arguments do not fit the initial stack");
        }
        // Linux keeps the strings off the very top of the stack, and libc may read a little past a string's end.
        let top = STACK_TOP - 16;
        let sp = stack::build_stack(&mut block[..need], top, argv, envp, &aux);
        if !self.space.poke(gva(top - need as u64), &block[..need]) {
            return Err("cannot write the initial stack");
        }
        self.regs.pc = entry;
        self.regs.sp = sp;
        Ok(())
    }

    fn map_process_info(&mut self, cpu: &mut dyn Cpu) -> bool {
        let addr = VirtAddr::new(PROCESS_INFO_ADDR);
        self.space.reserve(cpu, addr, addr + PAGE as usize, PROT_R, false) && self.write_process_info()
    }

    pub fn write_process_info(&mut self) -> bool {
        let info = ProcessInfo::new(self.pid.cast_unsigned(), self.ppid.cast_unsigned(), 0);
        self.space.poke(VirtAddr::new(PROCESS_INFO_ADDR), akuma_pod::bytes_of(&info))
    }

    /// Terminates the process as a fatal signal would.
    pub fn die(&mut self, sig: i32, why: core::fmt::Arguments<'_>) {
        host::print(format_args!("[akuma] pid {}: {why} (signal {sig}) pc=0x{:x}\n", self.pid, self.regs.pc));
        self.exit = Some(-sig);
    }

    pub fn random(&mut self) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }

    pub fn mmap_anon(&mut self, cpu: &mut dyn Cpu, hint: u64, len: u64, prot: u64, fixed: bool) -> Result<u64, i32> {
        if len == 0 {
            return Err(EINVAL);
        }
        let len = page_span(len).ok_or(ENOMEM)?;
        let va = if fixed {
            self.space.unmap(cpu, gva(hint), gva(hint + len));
            if self.layout.in_slab(hint, len) {
                self.layout.claim_fixed(hint, hint + len);
            }
            hint
        } else {
            self.layout.alloc(len).ok_or(ENOMEM)?
        };
        if self.space.reserve(cpu, gva(va), gva(va + len), prot, false) {
            Ok(va)
        } else {
            self.layout.release(va, va + len);
            Err(ENOMEM)
        }
    }

    /// A private file mapping by eager copy: `len` bytes of `ino` from `off`, the rest of the last page zero.
    pub fn mmap_file(&mut self, cpu: &mut dyn Cpu, hint: u64, len: u64, prot: u64, fixed: bool, ino: akuma_rootfs::Ino, off: u64) -> Result<u64, i32> {
        if off & (PAGE - 1) != 0 {
            return Err(EINVAL);
        }
        // A PROT_NONE reservation first: it fixes the address, and the bytes go in through `poke`, which ignores protection.
        let va = self.mmap_anon(cpu, hint, len, prot, fixed)?;
        let mut done = 0u64;
        let mut chunk = [0u8; PAGE as usize];
        while done < len {
            let want = (len - done).min(PAGE) as usize;
            let got = crate::rootfs::disk().read(ino, off + done, &mut chunk[..want]);
            if got == 0 {
                break;
            }
            if !self.space.poke(gva(va + done), &chunk[..got]) {
                return Err(EFAULT);
            }
            done += got as u64;
        }
        Ok(va)
    }

    pub fn set_brk(&mut self, cpu: &mut dyn Cpu, want: u64) -> u64 {
        let old_end = page_up(self.layout.brk());
        match self.layout.brk_plan(want) {
            Brk::Refuse => return self.layout.brk(),
            // The page the break is in is already mapped: growth starts after it.
            Brk::Grow { to, .. } => {
                if to > old_end && !self.space.reserve(cpu, gva(old_end), gva(to), PROT_R | PROT_W, false) {
                    return self.layout.brk();
                }
            }
            Brk::Shrink => {
                let new_end = page_up(want);
                if new_end < old_end {
                    self.space.unmap(cpu, gva(new_end), gva(old_end));
                }
            }
        }
        self.layout.set_brk(want);
        want
    }
}
