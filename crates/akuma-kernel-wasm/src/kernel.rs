// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! The kernel: a table of processes, a scheduler, and the calls that make and end them.
//!
//! One CPU (kwemu), one host loop, no kernel stacks. A process runs until its slice is used up, it blocks, or it
//! exits; **blocking is a restart**, not a sleep. A syscall that cannot finish marks the process
//! [`State::Blocked`] and returns; the dispatcher rewinds `pc` onto the `SVC`, leaves the argument registers
//! alone, and the scheduler marks the process ready again once the awaited condition could be true, whereupon the
//! instruction simply executes again. That is only correct for a call that has had no effect before it blocks,
//! and the calls here keep to it: `read` and `write` on a pipe block only when they moved nothing, `wait4` only
//! when no child is a zombie yet. (The alternative, a wasm stack per task through JSPI, is what the existing
//! `akuma-syscalls-glue` would need to run as written; `docs/reference/subsystems/wasm.md` weighs the two.)
//!
//! `fork` copies the address space eagerly (no copy-on-write); `execve` loads from the root file system archive.

use akuma_primitives::errno::{
    E2BIG, EACCES, EAGAIN, EBADF, ECHILD, EFAULT, EINVAL, EMFILE, ENOEXEC, ENOMEM, ENOSYS, ESRCH, neg_errno,
};
use crate::fs::{self, Fd};
use crate::host;
use crate::kw::{Cpu, Event, Regs};
use crate::mem::{self, Global, PAGE};
use crate::pipe::Pipes;
use crate::process::{PROCESS_INFO_ADDR, Process, SIGBUS, SIGILL, SIGSEGV, SIGTRAP, State, Wait, gva};
use crate::rootfs::{self, disk};
use akuma_rootfs::Kind;
use crate::sv48::AddressSpace;
use crate::syscall;

use akuma_syscalls_linux::{proc::wait_options::WNOHANG, signal::SIGCHLD};
use akuma_syscalls_proc::{exec::{Budget, string_cost}, exit::wait_status};

pub const NTASK: usize = 16;
/// Instructions a process runs before the next one gets the CPU.
const SLICE: u64 = 2_000_000;
/// Consecutive faults at one place before the loop calls it a fault loop. A first touch is legitimately three:
/// populate, accessed, dirty.
const FAULT_LOOP: u32 = 8;
const MAX_STRINGS: usize = 256;

static TASKS: Global<[Process; NTASK]> = Global::new([Process::EMPTY; NTASK]);
static EXEC_BUF: Global<[u8; crate::ARGS_MAX]> = Global::new([0; crate::ARGS_MAX]);

#[derive(Default)]
pub struct Stats {
    pub syscalls: u64,
    pub faults: u64,
    pub slices: u64,
    pub forks: u64,
    pub execs: u64,
}

pub struct Kernel {
    pub cpu: Cpu,
    pub tasks: &'static mut [Process; NTASK],
    pub pipes: Pipes,
    /// The slot of the process that is running (or was last).
    pub cur: usize,
    /// The slot whose address space the CPU walks.
    active: Option<usize>,
    next_pid: i32,
    /// Set by `sched_yield`: the running process gives up the rest of its slice.
    pub yield_now: bool,
    pub stats: Stats,
    /// Host clock when the machine started, for the closing statistics.
    t0: u64,
}

/// What one [`step`] did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    /// pid 1 has exited with this status (or the machine deadlocked: -4).
    Done(i32),
    /// Work remains: call again (after letting the host run, if it wants to).
    Busy,
    /// Nothing can run until the host delivers an event or the host clock reaches the time given (`None`: an event).
    Idle(Option<u64>),
}

static KERNEL: Global<Option<Kernel>> = Global::new(None);
static GEN: Global<u64> = Global::new(1);

/// Something a waiting process may care about changed (a pipe, a socket, a child). Wakes every `Wait::Event`.
pub fn bump() {
    *GEN.get() += 1;
}

/// The current event generation, for a process about to wait.
#[must_use]
pub fn generation() -> u64 {
    *GEN.get()
}

/// Two distinct elements of a slice.
fn two_mut<T>(slice: &mut [T], first: usize, second: usize) -> (&mut T, &mut T) {
    debug_assert_ne!(first, second);
    if first < second {
        let (head, tail) = slice.split_at_mut(second);
        (&mut head[first], &mut tail[0])
    } else {
        let (head, tail) = slice.split_at_mut(first);
        (&mut tail[0], &mut head[second])
    }
}

