// SPDX-License-Identifier: BSD-2-Clause
// Copyright (C) 2026 Akuma contributors
//! The syscall dispatcher: Linux aarch64 numbers in `x8`, arguments in `x0..x5`, the result in `x0`.
//!
//! The numbers are `akuma-syscalls-linux::nr`, the same table both Akuma kernels dispatch on. The PoC serves the
//! small set a static musl program needs. None sleeps: there are no kernel stacks, so a call that cannot finish
//! blocks by restart (`dispatch`; the reason Akuma's existing `akuma-syscalls-glue` cannot simply be called from
//! here, `docs/reference/subsystems/wasm.md`). Everything else answers `ENOSYS`, which is what libc expects of a
//! kernel that lacks a call.

use akuma_primitives::errno::{
    EBADF, EFAULT, EINVAL, ENODEV, ENOMEM, ENOSYS, ENOTTY, EOPNOTSUPP, EPERM, Errno, neg_errno,
};
use crate::fs::{self, Fd};
use crate::host;
use crate::kernel::Kernel;
use crate::eventfd;
use crate::net;
use crate::pipe;
use crate::poll;
use crate::process::{Process, State, gva, page_up};
use akuma_primitives::addr::VirtAddr;
use akuma_syscalls_linux::{IoVec, nr};
use akuma_syscalls_linux::flags::{fcntl::*, map::{MAP_ANONYMOUS, MAP_FIXED, MAP_PRIVATE, MAP_SHARED}, open, prot::PROT_WRITE};

/// Which unimplemented syscall numbers have been reported (`dispatch`).
static UNIMPLEMENTED: crate::mem::Global<[u64; 8]> = crate::mem::Global::new([0; 8]);

/// The most an `mmap` may ask for: the slab's size.
const VA_LIMIT: usize = 0x2e_0000_0000;

fn is_err(ret: u64) -> bool {
    Errno::from_negated(ret).is_some()
}

