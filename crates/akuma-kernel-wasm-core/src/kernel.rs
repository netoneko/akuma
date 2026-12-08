// SPDX-License-Identifier: BSD-2-Clause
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
//! Threads (`clone(CLONE_VM | CLONE_THREAD ..)`) are slots of one group sharing a holder's process fields
//! ([`Process`]'s comment); [`Kernel::run_task`] moves those fields into a thread before it runs it.

use akuma_primitives::errno::{
    E2BIG, EACCES, EAGAIN, EBADF, ECHILD, EFAULT, EINVAL, EMFILE, ENOEXEC, ENOMEM, ENOSYS, ESRCH, neg_errno,
};
use crate::fs::{self, Fd};
use crate::host;
use crate::machine::{Cpu, Event, Regs};
use crate::mem::{self, Global, PAGE};
use crate::pipe::Pipes;
use crate::process::{Process, SIGBUS, SIGILL, SIGSEGV, SIGTRAP, State, Wait, gva};
use crate::rootfs::{self, disk};
use akuma_rootfs::Kind;
use akuma_mmu::sv48::UserAddressSpace;
use crate::syscall;

use akuma_syscalls_linux::{proc::{clone_flags::{CLONE_VFORK, CLONE_VM}, wait_options::WNOHANG}, signal::SIGCHLD};
use akuma_syscalls_proc::{exec::{Budget, string_cost}, exit::wait_status};

pub const NTASK: usize = 16;
/// Instructions a process runs before the next one gets the CPU.
const SLICE: u64 = 2_000_000;
/// Consecutive faults at one place before the loop calls it a fault loop. A first touch is legitimately three:
/// populate, accessed, dirty.
const FAULT_LOOP: u32 = 8;
const MAX_STRINGS: usize = 256;

/// The process table: lent to the one [`Kernel`] for the program's life.
static TASKS: crate::mem::TakeOnce<[Process; NTASK]> = crate::mem::TakeOnce::new([Process::EMPTY; NTASK]);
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
    pub cpu: &'static mut dyn Cpu,
    pub tasks: &'static mut [Process; NTASK],
    pub pipes: Pipes,
    /// The slot of the process that is running (or was last).
    pub cur: usize,
    /// The slot whose address space the CPU walks.
    active: Option<usize>,
    next_pid: i32,
    /// Set by `sched_yield`: the running process gives up the rest of its slice.
    pub yield_now: bool,
    /// Host time the running slice started, so CPU time read mid-slice (`/proc`) includes it.
    pub slice_start: u64,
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

/// Boots the machine and loads `image` as pid 1; [`step`] then runs it.
///
/// Returns 0, or a negative code: -1 no RAM, -3 cannot load.
#[must_use]
pub fn start(cpu: &'static mut dyn Cpu, image: &[u8], args: &[u8], argc: usize) -> i32 {
    fn fail(code: i32, msg: core::fmt::Arguments<'_>) -> i32 {
        host::print(format_args!("[akuma] {msg}\n"));
        code
    }
    let Some(tasks) = TASKS.take() else { return fail(-3, format_args!("the kernel was started twice")) };
    let kern = Kernel { cpu, tasks, pipes: Pipes::new(), cur: 0, active: None, next_pid: 2, yield_now: false, slice_start: 0, stats: Stats::default(), t0: host::now_ns() };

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

    // The boot banner: what `dmesg` shows first (and the console too, unless the host asked for quiet).
    host::print(format_args!(
        "Akuma {} ({}-{}), the wasm64 kernel: aarch64 EL0 on kwemu, {} MiB RAM\n",
        env!("AKUMA_KERNEL_VERSION"),
        env!("AKUMA_GIT_SHA"),
        env!("AKUMA_BUILD_PROFILE"),
        crate::mem::frames_total() * 4096 / (1024 * 1024),
    ));
    let imported = rootfs::mount(host::wall_ns() / 1_000_000_000);
    host::print(format_args!("[akuma] root file system: {imported} entries, {} inodes\n", disk().used()));
    let Some(space) = UserAddressSpace::new() else { return fail(-1, format_args!("out of memory")) };
    {
        let init = &mut kern.tasks[0];
        init.state = State::Ready;
        init.pid = 1;
        init.tid = 1;
        init.holder = true;
        init.ppid = 0;
        init.space = space;
        let mut interp_buf = crate::interp_scratch();
        let interp = match interp_for(image, &mut interp_buf[..]) {
            Ok(i) => i,
            Err(why) => {
                host::print(format_args!("[akuma] cannot load the image: {why}\n"));
                return -3;
            }
        };
        init.set_cmdline(argv);
        if let Err(why) = init.load(&mut *kern.cpu, image, interp, argv, envp) {
            return fail(-3, format_args!("cannot load the program: {why}"));
        }
        for n in 0..3u8 {
            init.install(Fd::Console(n), 0, false); // stdin, stdout, stderr
        }
    }
    *KERNEL.get() = Some(kern);
    0
}