/// Boots the machine and loads `image` as pid 1; [`step`] then runs it.
///
/// Returns 0, or a negative code: -1 no RAM, -2 ABI mismatch, -3 cannot load.
#[must_use]
pub fn start(image: &[u8], args: &[u8], argc: usize) -> i32 {
    fn fail(code: i32, msg: core::fmt::Arguments<'_>) -> i32 {
        host::print(format_args!("[akuma] {msg}\n"));
        code
    }
    let Some(cpu) = Cpu::take(akuma_primitives::addr::PhysAddr::new(0)) else {
        return fail(-2, format_args!("kwemu ABI is not {}", crate::kw::ABI_VERSION));
    };
    let mut kern = Kernel { cpu, tasks: TASKS.get(), pipes: Pipes::new(), cur: 0, active: None, next_pid: 2, yield_now: false, stats: Stats::default(), t0: host::now_ns() };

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
    let (argv, envp) = strings[..n].split_at(argc.min(n));

    let imported = rootfs::mount(host::wall_ns() / 1_000_000_000);
    if *crate::process::TRACE.get() & 1 != 0 {
        host::print(format_args!("[akuma] root file system: {imported} entries, {} inodes\n", disk().used()));
    }
    let Some(space) = AddressSpace::new() else { return fail(-1, format_args!("out of memory")) };
    {
        let init = &mut kern.tasks[0];
        init.state = State::Ready;
        init.pid = 1;
        init.ppid = 0;
        init.space = space;
        let interp = match interp_for(image) {
            Ok(i) => i,
            Err(why) => {
                host::print(format_args!("[akuma] cannot load the image: {why}\n"));
                return -3;
            }
        };
        if let Err(why) = init.load(&mut kern.cpu, image, interp, argv, envp) {
            return fail(-3, format_args!("cannot load the program: {why}"));
        }
        for n in 0..3u8 {
            init.install(Fd::Console(n), 0, false); // stdin, stdout, stderr
        }
    }
    *KERNEL.get() = Some(kern);
    0
}

/// One scheduling pass over the process table: each runnable process gets a slice.
pub fn step() -> Step {
    match KERNEL.get() {
        Some(k) => k.step(),
        None => Step::Done(-1),
    }
}

impl Kernel {
    /// The running process.
    pub fn me(&mut self) -> &mut Process {
        &mut self.tasks[self.cur]
    }

    /// The CPU and the running process, for the calls that edit the page tables.
    pub fn cpu_and_me(&mut self) -> (&mut Cpu, &mut Process) {
        (&mut self.cpu, &mut self.tasks[self.cur])
    }

    fn switch_to(&mut self, i: usize) {
        if self.active != Some(i) {
            self.tasks[i].space.activate(&mut self.cpu);
            self.active = Some(i);
        }
    }

    /// True if slot `i` can run now; a blocked process whose condition holds becomes ready.
    fn wake(&mut self, i: usize) -> bool {
        let ok = match self.tasks[i].state {
            State::Ready => true,
            State::Blocked(Wait::Child(sel)) => self.has_zombie_child(i, sel) || !self.has_child(i, sel),
            State::Blocked(Wait::Until(at)) => host::now_ns() >= at,
            State::Blocked(Wait::Event { seen, deadline }) => generation() != seen || (deadline != 0 && host::now_ns() >= deadline),
            State::Free | State::Zombie => false,
        };
        if ok {
            self.tasks[i].state = State::Ready;
        }
        ok
    }

    fn is_child_of(&self, parent: usize, j: usize, sel: i32) -> bool {
        let t = &self.tasks[j];
        j != parent && t.state != State::Free && t.ppid == self.tasks[parent].pid && (sel <= 0 || t.pid == sel)
    }

    fn has_child(&self, parent: usize, sel: i32) -> bool {
        (0..NTASK).any(|j| self.is_child_of(parent, j, sel))
    }

    fn has_zombie_child(&self, parent: usize, sel: i32) -> bool {
        (0..NTASK).any(|j| self.is_child_of(parent, j, sel) && self.tasks[j].state == State::Zombie)
    }