/// Serves the trap the running process's `regs` describes and stores the result in `x0`.
///
/// A call that cannot finish leaves the process blocked instead: `pc` goes back onto the `SVC` and `x0..x5` stay as they were, so the
/// instruction runs again when the scheduler wakes the process (`crate::kernel`).
pub fn dispatch(k: &mut Kernel) {
    let (n, a) = {
        let r = &k.me().regs;
        (r.x[8], [r.x[0], r.x[1], r.x[2], r.x[3], r.x[4], r.x[5]])
    };
    let cur = k.cur;
    let ret = match n {
        nr::EXIT | nr::EXIT_GROUP => {
            use akuma_syscalls_proc::exit::{Scope, scope};
            let p = k.me();
            p.thread_exit = scope(n == nr::EXIT_GROUP, p.tid != p.pid) == Scope::Thread;
            p.exit = Some(i32::from(a[0] as u8));
            return;
        }
        nr::WRITE => write(k, a[0], a[1], a[2]),
        nr::WRITEV => vectored_io(k, a[0], gva(a[1]), a[2], write),
        nr::IOCTL => ioctl(k, a[0], a[1], a[2]),
        nr::OPENAT if let Some(r) = crate::procfs::openat(k, a[0], a[1], a[2]) => r,
        nr::NEWFSTATAT if let Some(r) = crate::procfs::fstatat(k, a[0], a[1], a[2], a[3] & u64::from(akuma_syscalls_linux::flags::at::AT_SYMLINK_NOFOLLOW) != 0) => r,
        nr::FACCESSAT | nr::FACCESSAT2 if let Some(r) = crate::procfs::faccessat(k, a[0], a[1]) => r,
        nr::READLINKAT if let Some(r) = crate::procfs::readlinkat(k, a[0], a[1], a[2], a[3]) => r,
        nr::GETDENTS64 if matches!(k.me().fd(a[0]), Some(Fd::ProcDir { .. })) => crate::procfs::getdents64(k, a[0], a[1], a[2]),
        nr::PREAD64 if matches!(k.me().fd(a[0]), Some(Fd::Proc { .. })) => crate::procfs::read(k, a[0], a[1], a[2], Some(a[3])),
        nr::LSEEK if matches!(k.me().fd(a[0]), Some(Fd::Proc { .. } | Fd::ProcDir { .. })) => crate::procfs::lseek(k, a[0], a[1], a[2]),
        nr::FSTAT if let Some(Fd::Proc { node, .. } | Fd::ProcDir { node, .. }) = k.me().fd(a[0]) => crate::procfs::fstat(k, node, a[1]),
        nr::OPENAT => fs::openat(k.me(), a[0], gva(a[1]), a[2], a[3]).unwrap_or_else(neg_errno),
        nr::CLOSE => {
            if k.close_fd(cur, a[0] as usize) {
                0
            } else {
                neg_errno(EBADF)
            }
        }
        nr::READ => read(k, a[0], a[1], a[2]),
        nr::PREAD64 => fs::file_io(k.me(), a[0], gva(a[1]), a[2], Some(a[3]), false),
        nr::LSEEK => fs::lseek(k.me(), a[0], a[1], a[2]),
        nr::FSTAT => fs::fstat(k.me(), a[0], a[1]),
        nr::NEWFSTATAT => fs::fstatat(k.me(), a[0], a[1], a[2], a[3]),
        nr::FACCESSAT | nr::FACCESSAT2 => fs::faccessat(k.me(), a[0], a[1]),
        nr::GETDENTS64 => fs::getdents64(k.me(), a[0], gva(a[1]), a[2]),
        nr::GETCWD => fs::getcwd(k.me(), a[0], a[1]),
        nr::READLINKAT => fs::readlinkat(k.me(), a[0], a[1], a[2], a[3]),
        nr::PWRITE64 => fs::file_io(k.me(), a[0], gva(a[1]), a[2], Some(a[3]), true),
        nr::READV => vectored_io(k, a[0], gva(a[1]), a[2], read),
        nr::FTRUNCATE => fs::ftruncate(k.me(), a[0], a[1]),
        nr::TRUNCATE => fs::truncate(k.me(), a[0], a[1]),
        nr::MKDIRAT => fs::mkdirat(k.me(), a[0], gva(a[1]), a[2]).unwrap_or_else(neg_errno),
        nr::UNLINKAT => fs::unlinkat(k.me(), a[0], gva(a[1]), a[2]).unwrap_or_else(neg_errno),
        nr::RENAMEAT | nr::RENAMEAT2 => fs::renameat(k.me(), a[0], gva(a[1]), a[2], gva(a[3])).unwrap_or_else(neg_errno),
        nr::SYMLINKAT => fs::symlinkat(k.me(), gva(a[0]), a[1], gva(a[2])).unwrap_or_else(neg_errno),
        nr::LINKAT => neg_errno(EPERM), // the tmpfs has no hard links
        nr::CHDIR => fs::chdir(k.me(), a[0]),
        nr::FCHDIR => fs::fchdir(k.me(), a[0]),
        nr::FCHMOD => fs::fchmod(k.me(), a[0], a[1]).unwrap_or_else(neg_errno),
        nr::FCHMODAT => fs::fchmodat(k.me(), a[0], gva(a[1]), a[2]).unwrap_or_else(neg_errno),
        nr::FCHOWN => fs::fchown(k.me(), a[0], a[1], a[2]).unwrap_or_else(neg_errno),
        nr::FCHOWNAT => fs::fchownat(k.me(), a[0], gva(a[1]), a[2], a[3], a[4]).unwrap_or_else(neg_errno),
        nr::UTIMENSAT => fs::utimensat(k.me(), a[0], gva(a[1]), gva(a[2]), a[3]).unwrap_or_else(neg_errno),
        nr::STATFS | nr::FSTATFS => fs::statfs(k.me(), a[1]),
        nr::FSYNC | nr::FDATASYNC | nr::SYNC | nr::FLOCK | nr::FALLOCATE => 0,
        nr::UMASK => {
            let p = k.me();
            let old = p.umask;
            p.umask = a[0] as u16 & 0o777;
            u64::from(old)
        }
        nr::FCNTL => fcntl(k, a[0], a[1], a[2]),
        nr::PIPE2 => pipe::pipe2(k, a[0], a[1]),
        nr::DUP => k.dup(a[0], 0, false),
        nr::DUP3 => k.dup3(a[0], a[1], a[2]),
        nr::CLONE => k.clone(a),
        nr::WAIT4 => k.wait4(a[0], a[1], a[2]),
        nr::EXECVE => k.execve(a[0], a[1], a[2]),
        nr::SCHED_YIELD => {
            k.yield_now = true;
            0
        }
        nr::FUTEX => crate::futex::futex(k, a),
        nr::SET_ROBUST_LIST | nr::SIGALTSTACK | nr::MADVISE => 0,
        nr::RT_SIGRETURN => {
            // The frame restores every register, `x0` included: nothing is stored over it.
            let p = k.me();
            if !crate::signal::sigreturn(p) {
                let sp = p.regs.sp;
                p.die(11, format_args!("bad signal frame at 0x{sp:x}"));
            }
            return;
        }
        nr::SETITIMER => crate::signal::setitimer(k.me(), a[0], a[1], a[2]),
        nr::GETITIMER => crate::signal::getitimer(k.me(), a[0], a[1]),
        nr::RT_SIGPROCMASK => crate::signal::sigprocmask(k.me(), a[0], a[1], a[2], a[3]),
        nr::RT_SIGPENDING => crate::signal::sigpending(k.me(), a[0]),
        nr::RT_SIGSUSPEND => crate::signal::sigsuspend(k.me(), a[0], a[1]),
        nr::RT_SIGACTION => sigaction(k.me(), a[0], a[1], a[2], a[3]),
        // One session, one process group (`crate::tty`).
        nr::GETPGID | nr::GETSID => 1,
        nr::SETPGID => 0,
        nr::SETSID => neg_errno(EPERM),
        nr::NANOSLEEP => poll::nanosleep(k, a[0]),
        nr::CLOCK_NANOSLEEP => poll::clock_nanosleep(k, a[0], a[1], a[2]),
        nr::PPOLL => poll::ppoll(k, a[0], a[1], a[2]),
        nr::PSELECT6 => poll::pselect6(k, a[0], [a[1], a[2], a[3]], a[4]),
        nr::SOCKET => net::socket(k, a[0], a[1], a[2]),
        nr::CONNECT => net::connect(k, a[0], gva(a[1]), a[2]),
        nr::BIND => net::bind(k, a[0], gva(a[1]), a[2]),
        nr::LISTEN | nr::ACCEPT | nr::ACCEPT4 => neg_errno(EOPNOTSUPP),
        nr::GETSOCKNAME => net::getsockname(k, a[0], gva(a[1]), gva(a[2])),
        nr::GETPEERNAME => net::getpeername(k, a[0], gva(a[1]), gva(a[2])),
        nr::SENDTO => net::send(k, a[0], a[1], a[2], a[4], a[5]),
        nr::RECVFROM => net::recv(k, a[0], a[1], a[2], a[4], a[5]),
        nr::SETSOCKOPT => net::setsockopt(k, a[0]),
        nr::GETSOCKOPT => net::getsockopt(k, a[0], a[1], a[2], a[3], a[4]),
        nr::SHUTDOWN => net::shutdown(k, a[0], a[1]),
        nr::EVENTFD2 => eventfd::create(k, a[0], a[1]),
        nr::SENDMSG => net::sendmsg(k, a[0], a[1]),
        nr::RECVMSG => net::recvmsg(k, a[0], a[1]),
        // Akuma's own calls that libakuma's native ABI makes: microseconds since boot, and the TLS base.
        nr::UPTIME => host::now_ns() / 1_000,
        nr::SET_TPIDR_EL0 => {
            k.me().regs.tpidr_el0 = a[0];
            0
        }
        nr::SET_TID_ADDRESS => {
            let p = k.me();
            p.clear_tid = a[0];
            p.tid as u64
        }
        nr::GETTID => k.me().tid as u64,
        nr::GETPID => k.me().pid as u64,
        nr::GETPPID => k.me().ppid as u64,
        nr::GETUID | nr::GETEUID | nr::GETGID | nr::GETEGID => 0,
        nr::BRK => {
            let (cpu, p) = k.cpu_and_me();
            p.set_brk(cpu, a[0])
        }
        nr::MMAP => mmap(k, a),
        nr::MUNMAP => {
            let (cpu, p) = k.cpu_and_me();
            match p.layout.munmap(a[0], a[1]) {
                Err(_) => neg_errno(EINVAL),
                Ok(slab) => {
                    // Whatever is there goes, in the slab or not; only a slab range returns to the holes.
                    p.space.unmap(cpu, gva(a[0]), gva(a[0].saturating_add(page_up(a[1]))));
                    if let Some((start, end)) = slab {
                        p.layout.release(start, end);
                    }
                    0
                }
            }
        }
        nr::MPROTECT => {
            let (cpu, p) = k.cpu_and_me();
            p.space.protect(cpu, gva(a[0]), gva(a[0].saturating_add(page_up(a[1]))), a[2]);
            0
        }
        nr::CLOCK_GETTIME => {
            let p = k.me();
            let ns = clock_now(a[0]);
            if p.space.put_u64(gva(a[1]), ns / 1_000_000_000) && p.space.put_u64(gva(a[1] + 8), ns % 1_000_000_000) { 0 } else { neg_errno(EFAULT) }
        }
        nr::GETRANDOM => getrandom(k.me(), a[0], a[1]),
        nr::SCHED_GETAFFINITY => {
            let mask = akuma_affinity::report(0, 1); // Default affinity, one CPU.
            if a[1] < 8 || !k.me().space.put_u64(gva(a[2]), mask) { neg_errno(EINVAL) } else { 8 }
        }
        nr::UNAME => uname(k.me(), a[0]),
        nr::SYSLOG => syslog(k.me(), a[0], a[1], a[2]),
        nr::SYSINFO => sysinfo(k, a[0]),
        nr::KILL => k.kill(a[0], a[1]),
        nr::TKILL => k.tgkill(0, a[0], a[1]),
        nr::TGKILL => k.tgkill(a[0], a[1], a[2]),
        _ => {
            // Once per number: a program that falls back (`cat` without `sendfile`) would otherwise fill the console.
            let mut seen = UNIMPLEMENTED.get();
            if n < 512 && seen[n as usize / 64] & (1 << (n % 64)) == 0 {
                seen[n as usize / 64] |= 1 << (n % 64);
                host::print(format_args!("[akuma] unimplemented syscall {n}\n"));
            }
            neg_errno(ENOSYS)
        }
    };
    let p = k.me();
    if matches!(p.state, State::Blocked(_)) {
        p.regs.pc -= 4; // run the SVC again on wake
        return;
    }
    p.regs.x[0] = ret;
}