/// Runs `f` on the machine, once [`start`] has booted it (for the host's input exports). `None` before then.
pub fn with<R>(f: impl FnOnce(&mut Kernel) -> R) -> Option<R> {
    KERNEL.get().as_mut().map(f)
}

/// One scheduling pass over the process table: each runnable process gets a slice.
pub fn step() -> Step {
    match KERNEL.get().as_mut() {
        Some(k) => k.step(),
        None => Step::Done(-1),
    }
}

impl Kernel {
    /// Slot `i`'s CPU time so far, the running slice included.
    #[must_use]
    pub fn cpu_ns(&self, i: usize) -> u64 {
        let running = if i == self.cur { host::now_ns().saturating_sub(self.slice_start) } else { 0 };
        self.tasks[i].cpu_ns + running
    }

    /// The running process.
    pub fn me(&mut self) -> &mut Process {
        &mut self.tasks[self.cur]
    }

    /// The CPU and the running process, for the calls that edit the page tables.
    pub fn cpu_and_me(&mut self) -> (&mut dyn Cpu, &mut Process) {
        (&mut *self.cpu, &mut self.tasks[self.cur])
    }

    /// The slot holding the process fields of slot `i`'s thread group (`i` itself unless it is a thread that is not
    /// running).
    #[must_use]
    pub fn holder(&self, i: usize) -> usize {
        if self.tasks[i].holder {
            return i;
        }
        let pid = self.tasks[i].pid;
        (0..NTASK).find(|&j| self.tasks[j].holder && self.tasks[j].pid == pid && self.tasks[j].state != State::Free).unwrap_or(i)
    }