    /// One round-robin pass. `Done` once pid 1 has exited.
    fn step(&mut self) -> Step {
        let mut ran = false;
        for i in 0..NTASK {
            if !self.wake(i) {
                continue;
            }
            ran = true;
            self.run_task(i);
            if self.tasks[0].state == State::Zombie {
                let code = self.tasks[0].exit.unwrap_or(0);
                let status = if code < 0 { 128 - code } else { code };
                self.report(status);
                return Step::Done(status);
            }
        }
        if ran {
            return Step::Busy;
        }
        // Nothing can run: wait for the earliest timer, or for the host.
        let (mut next, mut external) = (None::<u64>, false);
        for t in self.tasks.iter() {
            match t.state {
                State::Blocked(Wait::Until(at)) => next = Some(next.map_or(at, |n| n.min(at))),
                State::Blocked(Wait::Event { deadline, .. }) => {
                    if deadline != 0 {
                        next = Some(next.map_or(deadline, |n| n.min(deadline)));
                    }
                    external |= crate::net::open_sockets() > 0;
                }
                _ => {}
            }
        }
        if next.is_some() || external {
            return Step::Idle(next);
        }
        host::print(format_args!("[akuma] deadlock: every process is blocked\n"));
        self.report(-4);
        Step::Done(-4)
    }

    fn report(&self, status: i32) {
        let dt = host::now_ns().saturating_sub(self.t0).max(1);
        host::print(format_args!(
            "[akuma] exit={status} instret={} time={}ms syscalls={} faults={} forks={} execs={} frames={}\n",
            self.cpu.icount(),
            dt / 1_000_000,
            self.stats.syscalls,
            self.stats.faults,
            self.stats.forks,
            self.stats.execs,
            mem::frames_used()
        ));
    }

    /// Runs slot `i` until it blocks, exits or has had its slice.
    fn run_task(&mut self, i: usize) {
        self.cur = i;
        self.switch_to(i);
        let start = self.cpu.icount();
        loop {
            let ev = self.cpu.run(&mut self.tasks[i].regs, SLICE);
            match ev {
                Event::Budget | Event::Interrupt => self.stats.slices += 1,
                Event::Syscall => {
                    self.stats.syscalls += 1;
                    // A syscall is progress: a program that maps, touches and unmaps one page in a loop faults at the
                    // same place every time, and that is not the fault loop this guards against.
                    (self.tasks[i].last_fault, self.tasks[i].repeats) = ((u64::MAX, 0), 0);
                    if *crate::process::TRACE.get() & 1 != 0 {
                        let r = &self.tasks[i].regs;
                        host::print(format_args!("[trace] pid {} syscall {} ({:#x}, {:#x}, {:#x}) pc={:#x}\n", self.tasks[i].pid, r.x[8], r.x[0], r.x[1], r.x[2], r.pc));
                    }
                    syscall::dispatch(self);
                    self.cpu.clear_reservation();
                }
                Event::Fault { addr, access } => {
                    self.stats.faults += 1;
                    let p = &mut self.tasks[i];
                    if *crate::process::TRACE.get() & 1 != 0 {
                        host::print(format_args!("[trace] pid {} fault {access:?} at {addr:#x} pc={:#x}\n", p.pid, p.regs.pc));
                    }
                    let here = (p.regs.pc, addr & !(PAGE - 1));
                    p.repeats = if p.last_fault == here { p.repeats + 1 } else { 0 };
                    p.last_fault = here;
                    if p.repeats > FAULT_LOOP {
                        p.die(SIGSEGV, format_args!("fault loop at 0x{addr:x}"));
                    } else if !p.space.fault(&mut self.cpu, gva(addr), access) {
                        p.die(SIGSEGV, format_args!("segfault ({access:?}) at 0x{addr:x}"));
                    }
                    self.cpu.clear_reservation();
                }
                Event::Illegal { insn } => self.tasks[i].die(SIGILL, format_args!("illegal instruction 0x{insn:x}")),
                Event::Breakpoint { insn } => self.tasks[i].die(SIGTRAP, format_args!("breakpoint 0x{insn:x}")),
                Event::Misaligned { addr } => self.tasks[i].die(SIGBUS, format_args!("misaligned access at 0x{addr:x}")),
                Event::Unknown(k) => self.tasks[i].die(SIGILL, format_args!("unknown kwemu event {k}")),
            }
            if self.tasks[i].exit.is_some() {
                self.exit_task(i);
                return;
            }
            if core::mem::take(&mut self.yield_now) || self.tasks[i].state != State::Ready || self.cpu.icount() - start >= SLICE {
                return;
            }
        }
    }

    // ---- descriptors ----

