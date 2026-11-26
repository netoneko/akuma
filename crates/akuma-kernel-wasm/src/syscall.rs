// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! The syscall dispatcher: Linux aarch64 numbers in `x8`, arguments in `x0..x5`, the result in `x0`.
//!
//! The numbers are `akuma-syscalls-linux::nr`, the same table both Akuma kernels dispatch on. The PoC serves the
//! small set a static musl program needs. None sleeps: there are no kernel stacks, so a call that cannot finish
//! blocks by restart (`dispatch`; the reason Akuma's existing `akuma-syscalls-glue` cannot simply be called from
//! here, `docs/reference/subsystems/wasm.md`). Everything else answers `ENOSYS`, which is what libc expects of a
//! kernel that lacks a call.

use crate::fs::{self, Fd};
use crate::host;
use crate::kernel::Kernel;
use crate::eventfd;
use crate::net;
use crate::pipe;
use crate::poll;
use crate::process::{Process, State, gva, page_up};
use akuma_syscalls_linux::nr;

pub const ENOENT: u64 = 2;
pub const EBADF: u64 = 9;
pub const ENOMEM: u64 = 12;
pub const EFAULT: u64 = 14;
pub const EINVAL: u64 = 22;
pub const ENOTTY: u64 = 25;
pub const ESPIPE: u64 = 29;
pub const ENOSYS: u64 = 38;

const MAP_FIXED: u64 = 0x10;
/// The most an `mmap` may ask for: the slab's size.
const VA_LIMIT: usize = 0x2e_0000_0000;
const MAP_ANONYMOUS: u64 = 0x20;
const MAP_SHARED_TYPE: u64 = 0x3;
const MAP_SHARED: u64 = 0x1;
const PROT_WRITE_BIT: u64 = 0x2;

#[must_use]
pub const fn neg(errno: u64) -> u64 {
    0u64.wrapping_sub(errno)
}