fn read(k: &mut Kernel, fd: u64, buf: u64, len: u64) -> u64 {
    match k.me().fd(fd) {
        Some(Fd::Pipe { id, write: false }) => pipe::read(k, id, buf, len),
        Some(Fd::Pipe { .. }) => neg_errno(EBADF),
        Some(Fd::Socket { .. }) => net::recv(k, fd, buf, len, 0, 0),
        Some(Fd::Dev(dev)) => read_dev(k.me(), u64::from(dev), buf, len),
        Some(Fd::Event { id }) => eventfd::read(k, id, buf, len),
        Some(Fd::Proc { .. }) => crate::procfs::read(k, fd, buf, len, None),
        Some(Fd::ProcDir { .. }) => neg_errno(akuma_primitives::errno::EISDIR),
        Some(Fd::Console(_)) if crate::tty::attached() => crate::tty::read(k, fd, buf, len),
        Some(Fd::Console(_)) => 0,
        _ => fs::file_io(k.me(), fd, gva(buf), len, None, false),
    }
}

/// `read` on a device: `/dev/null` is empty, `/dev/zero` zeros, `/dev/urandom` random bytes, `/dev/tty` end of file.
fn read_dev(p: &mut Process, dev: u64, buf: u64, len: u64) -> u64 {
    match dev {
        crate::rootfs::DEV_ZERO => akuma_user_walk::transfer_chunks(len, &mut [0; 256], |done, zeros| {
            p.space.copy_out(gva(buf + done), zeros).then_some(zeros.len()).ok_or(EFAULT)
        }).unwrap_or_else(neg_errno),
        crate::rootfs::DEV_RANDOM => getrandom(p, buf, len),
        _ => 0,
    }
}