    /// A descriptor gains a holder (`dup`, `fork`, a new descriptor): every kernel object it names counts one more.
    fn retain_refs(&mut self, f: &Fd) {
        match *f {
            Fd::Pipe { id, write } => self.pipes.clone_ref(id, write),
            Fd::Socket { id } => crate::net::retain(id),
            Fd::Event { id } => crate::eventfd::retain(id),
            _ => {}
        }
        fs::retain(f);
    }

    /// A descriptor loses a holder (`close`, `exit`, `execve`'s sweep, a `dup3` displacement).
    fn release_refs(&mut self, f: &Fd) {
        match *f {
            Fd::Pipe { id, write } => {
                let _ = if write { self.pipes.close_write(id) } else { self.pipes.close_read(id) };
                bump();
            }
            Fd::Socket { id } => crate::net::release(id),
            Fd::Event { id } => crate::eventfd::release(id),
            _ => {}
        }
        fs::release(f);
    }

    /// Puts `f` at the lowest free descriptor `>= min` of slot `i`.
    pub fn install(&mut self, i: usize, f: Fd, min: usize, cloexec: bool) -> Option<usize> {
        let n = self.tasks[i].install(f, min, cloexec)?;
        self.retain_refs(&f);
        Some(n)
    }

    /// Closes descriptor `n` of slot `i`. False if it was not open.
    pub fn close_fd(&mut self, i: usize, n: usize) -> bool {
        let Some(f) = u32::try_from(n).ok().and_then(|n| self.tasks[i].table().close(n)) else { return false };
        self.release_refs(&f);
        true
    }

    /// `dup`, and `fcntl(F_DUPFD*)`: a copy of `fd` at the lowest free descriptor `>= min`.
    pub fn dup(&mut self, fd: u64, min: u64, cloexec: bool) -> u64 {
        let i = self.cur;
        let (Ok(fd), Ok(min)) = (u32::try_from(fd), u32::try_from(min)) else { return neg_errno(EBADF) };
        let mut t = self.tasks[i].table();
        if t.with(fd, |_| ()).is_none() {
            return neg_errno(EBADF);
        }
        if min as usize >= fs::NFD {
            return neg_errno(EINVAL);
        }
        if t.free_below(min, fs::NFD as u32).is_none() {
            return neg_errno(EMFILE);
        }
        let Some(d) = t.dup_min(fd, min, cloexec) else { return neg_errno(EBADF) };
        self.retain_refs(&d.payload);
        u64::from(d.fd)
    }

    /// `dup3(old, new, flags)`.
    pub fn dup3(&mut self, old: u64, new: u64, flags: u64) -> u64 {
        let i = self.cur;
        let (Ok(o), Ok(n)) = (u32::try_from(old), u32::try_from(new)) else { return neg_errno(EBADF) };
        if self.tasks[i].fd(old).is_none() {
            return neg_errno(EBADF);
        }
        if new as usize >= fs::NFD {
            return neg_errno(EINVAL);
        }
        match self.tasks[i].table().dup_to(o, n, flags & u64::from(akuma_syscalls_linux::flags::open::O_CLOEXEC) != 0) {
            Ok(d) => {
                self.retain_refs(&d.payload); // before the release: the same object may be on both sides
                if let Some(old) = d.displaced {
                    self.release_refs(&old);
                }
                new
            }
            Err(akuma_fdtable::DupError::BadFd) => neg_errno(EBADF),
            Err(akuma_fdtable::DupError::SameFd) => neg_errno(EINVAL),
        }
    }

    // ---- process lifecycle ----

    /// Ends slot `i`: closes its files, frees its memory, hands its children to pid 1, becomes a zombie.
    fn exit_task(&mut self, i: usize) {
        for (_, f) in self.tasks[i].table().close_range(0, u32::MAX) {
            self.release_refs(&f);
        }
        disk().release(self.tasks[i].cwd);
        self.tasks[i].cwd = akuma_rootfs::ROOT;
        self.tasks[i].space.destroy();
        if self.active == Some(i) {
            self.active = None;
        }
        self.tasks[i].state = State::Zombie;
        bump();
        let pid = self.tasks[i].pid;
        for (j, t) in self.tasks.iter_mut().enumerate() {
            if j != i && t.ppid == pid && t.state != State::Free {
                if t.state == State::Zombie {
                    t.state = State::Free; // nobody left to wait for it
                } else {
                    t.ppid = 1;
                }
            }
        }
    }

