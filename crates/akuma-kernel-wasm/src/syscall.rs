//! The syscall dispatcher: Linux aarch64 numbers in `x8`, arguments in `x0..x5`, the result in `x0`.
//!
//! The numbers are `akuma-syscalls-linux::nr`, the same table both Akuma kernels dispatch on. The PoC serves the
//! small set a static musl `hello` and the kernel tests need, every one without sleeping: on this machine there is
//! one task and one host loop, so a syscall that would block has nowhere to go (the reason Akuma's existing
//! `akuma-syscalls-glue` cannot simply be called from here; `docs/reference/subsystems/wasm.md`). Everything else
//! answers `ENOSYS`, which is what libc expects of a kernel that lacks a call.

use crate::fs;
use crate::host;
use crate::process::{Process, gva, page_up};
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
const MAP_ANONYMOUS: u64 = 0x20;
const PAGE_MASK: u64 = 4095;

#[must_use]
pub const fn neg(errno: u64) -> u64 {
    0u64.wrapping_sub(errno)
}

fn is_err(ret: u64) -> bool {
    ret > neg(4096) // the top 4095 values are -errno
}

/// Serves the trap `regs` describes and stores the result in `x0`.
pub fn dispatch(p: &mut Process) {
    let n = p.regs.x[8];
    let a: [u64; 6] = [p.regs.x[0], p.regs.x[1], p.regs.x[2], p.regs.x[3], p.regs.x[4], p.regs.x[5]];
    let ret = match n {
        nr::EXIT | nr::EXIT_GROUP => {
            p.exit = Some(i32::from(a[0] as u8));
            return;
        }
        nr::WRITE => write(p, a[0], a[1], a[2]),
        nr::WRITEV => writev(p, a[0], a[1], a[2]),
        nr::IOCTL => neg(ENOTTY),
        nr::OPENAT => fs::openat(p, a[0], a[1], a[2]),
        nr::CLOSE => fs::close(p, a[0]),
        nr::READ => fs::read(p, a[0], a[1], a[2]),
        nr::PREAD64 => fs::pread(p, a[0], a[1], a[2], a[3]),
        nr::LSEEK => fs::lseek(p, a[0], a[1], a[2]),
        nr::FSTAT => fs::fstat(p, a[0], a[1]),
        nr::NEWFSTATAT => fs::fstatat(p, a[0], a[1], a[2], a[3]),
        nr::FACCESSAT => fs::faccessat(p, a[1]),
        nr::GETDENTS64 => fs::getdents64(p, a[0], a[1], a[2]),
        nr::GETCWD => fs::getcwd(p, a[0], a[1]),
        nr::READLINKAT => neg(ENOENT), // no symlinks in the rootfs
        nr::FCNTL => 0,
        nr::FUTEX | nr::SET_ROBUST_LIST | nr::SCHED_YIELD | nr::SIGALTSTACK | nr::RT_SIGACTION | nr::RT_SIGPROCMASK | nr::MADVISE => 0,
        nr::NANOSLEEP => nanosleep(p, a[0]),
        // Akuma's own calls that libakuma's native ABI makes: microseconds since boot, and the TLS base.
        nr::UPTIME => p.now_ns() / 1_000,
        nr::SET_TPIDR_EL0 => {
            p.regs.tpidr_el0 = a[0];
            0
        }
        nr::SET_TID_ADDRESS | nr::GETPID | nr::GETTID => 1,
        nr::GETPPID | nr::GETUID | nr::GETEUID | nr::GETGID | nr::GETEGID => 0,
        nr::BRK => p.set_brk(a[0]),
        nr::MMAP => mmap(p, a),
        nr::MUNMAP => {
            if a[0] & PAGE_MASK != 0 {
                neg(EINVAL)
            } else {
                p.space.unmap(&mut p.cpu, gva(a[0]), gva(a[0].saturating_add(page_up(a[1]))));
                0
            }
        }
        nr::MPROTECT => {
            p.space.protect(&mut p.cpu, gva(a[0]), gva(a[0].saturating_add(page_up(a[1]))), a[2]);
            0
        }
        nr::CLOCK_GETTIME => {
            let ns = p.now_ns();
            if p.space.put_u64(gva(a[1]), ns / 1_000_000_000) && p.space.put_u64(gva(a[1] + 8), ns % 1_000_000_000) { 0 } else { neg(EFAULT) }
        }
        nr::GETRANDOM => getrandom(p, a[0], a[1]),
        nr::UNAME => uname(p, a[0]),
        nr::KILL | nr::TKILL | nr::TGKILL => {
            let sig = if n == nr::TGKILL { a[2] } else { a[1] };
            p.die(sig as i32, format_args!("killed by signal {sig}"));
            return;
        }
        _ => {
            host::print(format_args!("[akuma] unimplemented syscall {n}\n"));
            neg(ENOSYS)
        }
    };
    p.regs.x[0] = ret;
}

fn write(p: &Process, fd: u64, buf: u64, len: u64) -> u64 {
    if fd != 1 && fd != 2 {
        return neg(EBADF);
    }
    // The bytes go from the user page to the host in place; a bad page ends the write where it is.
    let mut done = 0u64;
    let ok = p.space.read_chunks(gva(buf), len, |bytes| {
        host::write(fd as i32, bytes);
        done += bytes.len() as u64;
    });
    if ok || done > 0 { done } else { neg(EFAULT) }
}

fn writev(p: &Process, fd: u64, iov: u64, cnt: u64) -> u64 {
    let mut total = 0u64;
    for i in 0..cnt {
        let (Some(base), Some(len)) = (p.space.get_u64(gva(iov + i * 16)), p.space.get_u64(gva(iov + i * 16 + 8))) else {
            return if total > 0 { total } else { neg(EFAULT) };
        };
        let r = write(p, fd, base, len);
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

fn mmap(p: &mut Process, a: [u64; 6]) -> u64 {
    let (addr, len, prot, flags, fd) = (a[0], a[1], a[2], a[3], a[4]);
    // Anonymous mappings only: there is no file mapping until there is a file system.
    if flags & MAP_ANONYMOUS == 0 || fd != u64::MAX {
        return neg(ENOSYS);
    }
    match p.mmap_anon(addr, len, prot, flags & MAP_FIXED != 0) {
        Ok(va) => va,
        Err(e) => neg(e),
    }
}

/// A task that sleeps on a machine with one task and no timer has nothing to wait for, so the sleep is added to the
/// clock instead: `clock_gettime` and `uptime` read as if the time had passed, and the program does not wait.
fn nanosleep(p: &mut Process, req: u64) -> u64 {
    let (Some(sec), Some(nsec)) = (p.space.get_u64(gva(req)), p.space.get_u64(gva(req + 8))) else { return neg(EFAULT) };
    if nsec >= 1_000_000_000 {
        return neg(EINVAL);
    }
    p.clock_skew_ns = p.clock_skew_ns.saturating_add(sec.saturating_mul(1_000_000_000).saturating_add(nsec));
    0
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