fn fcntl(k: &mut Kernel, fd: u64, cmd: u64, arg: u64) -> u64 {
    let p = k.me();
    let Some(f) = p.fd(fd) else { return neg_errno(EBADF) };
    let n = fd as u32; // `p.fd` succeeded, so `fd` fits
    let Ok(cmd) = u32::try_from(cmd) else { return 0 };
    match cmd {
        F_DUPFD | F_DUPFD_CLOEXEC => k.dup(fd, arg, cmd == F_DUPFD_CLOEXEC),
        F_GETFD => u64::from(p.table().is_cloexec(n)),
        F_SETFD => {
            if arg & u64::from(FD_CLOEXEC) != 0 {
                p.table().set_cloexec(n);
            } else {
                p.table().clear_cloexec(n);
            }
            0
        }
        F_GETFL => match f {
            Fd::Pipe { write: true, .. } => 1,
            Fd::Console(_) => u64::from(getfl_status(open::O_RDWR, p.table().is_nonblock(n))),
            Fd::Socket { id } => u64::from(getfl_status(open::O_RDWR, net::is_nonblock(id))),
            Fd::Event { id } => u64::from(getfl_status(open::O_RDWR, eventfd::is_nonblock(id))),
            _ => 0,
        },
        F_SETFL => {
            match f {
                Fd::Socket { id } => net::set_nonblock(id, arg & u64::from(open::O_NONBLOCK) != 0),
                Fd::Event { id } => eventfd::set_nonblock(id, arg & u64::from(open::O_NONBLOCK) != 0),
                Fd::Console(_) if arg & u64::from(open::O_NONBLOCK) != 0 => p.table().set_nonblock(n),
                Fd::Console(_) => p.table().clear_nonblock(n),
                _ => {}
            }
            0
        }
        _ => 0,
    }
}