    /// `clone` with the flags of a plain `fork` (`SIGCHLD`, optionally a new stack): the child is an eager copy.
    pub fn fork(&mut self, flags: u64, stack: u64) -> u64 {
        if flags != u64::from(SIGCHLD) {
            host::print(format_args!("[akuma] clone flags {flags:#x} are not supported (fork only)\n"));
            return neg_errno(ENOSYS);
        }
        let cur = self.cur;
        let Some(ci) = (0..NTASK).find(|j| self.tasks[*j].state == State::Free) else { return neg_errno(EAGAIN) };
        let Some(space) = self.tasks[cur].space.fork() else { return neg_errno(ENOMEM) };
        let pid = self.next_pid;
        self.next_pid += 1;
        {
            let (p, c) = two_mut(&mut *self.tasks, cur, ci);
            c.state = State::Ready;
            c.pid = pid;
            c.ppid = p.pid;
            c.space = space;
            c.regs = p.regs;
            c.regs.x[0] = 0;
            if stack != 0 {
                c.regs.sp = stack;
            }
            c.layout = p.layout;
            c.exit = None;
            let forked = p.table().fork_copy(|_| true);
            (c.names, c.cloexec, c.nonblock) = (forked.names, forked.cloexec, forked.nonblock);
            c.cwd = p.cwd;
            c.umask = p.umask;
            disk().hold(c.cwd);
            c.rng = p.rng ^ (pid as u64).wrapping_mul(0x9e37_79b9);
            c.sleep_until = 0;
            c.last_fault = (u64::MAX, 0);
            c.repeats = 0;
            let info = c.info_page();
            let _ = c.space.poke(gva(PROCESS_INFO_ADDR), &info);
        }
        let held: alloc::vec::Vec<Fd> = self.tasks[ci].names.values().copied().collect();
        for f in &held {
            self.retain_refs(f);
        }
        self.stats.forks += 1;
        pid as u64
    }

    /// `kill(pid, sig)`. There are no handlers or masks: a signal either has a default action that ignores it, or
    /// ends the target.
    pub fn kill(&mut self, pid: u64, sig: u64) -> u64 {
        let Some(j) = (0..NTASK).find(|j| self.tasks[*j].pid == pid as i32 && matches!(self.tasks[*j].state, State::Ready | State::Blocked(_))) else {
            return neg_errno(ESRCH);
        };
        if sig > 64 {
            return neg_errno(EINVAL);
        }
        // 0 probes; SIGCHLD, SIGCONT, SIGURG and SIGWINCH are ignored unless caught.
        if matches!(sig, 0 | 17 | 18 | 23 | 28) {
            return 0;
        }
        self.tasks[j].die(sig as i32, format_args!("killed by signal {sig}"));
        if j != self.cur {
            self.exit_task(j);
        }
        0
    }

    /// `wait4(pid, status, options)`: reaps a zombie child, or blocks until there is one.
    #[allow(clippy::cast_possible_wrap, clippy::cast_possible_truncation)] // `pid` is a C `int` in a 64-bit register
    pub fn wait4(&mut self, pid: u64, status: u64, options: u64) -> u64 {
        let cur = self.cur;
        let sel = pid as i32;
        let sel = if sel > 0 { sel } else { -1 };
        if !self.has_child(cur, sel) {
            return neg_errno(ECHILD);
        }
        if let Some(j) = (0..NTASK).find(|j| self.is_child_of(cur, *j, sel) && self.tasks[*j].state == State::Zombie) {
            let t = &self.tasks[j];
            let word = wait_status(t.exit.unwrap_or(0));
            let cpid = t.pid;
            if status != 0 && !self.tasks[cur].space.copy_out(gva(status), &word.to_le_bytes()) {
                return neg_errno(EFAULT);
            }
            self.tasks[j].state = State::Free;
            return cpid as u64;
        }
        if options & WNOHANG as u64 != 0 {
            return 0;
        }
        self.tasks[cur].state = State::Blocked(Wait::Child(sel));
        0
    }

    /// `execve(path, argv, envp)` from the root file system. On failure nothing changed.
    /// The running call cannot finish until something changes (a pipe, a socket, a child): block until the event
    /// generation moves, then restart.
    pub fn block_until_change(&mut self) {
        self.me().state = State::Blocked(Wait::Event { seen: generation(), deadline: 0 });
    }