fn is_err(ret: u64) -> bool {
    ret > neg(4096) // the top 4095 values are -errno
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
            k.me().exit = Some(i32::from(a[0] as u8));
            return;
        }
        nr::WRITE => write(k, a[0], a[1], a[2]),
        nr::WRITEV => writev(k, a[0], a[1], a[2]),
        nr::IOCTL => ioctl(k, a[0], a[1], a[2]),
        nr::OPENAT => fs::openat(k.me(), a[0], a[1], a[2], a[3]),
        nr::CLOSE => {
            if k.close_fd(cur, a[0] as usize) {
                0
            } else {
                neg(EBADF)
            }
        }
        nr::READ => read(k, a[0], a[1], a[2]),
        nr::PREAD64 => fs::pread(k.me(), a[0], a[1], a[2], a[3]),
        nr::LSEEK => fs::lseek(k.me(), a[0], a[1], a[2]),
        nr::FSTAT => fs::fstat(k.me(), a[0], a[1]),
        nr::NEWFSTATAT => fs::fstatat(k.me(), a[0], a[1], a[2], a[3]),
        nr::FACCESSAT | nr::FACCESSAT2 => fs::faccessat(k.me(), a[0], a[1]),
        nr::GETDENTS64 => fs::getdents64(k.me(), a[0], a[1], a[2]),
        nr::GETCWD => fs::getcwd(k.me(), a[0], a[1]),
        nr::READLINKAT => fs::readlinkat(k.me(), a[0], a[1], a[2], a[3]),
        nr::PWRITE64 => fs::pwrite(k.me(), a[0], a[1], a[2], a[3]),
        nr::READV => readv(k, a[0], a[1], a[2]),
        nr::FTRUNCATE => fs::ftruncate(k.me(), a[0], a[1]),
        nr::TRUNCATE => fs::truncate(k.me(), a[0], a[1]),
        nr::MKDIRAT => fs::mkdirat(k.me(), a[0], a[1], a[2]),
        nr::UNLINKAT => fs::unlinkat(k.me(), a[0], a[1], a[2]),
        nr::RENAMEAT | nr::RENAMEAT2 => fs::renameat(k.me(), a[0], a[1], a[2], a[3]),
        nr::SYMLINKAT => fs::symlinkat(k.me(), a[0], a[1], a[2]),
        nr::LINKAT => neg(fs::EPERM), // the tmpfs has no hard links
        nr::CHDIR => fs::chdir(k.me(), a[0]),
        nr::FCHDIR => fs::fchdir(k.me(), a[0]),
        nr::FCHMOD => fs::fchmod(k.me(), a[0], a[1]),
        nr::FCHMODAT => fs::fchmodat(k.me(), a[0], a[1], a[2]),
        nr::FCHOWN => fs::fchown(k.me(), a[0], a[1], a[2]),
        nr::FCHOWNAT => fs::fchownat(k.me(), a[0], a[1], a[2], a[3], a[4]),
        nr::UTIMENSAT => fs::utimensat(k.me(), a[0], a[1], a[2], a[3]),
        nr::STATFS => fs::statfs(k.me(), a[1]),
        nr::FSTATFS => fs::statfs(k.me(), a[1]),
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
        nr::CLONE => k.fork(a[0], a[1]),
        nr::WAIT4 => k.wait4(a[0], a[1], a[2]),
        nr::EXECVE => k.execve(a[0], a[1], a[2]),
        nr::SCHED_YIELD => {
            k.yield_now = true;
            0
        }
        nr::FUTEX | nr::SET_ROBUST_LIST | nr::SIGALTSTACK | nr::RT_SIGACTION | nr::RT_SIGPROCMASK | nr::MADVISE => 0,
        nr::NANOSLEEP => poll::nanosleep(k, a[0]),
        nr::CLOCK_NANOSLEEP => poll::clock_nanosleep(k, a[0], a[1], a[2]),
        nr::PPOLL => poll::ppoll(k, a[0], a[1], a[2]),
        nr::PSELECT6 => poll::pselect6(k, a[0], [a[1], a[2], a[3]], a[4]),
        nr::SOCKET => net::socket(k, a[0], a[1], a[2]),
        nr::CONNECT => net::connect(k, a[0], gva(a[1]), a[2]),
        nr::BIND => net::bind(k, a[0], gva(a[1]), a[2]),
        nr::LISTEN | nr::ACCEPT | nr::ACCEPT4 => neg(net::EOPNOTSUPP),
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
        nr::SET_TID_ADDRESS | nr::GETPID | nr::GETTID => k.me().pid as u64,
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
                Err(_) => neg(EINVAL),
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
            if p.space.put_u64(gva(a[1]), ns / 1_000_000_000) && p.space.put_u64(gva(a[1] + 8), ns % 1_000_000_000) { 0 } else { neg(EFAULT) }
        }
        nr::GETRANDOM => getrandom(k.me(), a[0], a[1]),
        nr::SCHED_GETAFFINITY => {
            let mask = akuma_affinity::report(0, 1); // Default affinity, one CPU.
            if a[1] < 8 || !k.me().space.put_u64(gva(a[2]), mask) { neg(EINVAL) } else { 8 }
        }
        nr::UNAME => uname(k.me(), a[0]),
        nr::KILL | nr::TKILL => k.kill(a[0], a[1]),
        nr::TGKILL => k.kill(a[1], a[2]),
        _ => {
            host::print(format_args!("[akuma] unimplemented syscall {n}\n"));
            neg(ENOSYS)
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
        Some(Fd::Pipe { .. }) => neg(EBADF),
        Some(Fd::Socket { .. }) => net::recv(k, fd, buf, len, 0, 0),
        Some(Fd::Dev(dev)) => read_dev(k.me(), u64::from(dev), buf, len),
        Some(Fd::Event { id }) => eventfd::read(k, id, buf, len),
        _ => fs::read(k.me(), fd, buf, len),
    }
}