fn write(k: &mut Kernel, fd: u64, buf: u64, len: u64) -> u64 {
    match k.me().fd(fd) {
        Some(Fd::Console(_)) if crate::tty::attached() => crate::tty::write(k, buf, len),
        Some(Fd::Console(n)) => {
            // The bytes go from the user page to the host in place; a bad page ends the write where it is.
            let host_fd = if n == 2 { 2 } else { 1 };
            let mut done = 0u64;
            let ok = k.me().space.read_chunks(gva(buf), len, |bytes| {
                host::write(host_fd, bytes);
                done += bytes.len() as u64;
            });
            if ok || done > 0 { done } else { neg_errno(EFAULT) }
        }
        Some(Fd::Pipe { id, write: true }) => pipe::write(k, id, buf, len),
        Some(Fd::Socket { .. }) => net::send(k, fd, buf, len, 0, 0),
        Some(Fd::Event { id }) => eventfd::write(k, id, buf, len),
        Some(Fd::Dev(_)) => len, // every device swallows writes (the terminal's output is the console's, not this file's)
        Some(Fd::File { .. } | Fd::Dir { .. }) => fs::file_io(k.me(), fd, gva(buf), len, None, true),
        _ => neg_errno(EBADF),
    }
}

fn vectored_io(k: &mut Kernel, fd: u64, iov: VirtAddr, cnt: u64, op: fn(&mut Kernel, u64, u64, u64) -> u64) -> u64 {
    let mut total = 0u64;
    for i in 0..cnt {
        let Some(v) = k.me().space.read_val::<IoVec>(iov + i as usize * size_of::<IoVec>()) else {
            return if total > 0 { total } else { neg_errno(EFAULT) };
        };
        let len = v.iov_len as u64;
        let r = op(k, fd, v.iov_base, len);
        if matches!(k.me().state, State::Blocked(_)) {
            if total > 0 {
                k.me().state = State::Ready; // what was transferred stands; the caller retries the rest
                return total;
            }
            return 0; // blocked before any effect: the whole call restarts
        }
        if is_err(r) {
            return if total > 0 { total } else { r };
        }
        total += r;
        if r < len {
            break;
        }
    }
    total
}