    pub fn execve(&mut self, path: u64, argv: u64, envp: u64) -> u64 {
        let i = self.cur;
        let node = match fs::resolve_user(&self.tasks[i], gva(path)) {
            Ok(n) => n,
            Err(e) => return neg_errno(e),
        };
        if disk().kind(node) != Kind::File {
            return neg_errno(EACCES);
        }
        // An image still in the archive is read in place; one written by the guest is gathered into the scratch
        // buffer (the boot image is long since loaded).
        let image: &[u8] = if let Some(bytes) = disk().contiguous(node) {
            bytes
        } else {
            let scratch = crate::image_scratch();
            let len = usize::try_from(disk().get(node).size).unwrap_or(usize::MAX);
            if len > scratch.len() {
                return neg_errno(ENOEXEC);
            }
            let got = disk().read(node, 0, &mut scratch[..len]);
            &scratch[..got]
        };

        // The strings are copied out of the old image before it goes.
        let mut scratch = EXEC_BUF.get().as_mut_slice();
        // The scratch limit counts payload only. Reserve stack overhead for every slot.
        let mut budget = Budget::new(MAX_STRINGS, scratch.len(), scratch.len() + MAX_STRINGS * string_cost(0));
        let mut strings = [""; MAX_STRINGS];
        let (mut argc, mut invalid_utf8) = (0, false);
        for (vec, is_argv) in [(argv, true), (envp, false)] {
            // A null vector (`envp` may be) is empty.
            for k in 0..if vec == 0 { 0 } else { MAX_STRINGS as u64 + 1 } {
                let Some(ptr) = self.tasks[i].space.get_u64(gva(vec + 8 * k)) else { return neg_errno(EFAULT) };
                if ptr == 0 {
                    break;
                }
                let Some(len) = self.tasks[i].space.copy_in_cstr(gva(ptr), scratch) else { return neg_errno(E2BIG) };
                let index = budget.strings();
                if budget.charge(len).is_err() {
                    return neg_errno(E2BIG);
                }
                let (bytes, rest) = scratch.split_at_mut(len);
                scratch = rest;
                match core::str::from_utf8(bytes) {
                    Ok(arg) => strings[index] = arg,
                    Err(_) => invalid_utf8 = true,
                }
            }
            if is_argv {
                argc = budget.strings();
            }
        }
        if invalid_utf8 { return neg_errno(EINVAL) }
        let (av, ev) = strings[..budget.strings()].split_at(argc);

        let Some(fresh) = AddressSpace::new() else { return neg_errno(ENOMEM) };
        let interp = match interp_for(image) {
            Ok(i) => i,
            Err(why) => {
                host::print(format_args!("[akuma] execve: {why}\n"));
                return neg_errno(ENOEXEC);
            }
        };
        let p = &mut self.tasks[i];
        let saved = (p.layout, p.regs);
        let mut old = core::mem::replace(&mut p.space, fresh);
        p.layout.reset_for_exec();
        p.regs = Regs::ZERO;
        if let Err(why) = p.load(&mut self.cpu, image, interp, av, ev) {
            host::print(format_args!("[akuma] execve: {why}\n"));
            p.space.destroy();
            p.space = old;
            (p.layout, p.regs) = saved;
            return neg_errno(ENOEXEC);
        }
        old.destroy();
        self.active = None;
        self.switch_to(i);
        for (_, f) in self.tasks[i].table().sweep_cloexec() {
            self.release_refs(&f);
        }
        self.stats.execs += 1;
        0
    }
}

/// The interpreter a dynamically linked `image` names (`PT_INTERP`), read from the root filesystem: in place if it is still in
/// the boot archive, else gathered into the interpreter scratch buffer. `None` for a static image.
fn interp_for(image: &[u8]) -> Result<Option<&'static [u8]>, &'static str> {
    let path = match akuma_elf_exec::interp_path(image) {
        Ok(Some(p)) => p,
        Ok(None) => return Ok(None),
        Err(_) => return Err("malformed ELF"),
    };
    let path = path.strip_suffix(&[0]).unwrap_or(path);
    let ino = disk().resolve(akuma_rootfs::ROOT, path, true).map_err(|_| "the interpreter is not in the file system")?;
    if disk().kind(ino) != Kind::File {
        return Err("the interpreter is not a file");
    }
    if let Some(bytes) = disk().contiguous(ino) {
        return Ok(Some(bytes));
    }
    let scratch = crate::interp_scratch();
    let len = usize::try_from(disk().get(ino).size).unwrap_or(usize::MAX);
    if len > scratch.len() {
        return Err("the interpreter is too large");
    }
    let got = disk().read(ino, 0, &mut scratch[..len]);
    Ok(Some(&scratch[..got]))
}