/// `read` on a device: `/dev/null` is empty, `/dev/zero` zeros, `/dev/urandom` random bytes, `/dev/tty` end of file.
fn read_dev(p: &mut Process, dev: u64, buf: u64, len: u64) -> u64 {
    match dev {
        crate::rootfs::DEV_ZERO => {
            let zeros = [0u8; 256];
            let mut done = 0u64;
            while done < len {
                let n = (len - done).min(zeros.len() as u64) as usize;
                if !p.space.copy_out(gva(buf + done), &zeros[..n]) {
                    return if done > 0 { done } else { neg(EFAULT) };
                }
                done += n as u64;
            }
            len
        }
        crate::rootfs::DEV_RANDOM => getrandom(p, buf, len),
        _ => 0,
    }
}

fn readv(k: &mut Kernel, fd: u64, iov: u64, cnt: u64) -> u64 {
    let mut total = 0u64;
    for i in 0..cnt {
        let p = k.me();
        let (Some(base), Some(len)) = (p.space.get_u64(gva(iov + i * 16)), p.space.get_u64(gva(iov + i * 16 + 8))) else {
            return if total > 0 { total } else { neg(EFAULT) };
        };
        let r = read(k, fd, base, len);
        if matches!(k.me().state, State::Blocked(_)) {
            if total > 0 {
                k.me().state = State::Ready;
                return total;
            }
            return 0;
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

fn fcntl(k: &mut Kernel, fd: u64, cmd: u64, arg: u64) -> u64 {
    const F_DUPFD: u64 = 0;
    const F_GETFD: u64 = 1;
    const F_SETFD: u64 = 2;
    const F_GETFL: u64 = 3;
    const F_SETFL: u64 = 4;
    const F_DUPFD_CLOEXEC: u64 = 1030;
    let p = k.me();
    let Some(f) = p.fd(fd) else { return neg(EBADF) };
    let n = fd as u32; // `p.fd` succeeded, so `fd` fits
    match cmd {
        F_DUPFD | F_DUPFD_CLOEXEC => k.dup(fd, arg, cmd == F_DUPFD_CLOEXEC),
        F_GETFD => u64::from(p.table().is_cloexec(n)),
        F_SETFD => {
            if arg & 1 != 0 {
                p.table().set_cloexec(n);
            } else {
                p.table().clear_cloexec(n);
            }
            0
        }
        F_GETFL => match f {
            Fd::Pipe { write: true, .. } => 1,
            Fd::Socket { id } => 2 | if net::is_nonblock(id) { 0o4000 } else { 0 },
            Fd::Event { id } => 2 | if eventfd::is_nonblock(id) { 0o4000 } else { 0 },
            _ => 0,
        },
        F_SETFL => {
            match f {
                Fd::Socket { id } => net::set_nonblock(id, arg & 0o4000 != 0),
                Fd::Event { id } => eventfd::set_nonblock(id, arg & 0o4000 != 0),
                _ => {}
            }
            0
        }
        _ => 0,
    }
}

fn write(k: &mut Kernel, fd: u64, buf: u64, len: u64) -> u64 {
    match k.me().fd(fd) {
        Some(Fd::Console(n)) => {
            // The bytes go from the user page to the host in place; a bad page ends the write where it is.
            let host_fd = if n == 2 { 2 } else { 1 };
            let mut done = 0u64;
            let ok = k.me().space.read_chunks(gva(buf), len, |bytes| {
                host::write(host_fd, bytes);
                done += bytes.len() as u64;
            });
            if ok || done > 0 { done } else { neg(EFAULT) }
        }
        Some(Fd::Pipe { id, write: true }) => pipe::write(k, id, buf, len),
        Some(Fd::Socket { .. }) => net::send(k, fd, buf, len, 0, 0),
        Some(Fd::Event { id }) => eventfd::write(k, id, buf, len),
        Some(Fd::Dev(_)) => len, // every device swallows writes (the terminal's output is the console's, not this file's)
        Some(Fd::File { .. } | Fd::Dir { .. }) => fs::write(k.me(), fd, buf, len),
        _ => neg(EBADF),
    }
}

fn writev(k: &mut Kernel, fd: u64, iov: u64, cnt: u64) -> u64 {
    let mut total = 0u64;
    for i in 0..cnt {
        let p = k.me();
        let (Some(base), Some(len)) = (p.space.get_u64(gva(iov + i * 16)), p.space.get_u64(gva(iov + i * 16 + 8))) else {
            return if total > 0 { total } else { neg(EFAULT) };
        };
        let r = write(k, fd, base, len);
        if matches!(k.me().state, State::Blocked(_)) {
            if total > 0 {
                k.me().state = State::Ready; // what was written stands; the caller retries the rest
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
    let fixed = flags & MAP_FIXED != 0;
    if akuma_syscalls_mem::mmap::fixed_addr_unaligned_einval(addr as usize, flags as u32) {
        return neg(EINVAL);
    }
    if akuma_syscalls_mem::mmap::len_too_large(len as usize, VA_LIMIT) {
        return neg(ENOMEM);
    }
    if flags & MAP_ANONYMOUS != 0 {
        let (cpu, p) = k.cpu_and_me();
        return match p.mmap_anon(cpu, addr, len, prot, fixed) {
            Ok(va) => va,
            Err(e) => neg(e),
        };
    }
    // A file mapping is a copy made now (`MAP_PRIVATE`; a read-only `MAP_SHARED` looks the same). A writable shared
    // mapping would have to write back, which this kernel does not do.
    let ino = match k.me().fd(fd) {
        Some(Fd::File { ino, .. }) => ino,
        None => return neg(EBADF),
        Some(_) => return neg(19), // ENODEV
    };
    if flags & MAP_SHARED_TYPE == MAP_SHARED && prot & PROT_WRITE_BIT != 0 {
        return neg(EINVAL);
    }
    let (cpu, p) = k.cpu_and_me();
    match p.mmap_file(cpu, addr, len, prot, fixed, ino, off) {
        Ok(va) => va,
        Err(e) => neg(e),
    }
}

/// `ioctl`: a socket answers `FIONBIO` and `FIONREAD`; everything else is not a terminal.
fn ioctl(k: &mut Kernel, fd: u64, cmd: u64, arg: u64) -> u64 {
    if let Some(Fd::Socket { id }) = k.me().fd(fd)
        && let Some(r) = net::ioctl(k, id, cmd, arg)
    {
        return r;
    }
    neg(ENOTTY)
}

/// The time on `clock` in nanoseconds: wall time for the realtime clocks, the host's monotonic clock otherwise.
#[must_use]
pub fn clock_now(clock: u64) -> u64 {
    if matches!(clock, 0 | 5) { host::wall_ns() } else { host::now_ns() }
}

fn getrandom(p: &mut Process, buf: u64, len: u64) -> u64 {
    let mut done = 0u64;
    while done < len {
        let word = p.random().to_le_bytes();
        let n = (len - done).min(8) as usize;
        if !p.space.copy_out(gva(buf + done), &word[..n]) {
            return if done > 0 { done } else { neg(EFAULT) };
        }
        done += n as u64;
    }
    len
}

fn uname(p: &mut Process, buf: u64) -> u64 {
    let mut u = [0u8; 6 * 65];
    for (i, s) in ["Linux", "akuma", "6.12.0-akuma", "#1 wasm64", "aarch64", ""].iter().enumerate() {
        u[i * 65..i * 65 + s.len()].copy_from_slice(s.as_bytes());
    }
    if p.space.copy_out(gva(buf), &u) { 0 } else { neg(EFAULT) }
}