fn mmap(k: &mut Kernel, a: [u64; 6]) -> u64 {
    let [addr, len, prot, flags, fd, off] = a;
    let flags = flags as u32;
    let fixed = flags & MAP_FIXED != 0;
    if akuma_syscalls_mem::mmap::fixed_addr_unaligned_einval(addr as usize, flags) {
        return neg_errno(EINVAL);
    }
    if akuma_syscalls_mem::mmap::len_too_large(len as usize, VA_LIMIT) {
        return neg_errno(ENOMEM);
    }
    if flags & MAP_ANONYMOUS != 0 {
        let (cpu, p) = k.cpu_and_me();
        return match p.mmap_anon(cpu, addr, len, prot, fixed) {
            Ok(va) => va,
            Err(e) => neg_errno(e),
        };
    }
    // A file mapping is a copy made now (`MAP_PRIVATE`; a read-only `MAP_SHARED` looks the same). A writable shared
    // mapping would have to write back, which this kernel does not do.
    let ino = match k.me().fd(fd) {
        Some(Fd::File { ino, .. }) => ino,
        None => return neg_errno(EBADF),
        Some(_) => return neg_errno(ENODEV),
    };
    if flags & (MAP_SHARED | MAP_PRIVATE) == MAP_SHARED && prot & u64::from(PROT_WRITE) != 0 {
        return neg_errno(EINVAL);
    }
    let (cpu, p) = k.cpu_and_me();
    match p.mmap_file(cpu, addr, len, prot, fixed, ino, off) {
        Ok(va) => va,
        Err(e) => neg_errno(e),
    }
}

/// `ioctl`: a socket answers `FIONBIO` and `FIONREAD`, the console the terminal requests (`crate::tty`); everything
/// else is not a terminal.
fn ioctl(k: &mut Kernel, fd: u64, cmd: u64, arg: u64) -> u64 {
    match k.me().fd(fd) {
        Some(Fd::Socket { id }) => net::ioctl(k, id, cmd, arg).unwrap_or(neg_errno(ENOTTY)),
        Some(Fd::Console(_)) => crate::tty::ioctl(k, cmd, arg),
        None => neg_errno(EBADF),
        _ => neg_errno(ENOTTY),
    }
}

/// `rt_sigaction(sig, act, oact, sigsetsize)`: recorded in `akuma_syscalls_signal`'s table (which decides whether a
/// signal ends the process); handlers are never run.
fn sigaction(p: &mut Process, sig: u64, act: u64, oact: u64, size: u64) -> u64 {
    use akuma_syscalls_signal::{SIGACTION_WIRE, SigTable, from_wire, to_wire};
    if SigTable::check(sig, act != 0, size).is_err() {
        return neg_errno(EINVAL);
    }
    let old = if act == 0 {
        p.sigs.get(sig)
    } else {
        let mut w = [0u8; SIGACTION_WIRE];
        if !p.space.copy_in(gva(act), &mut w) {
            return neg_errno(EFAULT);
        }
        p.sigs.replace(sig, from_wire(&w))
    };
    if oact != 0 && !p.space.copy_out(gva(oact), &to_wire(&old)) {
        return neg_errno(EFAULT);
    }
    0
}

/// The time on `clock` in nanoseconds: wall time for the realtime clocks, the host's monotonic clock otherwise.
#[must_use]
pub fn clock_now(clock: u64) -> u64 {
    if matches!(clock, 0 | 5) { host::wall_ns() } else { host::now_ns() }
}

fn getrandom(p: &mut Process, buf: u64, len: u64) -> u64 {
    akuma_user_walk::transfer_chunks(len, &mut [0; 8], |done, bytes| {
        let word = p.random().to_le_bytes();
        p.space.copy_out(gva(buf + done), &word[..bytes.len()]).then_some(bytes.len()).ok_or(EFAULT)
    }).unwrap_or_else(neg_errno)
}