    /// The live slots of slot `i`'s thread group, `i` included.
    fn members(&self, i: usize) -> impl Iterator<Item = usize> + '_ {
        let pid = self.tasks[i].pid;
        (0..NTASK).filter(move |&j| self.tasks[j].pid == pid && matches!(self.tasks[j].state, State::Ready | State::Blocked(_)))
    }

    /// Moves the process fields of slot `i`'s group into `i` (a no-op for the holder).
    fn take_shared(&mut self, i: usize) {
        let h = self.holder(i);
        if h == i {
            return;
        }
        let (a, b) = if h < i {
            let (lo, hi) = self.tasks.split_at_mut(i);
            (&mut lo[h], &mut hi[0])
        } else {
            let (lo, hi) = self.tasks.split_at_mut(h);
            (&mut lo[i], &mut hi[0])
        };
        Process::swap_shared(a, b);
        if self.active == Some(h) {
            self.active = Some(i); // the same page tables, now in slot `i`
        }
    }

    fn switch_to(&mut self, i: usize) {
        if self.active != Some(i) {
            self.tasks[i].space.activate(&mut *self.cpu);
            self.active = Some(i);
        }
    }

    /// True if slot `i` can run now; a blocked process whose condition holds becomes ready.
    fn wake(&mut self, i: usize) -> bool {
        if matches!(self.tasks[i].state, State::Blocked(_)) && crate::signal::deliverable(&self.tasks[i]) {
            if matches!(self.tasks[i].state, State::Blocked(Wait::Futex { .. })) {
                crate::futex::forget(i);
            }
            self.tasks[i].interrupted = true;
            self.tasks[i].state = State::Ready;
            return true;
        }
        let ok = match self.tasks[i].state {
            State::Ready => true,
            State::Blocked(Wait::Child(sel)) => {
                let (any, zombie) = self.children(i, sel);
                zombie.is_some() || !any
            }
            State::Blocked(Wait::Until(at)) => host::now_ns() >= at,
            State::Blocked(Wait::Futex { deadline }) => {
                let expired = deadline != 0 && host::now_ns() >= deadline;
                if expired {
                    crate::futex::forget(i);
                }
                expired
            }
            State::Blocked(Wait::Event { seen, deadline }) => generation() != seen || (deadline != 0 && host::now_ns() >= deadline),
            State::Blocked(Wait::Signal) | State::Free | State::Zombie => false,
        };
        if ok {
            self.tasks[i].state = State::Ready;
        }
        ok
    }

    fn is_child_of(&self, parent: usize, j: usize, sel: i32) -> bool {
        let t = &self.tasks[j];
        // One entry per child process: its holder (a thread group's other slots are not children).
        j != parent && t.holder && t.state != State::Free && t.ppid == self.tasks[parent].pid && (sel <= 0 || t.pid == sel)
    }

    fn children(&self, parent: usize, sel: i32) -> (bool, Option<usize>) {
        let mut any = false;
        for j in (0..NTASK).filter(|&j| self.is_child_of(parent, j, sel)) {
            any = true;
            if self.tasks[j].state == State::Zombie {
                return (true, Some(j));
            }
        }
        (any, None)
    }

    /// One round-robin pass. `Done` once pid 1 has exited.
    fn step(&mut self) -> Step {
        let mut ran = false;
        crate::signal::fire_alarms(self);
        for i in 0..NTASK {
            // Checked before each slice too: a terminal signal ends pid 1 between steps.
            if let Some(done) = self.init_done() {
                return done;
            }
            if !self.wake(i) {
                continue;
            }
            ran = true;
            self.slice_start = host::now_ns();
            self.run_task(i);
            self.tasks[i].cpu_ns += host::now_ns().saturating_sub(self.slice_start);
        }
        if let Some(done) = self.init_done() {
            return done;
        }
        if ran {
            return Step::Busy;
        }
        // Nothing can run: wait for the earliest timer, or for the host.
        let (mut next, mut external) = (crate::signal::next_alarm(self), false);
        for t in self.tasks.iter() {
            match t.state {
                State::Blocked(Wait::Until(at)) => next = Some(next.map_or(at, |n| n.min(at))),
                State::Blocked(Wait::Futex { deadline }) if deadline != 0 => next = Some(next.map_or(deadline, |n| n.min(deadline))),
                State::Blocked(Wait::Signal) => external |= crate::net::open_sockets() > 0 || crate::tty::attached(),
                State::Blocked(Wait::Event { deadline, .. }) => {
                    if deadline != 0 {
                        next = Some(next.map_or(deadline, |n| n.min(deadline)));
                    }
                    external |= crate::net::open_sockets() > 0 || crate::tty::attached();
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

    /// `Done` once pid 1 has exited.
    fn init_done(&self) -> Option<Step> {
        // pid 1's zombie is in whichever of its slots ran last (a thread may end the process).
        let init = self.tasks.iter().find(|t| t.pid == 1 && t.state == State::Zombie)?;
        let code = init.exit.unwrap_or(0);
        let status = if code < 0 { 128 - code } else { code };
        self.report(status);
        Some(Step::Done(status))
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
        self.take_shared(i);
        self.switch_to(i);
        // An exclusive monitor belongs to the thread that set it: another slot's `stxr` must not succeed on it.
        self.cpu.clear_reservation();
        let start = self.cpu.icount();
        loop {
            // Every return to user mode: pending signals act first (`crate::signal`).
            crate::signal::deliver(self, i);
            if self.tasks[i].exit.is_some() {
                self.end(i);
                return;
            }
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
                    } else if !p.space.fault(&mut *self.cpu, gva(addr), access) {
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
                self.end(i);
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

    /// Slot `i` (running, so the holder) has an exit status: a thread's own `exit` ends the thread while others of
    /// its group live, anything else (`exit_group`, a fatal signal, the last thread) ends the process.
    fn end(&mut self, i: usize) {
        let other = self.members(i).find(|&j| j != i);
        match other {
            Some(m) if self.tasks[i].thread_exit => self.exit_thread(i, m),
            _ => {
                let pid = self.tasks[i].pid;
                for (j, t) in self.tasks.iter_mut().enumerate() {
                    if j != i && t.pid == pid && t.state != State::Free {
                        crate::futex::forget(j);
                        *t = Process::EMPTY;
                    }
                }
                crate::futex::forget(i);
                self.exit_task(i);
            }
        }
    }

    /// Ends thread slot `i`, handing the process fields to `heir`: `CLONE_CHILD_CLEARTID`'s zero and wake, then the
    /// slot is free (a thread leaves no zombie).
    fn exit_thread(&mut self, i: usize, heir: usize) {
        let ctid = self.tasks[i].clear_tid;
        if ctid != 0 && self.tasks[i].space.copy_out(gva(ctid), &0u32.to_le_bytes()) {
            let tgid = self.tasks[i].pid;
            crate::futex::wake_one(self, tgid, ctid);
        }
        crate::futex::forget(i);
        let (a, b) = if heir < i {
            let (lo, hi) = self.tasks.split_at_mut(i);
            (&mut hi[0], &mut lo[heir])
        } else {
            let (lo, hi) = self.tasks.split_at_mut(heir);
            (&mut lo[i], &mut hi[0])
        };
        Process::swap_shared(a, b);
        if self.active == Some(i) {
            self.active = Some(heir);
        }
        self.tasks[i] = Process::EMPTY;
        bump();
    }

    /// Ends slot `i`: closes its files, frees its memory, hands its children to pid 1, becomes a zombie.
    fn exit_task(&mut self, i: usize) {
        for (_, f) in self.tasks[i].table().close_range(0, u32::MAX) {
            self.release_refs(&f);
        }
        disk().release(self.tasks[i].cwd);
        self.tasks[i].cwd = akuma_rootfs::ROOT;
        self.tasks[i].space = UserAddressSpace::EMPTY;
        if self.active == Some(i) {
            self.active = None;
        }
        self.tasks[i].state = State::Zombie;
        bump();
        let pid = self.tasks[i].pid;
        let ppid = self.tasks[i].ppid;
        if let Some(parent) = (0..NTASK).find(|&j| j != i && self.tasks[j].pid == ppid && self.tasks[j].holder) {
            self.post_process(parent, u64::from(SIGCHLD), true);
        }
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

    /// `clone(flags, stack, parent_tid, tls, child_tid)`, as `akuma_syscalls_proc::clone::decode` reads the flags:
    /// a thread ([`Kernel::clone_thread`]), or a process: a plain `fork` (`SIGCHLD`, optionally a new stack) or
    /// musl's `posix_spawn` child (`CLONE_VM | CLONE_VFORK | SIGCHLD` on a new stack), both an eager copy entering on
    /// `stack` when it is non-zero (the spawn child only calls `execve` or `_exit`, and its parent waits on musl's
    /// close-on-exec pipe, not on vfork's suspension). Other flags are `ENOSYS`.
    pub fn clone(&mut self, a: [u64; 6]) -> u64 {
        use akuma_syscalls_proc::clone::{Kind as Clone, decode};
        let [flags, stack, ptid, tls, ctid, _] = a;
        match decode(flags, stack) {
            Ok(Clone::Thread) => return self.clone_thread(flags, stack, ptid, tls, ctid),
            Err(_) => return neg_errno(EINVAL),
            Ok(_) => {}
        }
        let served = CLONE_VM | CLONE_VFORK | 0xff;
        if flags & 0xff != u64::from(SIGCHLD) || flags & !served != 0 {
            host::print(format_args!("[akuma] clone flags {flags:#x} are not supported\n"));
            return neg_errno(ENOSYS);
        }
        self.fork(stack)
    }

    /// A new thread of the running process: its own slot, tid, registers (`x0` 0, `sp` = `stack`, `tpidr_el0` =
    /// `tls` under `CLONE_SETTLS`) and signal mask; everything else is the group's. The flags musl's
    /// `pthread_create` passes are served; `CLONE_FILES`/`CLONE_FS`/`CLONE_SYSVSEM` are implied (a thread here always
    /// shares them).
    fn clone_thread(&mut self, flags: u64, stack: u64, ptid: u64, tls: u64, ctid: u64) -> u64 {
        use akuma_syscalls_linux::proc::clone_flags::{CLONE_CHILD_CLEARTID, CLONE_CHILD_SETTID, CLONE_PARENT_SETTID, CLONE_SETTLS};
        let cur = self.cur;
        let Some(ci) = (0..NTASK).find(|j| self.tasks[*j].state == State::Free) else { return neg_errno(EAGAIN) };
        let tid = self.next_pid;
        let tid_bytes = tid.to_le_bytes();
        let p = &mut self.tasks[cur];
        if flags & CLONE_PARENT_SETTID != 0 && !p.space.copy_out(gva(ptid), &tid_bytes) {
            return neg_errno(EFAULT);
        }
        if flags & CLONE_CHILD_SETTID != 0 && !p.space.copy_out(gva(ctid), &tid_bytes) {
            return neg_errno(EFAULT);
        }
        self.next_pid += 1;
        let mut regs = p.regs;
        regs.x[0] = 0;
        regs.sp = stack;
        if flags & CLONE_SETTLS != 0 {
            regs.tpidr_el0 = tls;
        }
        let child = Process {
            state: State::Ready,
            pid: p.pid,
            tid,
            ppid: p.ppid,
            holder: false,
            clear_tid: if flags & CLONE_CHILD_CLEARTID != 0 { ctid } else { 0 },
            regs,
            sig_mask: p.sig_mask,
            ..Process::EMPTY
        };
        self.tasks[ci] = child;
        tid as u64
    }

    /// A new process, an eager copy of the running one entering on `stack` when it is non-zero.
    fn fork(&mut self, stack: u64) -> u64 {
        let cur = self.cur;
        let Some(ci) = (0..NTASK).find(|j| self.tasks[*j].state == State::Free) else { return neg_errno(EAGAIN) };
        let Some(space) = self.tasks[cur].space.fork() else { return neg_errno(ENOMEM) };
        let pid = self.next_pid;
        self.next_pid += 1;
        let p = &mut self.tasks[cur];
        let forked = p.table().fork_copy(|_| true);
        let mut regs = p.regs;
        regs.x[0] = 0;
        if stack != 0 {
            regs.sp = stack;
        }
        let child = Process {
            state: State::Ready,
            pid,
            tid: pid,
            holder: true,
            ppid: p.pid,
            space,
            regs,
            layout: p.layout,
            names: forked.names,
            cloexec: forked.cloexec,
            nonblock: forked.nonblock,
            cwd: p.cwd,
            umask: p.umask,
            rng: p.rng ^ (pid as u64).wrapping_mul(0x9e37_79b9),
            sigs: p.sigs,
            sig_mask: p.sig_mask,
            cmdline: p.cmdline,
            cmdline_len: p.cmdline_len,
            exe: p.exe,
            exe_len: p.exe_len,
            ..Process::EMPTY
        };
        disk().hold(child.cwd);
        for f in child.names.values() {
            self.retain_refs(f);
        }
        self.tasks[ci] = child;
        let _ = self.tasks[ci].write_process_info();
        self.stats.forks += 1;
        pid as u64
    }

    /// `kill(pid, sig)`: `pid > 0` one process; 0 and -1 (there is one process group) every live process, -1 without
    /// pid 1 and the caller. A process-directed signal goes to one thread of it ([`Kernel::post_process`]).
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)] // `pid` is a C `int` in a 64-bit register
    pub fn kill(&mut self, pid: u64, sig: u64) -> u64 {
        if sig > 64 {
            return neg_errno(EINVAL);
        }
        let pid = pid as i32;
        let me = self.tasks[self.cur].pid;
        let mut found = false;
        for j in 0..NTASK {
            let t = &self.tasks[j];
            let hit = match pid {
                1.. => t.pid == pid,
                -1 => t.pid != 1 && t.pid != me,
                _ => true,
            };
            if hit && t.holder && matches!(t.state, State::Ready | State::Blocked(_)) {
                found = true;
                self.post_process(j, sig, false);
            }
        }
        if found { 0 } else { neg_errno(ESRCH) }
    }

    /// `tkill(tid, sig)` and `tgkill(tgid, tid, sig)` (`tgid` 0: any): to that one thread.
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)] // C `int`s in 64-bit registers
    pub fn tgkill(&mut self, tgid: u64, tid: u64, sig: u64) -> u64 {
        if sig > 64 || tid as i32 <= 0 {
            return neg_errno(EINVAL);
        }
        let Some(j) = (0..NTASK).find(|&j| {
            let t = &self.tasks[j];
            t.tid == tid as i32 && (tgid == 0 || t.pid == tgid as i32) && matches!(t.state, State::Ready | State::Blocked(_))
        }) else {
            return neg_errno(ESRCH);
        };
        crate::signal::post(self, j, sig, false);
        0
    }

    /// A signal for the process slot `j` belongs to: to one thread of it that does not block it (the holder if all
    /// do), as Linux picks one.
    fn post_process(&mut self, j: usize, sig: u64, from_kernel: bool) {
        let bit = akuma_syscalls_signal::bit(sig);
        let target = self.members(j).find(|&m| self.tasks[m].sig_mask & bit == 0).unwrap_or_else(|| self.holder(j));
        crate::signal::post(self, target, sig, from_kernel);
    }

    /// A terminal signal (`^C`, `^\\`) from the console's line discipline: to every process (the one group).
    pub fn signal_all(&mut self, sig: u64) {
        for j in 0..NTASK {
            if self.tasks[j].holder {
                self.post_process(j, sig, true);
            }
        }
    }

    /// `wait4(pid, status, options)`: reaps a zombie child, or blocks until there is one.
    #[allow(clippy::cast_possible_wrap, clippy::cast_possible_truncation)] // `pid` is a C `int` in a 64-bit register
    pub fn wait4(&mut self, pid: u64, status: u64, options: u64) -> u64 {
        let cur = self.cur;
        let sel = pid as i32;
        let sel = if sel > 0 { sel } else { -1 };
        let (any, zombie) = self.children(cur, sel);
        if !any {
            return neg_errno(ECHILD);
        }
        if let Some(j) = zombie {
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
        let mut image_buf = crate::image_scratch();
        let Some(image) = image_bytes(node, &mut image_buf[..]) else { return neg_errno(ENOEXEC) };

        // The strings are copied out of the old image before it goes.
        let mut exec_buf = EXEC_BUF.get();
        let mut scratch = exec_buf.as_mut_slice();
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

        let Some(fresh) = UserAddressSpace::new() else { return neg_errno(ENOMEM) };
        let mut interp_buf = crate::interp_scratch();
        let interp = match interp_for(image, &mut interp_buf[..]) {
            Ok(i) => i,
            Err(why) => {
                host::print(format_args!("[akuma] execve: {why}\n"));
                return neg_errno(ENOEXEC);
            }
        };
        let p = &mut self.tasks[i];
        let saved = (p.layout, p.regs);
        let old = core::mem::replace(&mut p.space, fresh);
        p.layout.reset_for_exec();
        p.regs = Regs::ZERO;
        if let Err(why) = p.load(&mut *self.cpu, image, interp, av, ev) {
            host::print(format_args!("[akuma] execve: {why}\n"));
            p.space = old;
            (p.layout, p.regs) = saved;
            return neg_errno(ENOEXEC);
        }
        drop(old);
        // The other threads end with the old image; the caller becomes the process's only thread, with its pid as tid.
        for j in 0..NTASK {
            if j != i && self.tasks[j].pid == self.tasks[i].pid && self.tasks[j].state != State::Free {
                crate::futex::forget(j);
                self.tasks[j] = Process::EMPTY;
            }
        }
        self.tasks[i].tid = self.tasks[i].pid;
        self.tasks[i].clear_tid = 0;
        self.tasks[i].sigs.reset_for_exec();
        self.tasks[i].set_cmdline(av);
        // The name as executed (`/bin/cat`, not the `busybox` it links to): what Linux's `comm` is cut from.
        let mut exe = [0u8; 1024];
        if let Some(n) = self.tasks[i].space.copy_in_cstr(gva(path), &mut exe) {
            self.tasks[i].set_exe(&exe[..n]);
        }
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
fn interp_for<'a>(image: &[u8], scratch: &'a mut [u8]) -> Result<Option<&'a [u8]>, &'static str> {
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
    image_bytes(ino, scratch).map(Some).ok_or("the interpreter is too large")
}

/// Borrow an unchanged archive member, or gather a guest-written executable into host scratch.
fn image_bytes(ino: akuma_rootfs::Ino, buffer: &mut [u8]) -> Option<&[u8]> {
    let mut fs = disk();
    if let Some(bytes) = fs.contiguous(ino) {
        return Some(bytes);
    }
    let len = usize::try_from(fs.get(ino).size).ok()?;
    let scratch = buffer.get_mut(..len)?;
    let got = fs.read(ino, 0, scratch);
    Some(&scratch[..got])
}