/// `sysinfo`: uptime, RAM in frames of this machine (no swap), the process count. `free` and `uptime` read it.
fn sysinfo(k: &mut Kernel, out: u64) -> u64 {
    let page = crate::mem::PAGE;
    let total = crate::mem::frames_total() * page;
    let info = akuma_syscalls_linux::proc::Sysinfo {
        uptime: i64::try_from(host::now_ns() / 1_000_000_000).unwrap_or(0),
        totalram: total,
        freeram: total.saturating_sub(crate::mem::frames_used() * page),
        procs: k.tasks.iter().filter(|t| matches!(t.state, State::Ready | State::Blocked(_))).count() as u16,
        mem_unit: 1,
        ..Default::default()
    };
    if k.me().space.copy_out(gva(out), akuma_pod::bytes_of(&info)) { 0 } else { neg_errno(EFAULT) }
}

/// `uname`: Akuma's identity, field for field what `akuma-syscalls-glue` answers on the other kernels -
/// `Akuma akuma <release> <build-id> aarch64 (none)`. `release` is the workspace's kernel version and
/// `version` the build id (the commit, plus the profile on a non-release build), both from
/// `akuma-build-identity` (`build.rs`); `machine` is the CPU the programs run on
/// (kwemu is AArch64), not the wasm64 host. One `.rodata` image, one copy out.
static UTSNAME: [u8; 6 * akuma_syscalls_linux::uts::FIELD_LEN] = {
    const N: usize = akuma_syscalls_linux::uts::FIELD_LEN;
    const fn field(mut b: [u8; 6 * N], i: usize, v: &[u8]) -> [u8; 6 * N] {
        let mut j = 0;
        while j < v.len() && j < N - 1 {
            b[i * N + j] = v[j];
            j += 1;
        }
        b
    }
    let b = field([0; 6 * N], 0, b"Akuma");
    let b = field(b, 1, b"akuma");
    let release = if cfg!(feature = "linux-compat") {
        env!("AKUMA_LINUX_COMPAT_RELEASE")
    } else {
        env!("AKUMA_KERNEL_VERSION")
    };
    let b = field(b, 2, release.as_bytes());
    let b = field(b, 3, env!("AKUMA_BUILD_ID").as_bytes());
    let b = field(b, 4, b"aarch64");
    field(b, 5, b"(none)")
};

/// `syslog(2)` (`klogctl`, what `dmesg` calls) over [`host::KLOG`]. Every process is root here, so there is no
/// permission check. Console off/on set and clear quiet ([`host::TRACE_QUIET`]); the other no-op actions are accepted.
fn syslog(p: &mut Process, action: u64, buf: u64, len: u64) -> u64 {
    use akuma_dmesg::Action;
    let Some(action) = Action::decode(action) else { return neg_errno(EINVAL) };
    let mut klog = host::KLOG.get();
    match action {
        Action::ConsoleOff => *crate::process::TRACE.get() |= host::TRACE_QUIET,
        Action::ConsoleOn => *crate::process::TRACE.get() &= !host::TRACE_QUIET,
        _ => {}
    }
    if action.is_noop() {
        return 0;
    }
    match action {
        Action::SizeBuffer => return host::KLOG_CAP as u64,
        Action::SizeUnread => return klog.len() as u64,
        Action::Clear => {
            klog.clear();
            return 0;
        }
        _ => {}
    }
    if buf == 0 || len == 0 {
        return neg_errno(EINVAL);
    }
    // A bounded staging buffer, copied out a chunk at a time until the caller's buffer or the log runs out.
    let mut stage = [0u8; 1024];
    let want = (len as usize).min(klog.len());
    let mut done = 0;
    while done < want {
        let take = (want - done).min(stage.len());
        let n = klog.snapshot_from(done, &mut stage[..take]);
        if n == 0 {
            break;
        }
        if !p.space.copy_out(gva(buf + done as u64), &stage[..n]) {
            return neg_errno(EFAULT);
        }
        done += n;
    }
    if action.clears() {
        klog.clear();
    }
    done as u64
}

fn uname(p: &mut Process, buf: u64) -> u64 {
    if p.space.copy_out(gva(buf), &UTSNAME) { 0 } else { neg_errno(EFAULT) }
}

