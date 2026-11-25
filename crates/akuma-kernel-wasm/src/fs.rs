// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! File syscalls over [`crate::tmpfs`]: a fixed table of 64 descriptors per process, path resolution with symbolic
//! links, a working directory, and the calls that read and change the tree.
//!
//! Every call answers without sleeping and none allocates: a path is copied into a 1 KiB stack buffer, a file is
//! read or written through a 4 KiB stack chunk. Permissions are not enforced (every process is root), `dup` and
//! `fork` copy a file's offset instead of sharing it, and there are no hard links (`link` is `EPERM`).

use crate::process::{Process, gva};
use crate::syscall::{EBADF, EFAULT, EINVAL, ENOENT, ESPIPE, neg};
use crate::tmpfs::{self, Ino, Kind, ROOT};
use akuma_primitives::addr::VirtAddr;
use akuma_syscalls_linux::dirent;
use akuma_syscalls_linux::stat::{Stat, Statfs};

pub const EISDIR: u64 = 21;
pub const ENOTDIR: u64 = 20;
pub const EMFILE: u64 = 24;
pub const EROFS: u64 = 30;
pub const ERANGE: u64 = 34;
pub const ENAMETOOLONG: u64 = 36;
pub const ELOOP: u64 = 40;
pub const EPERM: u64 = 1;
pub const EXDEV: u64 = 18;
pub const EBUSY: u64 = 16;

const PATH_MAX: usize = 1024;
const MAX_LINKS: u32 = 8;
const CHUNK: usize = 4096;
pub const NFD: usize = 64;

const O_ACCMODE: u64 = 3;
const O_CREAT: u64 = 0o100;
const O_EXCL: u64 = 0o200;
const O_TRUNC: u64 = 0o1000;
const O_APPEND: u64 = 0o2000;
const O_DIRECTORY: u64 = 0o40000;
const O_NOFOLLOW: u64 = 0o100000;
pub const O_CLOEXEC: u64 = 0o2000000;
const AT_FDCWD: u64 = 0xffff_ff9c; // -100 as the 32-bit `int` it is
const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const AT_REMOVEDIR: u64 = 0x200;
const AT_EMPTY_PATH: u64 = 0x1000;
const SEEK_SET: u64 = 0;
const SEEK_CUR: u64 = 1;
const SEEK_END: u64 = 2;
const S_IFMT: u32 = 0o170_000;
const S_IFCHR: u32 = 0o020_000;
const S_IFDIR: u32 = 0o040_000;
const S_IFREG: u32 = 0o100_000;
const S_IFLNK: u32 = 0o120_000;
const S_IFIFO: u32 = 0o010_000;
const S_IFSOCK: u32 = 0o140_000;
const TMPFS_MAGIC: i64 = 0x0102_1994;

const FLAG_R: u8 = 1;
const FLAG_W: u8 = 2;
const FLAG_APPEND: u8 = 4;

/// One open descriptor.
#[derive(Clone, Copy)]
pub enum Fd {
    Free,
    /// The console, as the host descriptor `n` writes go to (0 reads as end of file).
    Console(u8),
    /// One end of a pipe.
    Pipe { id: akuma_pipes::PipeId, write: bool },
    /// A socket slot of [`crate::net`].
    Socket { id: u8 },
    File { ino: Ino, pos: u64, flags: u8 },
    /// A directory; `cursor` is the next position of `getdents64`'s stream (0 `.`, 1 `..`, then inode index + 2).
    Dir { ino: Ino, cursor: u32 },
    /// A character device: [`tmpfs::DEV_NULL`], `DEV_ZERO`, `DEV_RANDOM`, `DEV_TTY`.
    Dev(u8),
    /// An `eventfd` of [`crate::eventfd`].
    Event { id: u8 },
}

#[must_use]
pub const fn new_table() -> [Fd; NFD] {
    let mut t = [Fd::Free; NFD];
    t[0] = Fd::Console(0);
    t[1] = Fd::Console(1);
    t[2] = Fd::Console(2);
    t
}

/// A descriptor gains a holder (`dup`, `fork`).
pub fn retain(f: &Fd) {
    if let Fd::File { ino, .. } | Fd::Dir { ino, .. } = *f {
        tmpfs::hold(ino);
    }
}

/// A descriptor loses a holder (`close`, `exit`).
pub fn release(f: &Fd) {
    if let Fd::File { ino, .. } | Fd::Dir { ino, .. } = *f {
        tmpfs::release(ino);
    }
}

fn now() -> u64 {
    crate::host::now_ns() / 1_000_000_000
}

// ---- paths ----

/// Resolves `path` from `start` (or from the root if it begins with `/`). A symbolic link is followed in the
/// middle of a path, and at the end only if `follow_last`.
fn walk(start: Ino, path: &[u8], follow_last: bool, depth: u32) -> Result<Ino, u64> {
    if path.is_empty() {
        return Err(ENOENT);
    }
    let mut cur = if path[0] == b'/' { ROOT } else { start };
    let mut rest = path;
    loop {
        while let Some(r) = rest.strip_prefix(b"/") {
            rest = r;
        }
        if rest.is_empty() {
            return Ok(cur);
        }
        let end = rest.iter().position(|c| *c == b'/').unwrap_or(rest.len());
        let (comp, tail) = rest.split_at(end);
        rest = tail;
        let last = rest.iter().all(|c| *c == b'/');
        match comp {
            b"." => {}
            b".." => cur = tmpfs::get(cur).parent,
            name => {
                if tmpfs::kind(cur) != Kind::Dir {
                    return Err(ENOTDIR);
                }
                let mut child = tmpfs::lookup(cur, name).ok_or(ENOENT)?;
                if tmpfs::kind(child) == Kind::Symlink && (!last || follow_last) {
                    if depth >= MAX_LINKS {
                        return Err(ELOOP);
                    }
                    let mut target = [0u8; 256];
                    let n = tmpfs::read(child, 0, &mut target);
                    child = walk(cur, &target[..n], true, depth + 1)?;
                }
                if !last && tmpfs::kind(child) != Kind::Dir {
                    return Err(ENOTDIR);
                }
                cur = child;
            }
        }
    }
}

/// Resolves an absolute path the kernel itself holds (an ELF's interpreter).
pub fn lookup_abs(path: &[u8]) -> Result<Ino, u64> {
    walk(ROOT, path, true, 0)
}

/// The directory a relative path starts from: the working directory, or the directory descriptor `dirfd`.
fn start_dir(p: &Process, dirfd: u64) -> Result<Ino, u64> {
    if dirfd & 0xffff_ffff == AT_FDCWD {
        return Ok(p.cwd);
    }
    match p.fds.get(dirfd as usize) {
        Some(Fd::Dir { ino, .. }) => Ok(*ino),
        Some(Fd::Free) | None => Err(EBADF),
        Some(_) => Err(ENOTDIR),
    }
}

/// Copies the user path at `at` into `buf`; its length.
fn read_path(p: &Process, at: VirtAddr, buf: &mut [u8; PATH_MAX]) -> Result<usize, u64> {
    match p.space.copy_in_cstr(at, buf) {
        Some(0) => Err(ENOENT),
        Some(n) => Ok(n),
        None => Err(if p.space.get_u64(at).is_none() { EFAULT } else { ENAMETOOLONG }),
    }
}

/// Resolves the user path, returning the inode.
fn resolve(p: &Process, dirfd: u64, path: u64, follow: bool) -> Result<Ino, u64> {
    let mut buf = [0u8; PATH_MAX];
    let n = read_path(p, gva(path), &mut buf)?;
    walk(start_dir(p, dirfd)?, &buf[..n], follow, 0)
}

/// The inode of the user path `path`, followed through symlinks, for the loader.
pub fn resolve_user(p: &Process, path: VirtAddr) -> Result<Ino, u64> {
    let mut buf = [0u8; PATH_MAX];
    let n = read_path(p, path, &mut buf)?;
    walk(p.cwd, &buf[..n], true, 0)
}

/// The directory that holds the last component of `path`, and that component's range in `path`.
fn parent_and_name(p: &Process, dirfd: u64, buf: &[u8]) -> Result<(Ino, usize, usize), u64> {
    let mut end = buf.len();
    while end > 1 && buf[end - 1] == b'/' {
        end -= 1;
    }
    let start = buf[..end].iter().rposition(|c| *c == b'/').map_or(0, |i| i + 1);
    let name = &buf[start..end];
    if name.is_empty() || name == b"." || name == b".." {
        return Err(EEXIST_OR_BUSY);
    }
    let dir = if start == 0 { start_dir(p, dirfd)? } else { walk(start_dir(p, dirfd)?, &buf[..start], true, 0)? };
    if tmpfs::kind(dir) != Kind::Dir {
        return Err(ENOTDIR);
    }
    Ok((dir, start, end))
}

/// What `mkdir("/")`, `unlink(".")` and the like are told: the name exists and cannot be the target.
const EEXIST_OR_BUSY: u64 = tmpfs::EEXIST;

// ---- descriptors ----

fn alloc_fd(p: &mut Process, fd: &Fd, cloexec: bool) -> u64 {
    match p.fds.iter().position(|f| matches!(f, Fd::Free)) {
        Some(i) => {
            retain(fd);
            p.fds[i] = *fd;
            p.cloexec = (p.cloexec & !(1u64 << i)) | (u64::from(cloexec) << i);
            i as u64
        }
        None => neg(EMFILE),
    }
}

#[allow(clippy::many_single_char_names)] // `p`, `n`, `e`, `s`, `i`: a path, its length, an errno, a span, an inode
pub fn openat(p: &mut Process, dirfd: u64, path: u64, flags: u64, mode: u64) -> u64 {
    let mut buf = [0u8; PATH_MAX];
    let n = match read_path(p, gva(path), &mut buf) {
        Ok(n) => n,
        Err(e) => return neg(e),
    };
    let path = &buf[..n];
    let start = match start_dir(p, dirfd) {
        Ok(s) => s,
        Err(e) => return neg(e),
    };
    let follow = flags & O_NOFOLLOW == 0;
    let ino = if flags & O_CREAT != 0 {
        let (dir, s, e) = match parent_and_name(p, dirfd, path) {
            Ok(v) => v,
            Err(e) => return neg(if e == EEXIST_OR_BUSY { EISDIR } else { e }),
        };
        match tmpfs::lookup(dir, &path[s..e]) {
            Some(_) if flags & O_EXCL != 0 => return neg(tmpfs::EEXIST),
            Some(_) => match walk(start, path, follow, 0) {
                Ok(i) => i,
                Err(e) => return neg(e),
            },
            None => match tmpfs::create(dir, &path[s..e], Kind::File, (mode as u16 & 0o7777) & !p.umask, now()) {
                Ok(i) => i,
                Err(e) => return neg(e),
            },
        }
    } else {
        match walk(start, path, follow, 0) {
            Ok(i) => i,
            Err(e) => return neg(e),
        }
    };
    let acc = flags & O_ACCMODE;
    let mut fl = if acc == 1 { FLAG_W } else if acc == 2 { FLAG_R | FLAG_W } else { FLAG_R };
    if flags & O_APPEND != 0 {
        fl |= FLAG_APPEND;
    }
    let cloexec = flags & O_CLOEXEC != 0;
    match tmpfs::kind(ino) {
        Kind::Dir => {
            if fl & FLAG_W != 0 {
                return neg(EISDIR);
            }
            alloc_fd(p, &Fd::Dir { ino, cursor: 0 }, cloexec)
        }
        Kind::Symlink => neg(ELOOP), // only reached with O_NOFOLLOW
        Kind::Char => alloc_fd(p, &Fd::Dev(u8::try_from(tmpfs::get(ino).size).unwrap_or(0)), cloexec),
        _ => {
            if flags & O_DIRECTORY != 0 {
                return neg(ENOTDIR);
            }
            if flags & O_TRUNC != 0
                && fl & FLAG_W != 0
                && let Err(e) = tmpfs::truncate(ino, 0, now())
            {
                return neg(e);
            }
            alloc_fd(p, &Fd::File { ino, pos: 0, flags: fl }, cloexec)
        }
    }
}

fn read_into_user(p: &mut Process, ino: Ino, mut pos: u64, buf: u64, len: u64) -> Result<u64, u64> {
    let mut chunk = [0u8; CHUNK];
    let mut done = 0u64;
    while done < len {
        let want = (len - done).min(CHUNK as u64) as usize;
        let n = tmpfs::read(ino, pos, &mut chunk[..want]);
        if n == 0 {
            break;
        }
        if !p.space.copy_out(gva(buf + done), &chunk[..n]) {
            return if done > 0 { Ok(done) } else { Err(EFAULT) };
        }
        done += n as u64;
        pos += n as u64;
        if n < want {
            break;
        }
    }
    Ok(done)
}

fn write_from_user(p: &Process, ino: Ino, mut pos: u64, buf: u64, len: u64) -> Result<u64, u64> {
    let mut chunk = [0u8; CHUNK];
    let mut done = 0u64;
    while done < len {
        let want = (len - done).min(CHUNK as u64) as usize;
        if !p.space.copy_in(gva(buf + done), &mut chunk[..want]) {
            return if done > 0 { Ok(done) } else { Err(EFAULT) };
        }
        match tmpfs::write(ino, pos, &chunk[..want], now()) {
            Ok(n) => {
                done += n as u64;
                pos += n as u64;
                if n < want {
                    break;
                }
            }
            Err(e) => return if done > 0 { Ok(done) } else { Err(e) },
        }
    }
    Ok(done)
}

pub fn read(p: &mut Process, fd: u64, buf: u64, len: u64) -> u64 {
    match p.fds.get(fd as usize).copied() {
        Some(Fd::Console(_)) => 0, // no input: end of file
        Some(Fd::File { ino, pos, flags }) if flags & FLAG_R != 0 => match read_into_user(p, ino, pos, buf, len) {
            Ok(n) => {
                p.fds[fd as usize] = Fd::File { ino, pos: pos + n, flags };
                n
            }
            Err(e) => neg(e),
        },
        Some(Fd::Dir { .. }) => neg(EISDIR),
        _ => neg(EBADF),
    }
}

pub fn write(p: &mut Process, fd: u64, buf: u64, len: u64) -> u64 {
    let Some(Fd::File { ino, pos, flags }) = p.fds.get(fd as usize).copied() else {
        return neg(if matches!(p.fds.get(fd as usize), Some(Fd::Dir { .. })) { EISDIR } else { EBADF });
    };
    if flags & FLAG_W == 0 {
        return neg(EBADF);
    }
    let at = if flags & FLAG_APPEND != 0 { tmpfs::get(ino).size } else { pos };
    match write_from_user(p, ino, at, buf, len) {
        Ok(n) => {
            p.fds[fd as usize] = Fd::File { ino, pos: at + n, flags };
            n
        }
        Err(e) => neg(e),
    }
}

pub fn pread(p: &mut Process, fd: u64, buf: u64, len: u64, off: u64) -> u64 {
    match p.fds.get(fd as usize).copied() {
        Some(Fd::File { ino, flags, .. }) if flags & FLAG_R != 0 => read_into_user(p, ino, off, buf, len).unwrap_or_else(neg),
        Some(Fd::Console(_) | Fd::Dev(_) | Fd::Pipe { .. } | Fd::Socket { .. } | Fd::Event { .. }) => neg(ESPIPE),
        Some(Fd::Dir { .. }) => neg(EISDIR),
        _ => neg(EBADF),
    }
}

pub fn pwrite(p: &mut Process, fd: u64, buf: u64, len: u64, off: u64) -> u64 {
    match p.fds.get(fd as usize).copied() {
        Some(Fd::File { ino, flags, .. }) if flags & FLAG_W != 0 => write_from_user(p, ino, off, buf, len).unwrap_or_else(neg),
        Some(Fd::Console(_) | Fd::Dev(_) | Fd::Pipe { .. } | Fd::Socket { .. } | Fd::Event { .. }) => neg(ESPIPE),
        Some(Fd::Dir { .. }) => neg(EISDIR),
        _ => neg(EBADF),
    }
}

pub fn lseek(p: &mut Process, fd: u64, off: u64, whence: u64) -> u64 {
    match p.fds.get(fd as usize).copied() {
        Some(Fd::File { ino, pos, flags }) => {
            let base = match whence {
                SEEK_SET => 0,
                SEEK_CUR => pos,
                SEEK_END => tmpfs::get(ino).size,
                _ => return neg(EINVAL),
            };
            // `off` is a signed offset in a u64 register: add it modulo 2^64 and refuse a result "below zero".
            let np = base.wrapping_add(off);
            if np >= 1 << 62 {
                return neg(EINVAL);
            }
            p.fds[fd as usize] = Fd::File { ino, pos: np, flags };
            np
        }
        Some(Fd::Dir { ino, .. }) if whence == SEEK_SET && off == 0 => {
            p.fds[fd as usize] = Fd::Dir { ino, cursor: 0 };
            0
        }
        Some(Fd::Console(_) | Fd::Dev(_) | Fd::Pipe { .. } | Fd::Socket { .. } | Fd::Event { .. }) => neg(ESPIPE),
        Some(Fd::Dir { .. }) => neg(EINVAL),
        _ => neg(EBADF),
    }
}

pub fn ftruncate(p: &mut Process, fd: u64, len: u64) -> u64 {
    match p.fds.get(fd as usize).copied() {
        Some(Fd::File { ino, flags, .. }) if flags & FLAG_W != 0 => tmpfs::truncate(ino, len, now()).map_or_else(neg, |()| 0),
        Some(Fd::Dir { .. }) => neg(EISDIR),
        _ => neg(EBADF),
    }
}

pub fn truncate(p: &mut Process, path: u64, len: u64) -> u64 {
    match resolve(p, AT_FDCWD, path, true) {
        Ok(ino) if tmpfs::kind(ino) == Kind::File => tmpfs::truncate(ino, len, now()).map_or_else(neg, |()| 0),
        Ok(_) => neg(EISDIR),
        Err(e) => neg(e),
    }
}

// ---- stat ----

fn stat_of(ino: Ino) -> Stat {
    let n = tmpfs::get(ino);
    let (bits, size, nlink) = match n.kind {
        Kind::File => (S_IFREG, n.size, 1),
        Kind::Dir => (S_IFDIR, 4096, 2),
        Kind::Symlink => (S_IFLNK, n.size, 1),
        Kind::Char => (S_IFCHR, 0, 1),
        Kind::Free => (0, 0, 0),
    };
    let t = i64::try_from(n.mtime).unwrap_or(0);
    Stat {
        st_dev: 1,
        st_ino: u64::from(ino) + 1,
        st_mode: bits | u32::from(n.mode),
        st_nlink: nlink,
        st_uid: n.uid,
        st_gid: n.gid,
        st_size: i64::try_from(size).unwrap_or(i64::MAX),
        st_blksize: 4096,
        st_blocks: i64::try_from(size.div_ceil(512)).unwrap_or(i64::MAX),
        st_atime: t,
        st_mtime: t,
        st_ctime: t,
        ..Stat::default()
    }
}

fn put_stat(p: &mut Process, st: &Stat, out: u64) -> u64 {
    if p.space.copy_out(gva(out), akuma_pod::bytes_of(st)) { 0 } else { neg(EFAULT) }
}

pub fn fstat(p: &mut Process, fd: u64, out: u64) -> u64 {
    match p.fds.get(fd as usize).copied() {
        // A character device: what `isatty`-style probes and stdio's buffering choice look at.
        Some(Fd::Console(_) | Fd::Dev(_)) => put_stat(p, &Stat { st_mode: S_IFCHR | 0o620, st_nlink: 1, st_blksize: 1024, ..Stat::default() }, out),
        Some(Fd::Pipe { .. }) => put_stat(p, &Stat { st_mode: S_IFIFO | 0o600, st_nlink: 1, st_blksize: 4096, ..Stat::default() }, out),
        Some(Fd::Event { .. }) => put_stat(p, &Stat { st_mode: 0o600, st_nlink: 1, st_blksize: 4096, ..Stat::default() }, out),
        Some(Fd::Socket { .. }) => put_stat(p, &Stat { st_mode: S_IFSOCK | 0o777, st_nlink: 1, st_blksize: 4096, ..Stat::default() }, out),
        Some(Fd::File { ino, .. } | Fd::Dir { ino, .. }) => put_stat(p, &stat_of(ino), out),
        _ => neg(EBADF),
    }
}

pub fn fstatat(p: &mut Process, dirfd: u64, path: u64, out: u64, flags: u64) -> u64 {
    if flags & AT_EMPTY_PATH != 0 && p.space.get_u64(gva(path)).is_some_and(|w| w.trailing_zeros() >= 8) {
        return fstat(p, dirfd, out);
    }
    match resolve(p, dirfd, path, flags & AT_SYMLINK_NOFOLLOW == 0) {
        Ok(ino) => put_stat(p, &stat_of(ino), out),
        Err(e) => neg(e),
    }
}

pub fn faccessat(p: &mut Process, dirfd: u64, path: u64) -> u64 {
    resolve(p, dirfd, path, true).map_or_else(neg, |_| 0)
}

pub fn statfs(p: &mut Process, out: u64) -> u64 {
    let used = i64::try_from(crate::mem::frames_used()).unwrap_or(0);
    let total = i64::try_from(crate::mem::frames_total()).unwrap_or(0);
    let st = Statfs {
        f_type: TMPFS_MAGIC,
        f_bsize: 4096,
        f_blocks: total,
        f_bfree: total - used,
        f_bavail: total - used,
        f_files: i64::try_from(tmpfs::NINODE).unwrap_or(0),
        f_ffree: i64::try_from(tmpfs::NINODE - tmpfs::used()).unwrap_or(0),
        f_namelen: i64::try_from(tmpfs::NAME_MAX).unwrap_or(0),
        f_frsize: 4096,
        ..Statfs::default()
    };
    if p.space.copy_out(gva(out), akuma_pod::bytes_of(&st)) { 0 } else { neg(EFAULT) }
}

// ---- directories ----

#[allow(clippy::many_single_char_names)] // as `openat`
pub fn getdents64(p: &mut Process, fd: u64, buf: u64, len: u64) -> u64 {
    let Some(Fd::Dir { ino, cursor }) = p.fds.get(fd as usize).copied() else {
        return neg(if matches!(p.fds.get(fd as usize), Some(Fd::File { .. } | Fd::Console(_) | Fd::Pipe { .. } | Fd::Socket { .. } | Fd::Event { .. })) { ENOTDIR } else { EBADF });
    };
    let mut rec = [0u8; 2048];
    let cap = (len as usize).min(rec.len());
    let (mut written, mut cur) = (0usize, cursor);
    let mut more = false;
    loop {
        // The entry at `cur`: `.`, `..`, then each child in table order.
        let (name, d_type, child_ino, next): (&[u8], u8, u64, u32) = match cur {
            0 => (b".", dirent::DT_DIR, u64::from(ino) + 1, 1),
            1 => (b"..", dirent::DT_DIR, u64::from(tmpfs::get(ino).parent) + 1, 2),
            c => {
                let mut i = (c - 2) as usize;
                let found = loop {
                    i += 1; // inode 0 is the root, never a child
                    if i >= tmpfs::NINODE {
                        break None;
                    }
                    let n = tmpfs::get(i as Ino);
                    if n.kind != Kind::Free && n.parent == ino && !n.is_unlinked() {
                        break Some(i);
                    }
                };
                let Some(i) = found else { break };
                let n = tmpfs::get(i as Ino);
                let t = match n.kind {
                    Kind::Dir => dirent::DT_DIR,
                    Kind::Symlink => dirent::DT_LNK,
                    _ => dirent::DT_REG,
                };
                (n.name(), t, i as u64 + 1, i as u32 + 2)
            }
        };
        let rl = dirent::reclen(name.len());
        if written + rl > cap {
            more = true;
            break;
        }
        if !dirent::encode(&mut rec[written..written + rl], child_ino, i64::from(next), d_type, name) {
            break;
        }
        written += rl;
        cur = next;
    }
    if written == 0 {
        return if more { neg(EINVAL) } else { 0 };
    }
    if !p.space.copy_out(gva(buf), &rec[..written]) {
        return neg(EFAULT);
    }
    p.fds[fd as usize] = Fd::Dir { ino, cursor: cur };
    written as u64
}

pub fn getcwd(p: &mut Process, buf: u64, size: u64) -> u64 {
    // Walk up through the parents, filling the path from the end.
    let mut tmp = [0u8; PATH_MAX];
    let mut at = PATH_MAX;
    let mut cur = p.cwd;
    while cur != ROOT {
        let name = tmpfs::get(cur).name();
        if at < name.len() + 1 {
            return neg(ENAMETOOLONG);
        }
        at -= name.len();
        tmp[at..at + name.len()].copy_from_slice(name);
        at -= 1;
        tmp[at] = b'/';
        cur = tmpfs::get(cur).parent;
    }
    if at == PATH_MAX {
        at -= 1;
        tmp[at] = b'/';
    }
    let len = PATH_MAX - at;
    if (len as u64) + 1 > size {
        return neg(ERANGE);
    }
    let mut out = [0u8; PATH_MAX + 1];
    out[..len].copy_from_slice(&tmp[at..]);
    if p.space.copy_out(gva(buf), &out[..=len]) { (len + 1) as u64 } else { neg(EFAULT) }
}

pub fn chdir(p: &mut Process, path: u64) -> u64 {
    match resolve(p, AT_FDCWD, path, true) {
        Ok(ino) if tmpfs::kind(ino) == Kind::Dir => set_cwd(p, ino),
        Ok(_) => neg(ENOTDIR),
        Err(e) => neg(e),
    }
}

pub fn fchdir(p: &mut Process, fd: u64) -> u64 {
    match p.fds.get(fd as usize) {
        Some(Fd::Dir { ino, .. }) => {
            let ino = *ino;
            set_cwd(p, ino)
        }
        Some(Fd::Free) | None => neg(EBADF),
        Some(_) => neg(ENOTDIR),
    }
}

fn set_cwd(p: &mut Process, ino: Ino) -> u64 {
    tmpfs::hold(ino);
    tmpfs::release(p.cwd);
    p.cwd = ino;
    0
}

// ---- changing the tree ----

pub fn mkdirat(p: &mut Process, dirfd: u64, path: u64, mode: u64) -> u64 {
    let mut buf = [0u8; PATH_MAX];
    let n = match read_path(p, gva(path), &mut buf) {
        Ok(n) => n,
        Err(e) => return neg(e),
    };
    let (dir, s, e) = match parent_and_name(p, dirfd, &buf[..n]) {
        Ok(v) => v,
        Err(e) => return neg(e),
    };
    tmpfs::create(dir, &buf[s..e], Kind::Dir, (mode as u16 & 0o7777) & !p.umask, now()).map_or_else(neg, |_| 0)
}

pub fn unlinkat(p: &mut Process, dirfd: u64, path: u64, flags: u64) -> u64 {
    let mut buf = [0u8; PATH_MAX];
    let n = match read_path(p, gva(path), &mut buf) {
        Ok(n) => n,
        Err(e) => return neg(e),
    };
    let (dir, s, e) = match parent_and_name(p, dirfd, &buf[..n]) {
        Ok(v) => v,
        Err(e) => return neg(if e == EEXIST_OR_BUSY { EBUSY } else { e }),
    };
    let Some(ino) = tmpfs::lookup(dir, &buf[s..e]) else { return neg(ENOENT) };
    let is_dir = tmpfs::kind(ino) == Kind::Dir;
    if is_dir && flags & AT_REMOVEDIR == 0 {
        return neg(EISDIR);
    }
    if !is_dir && flags & AT_REMOVEDIR != 0 {
        return neg(ENOTDIR);
    }
    tmpfs::unlink(ino, now()).map_or_else(neg, |()| 0)
}

pub fn renameat(p: &mut Process, olddir: u64, old: u64, newdir: u64, new: u64) -> u64 {
    let (mut ob, mut nb) = ([0u8; PATH_MAX], [0u8; PATH_MAX]);
    let (on, nn) = match (read_path(p, gva(old), &mut ob), read_path(p, gva(new), &mut nb)) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => return neg(e),
    };
    let (odir, os, oe) = match parent_and_name(p, olddir, &ob[..on]) {
        Ok(v) => v,
        Err(e) => return neg(if e == EEXIST_OR_BUSY { EBUSY } else { e }),
    };
    let (ndir, ns, ne) = match parent_and_name(p, newdir, &nb[..nn]) {
        Ok(v) => v,
        Err(e) => return neg(if e == EEXIST_OR_BUSY { EBUSY } else { e }),
    };
    let Some(ino) = tmpfs::lookup(odir, &ob[os..oe]) else { return neg(ENOENT) };
    tmpfs::rename(ino, ndir, &nb[ns..ne], now()).map_or_else(neg, |()| 0)
}

pub fn symlinkat(p: &mut Process, target: u64, dirfd: u64, link: u64) -> u64 {
    let (mut tb, mut lb) = ([0u8; PATH_MAX], [0u8; PATH_MAX]);
    let (tn, ln) = match (read_path(p, gva(target), &mut tb), read_path(p, gva(link), &mut lb)) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => return neg(e),
    };
    if tn > 255 {
        return neg(ENAMETOOLONG);
    }
    let (dir, s, e) = match parent_and_name(p, dirfd, &lb[..ln]) {
        Ok(v) => v,
        Err(e) => return neg(e),
    };
    match tmpfs::create(dir, &lb[s..e], Kind::Symlink, 0o777, now()) {
        Ok(ino) => tmpfs::write(ino, 0, &tb[..tn], now()).map_or_else(neg, |_| 0),
        Err(e) => neg(e),
    }
}

pub fn readlinkat(p: &mut Process, dirfd: u64, path: u64, out: u64, size: u64) -> u64 {
    let ino = match resolve(p, dirfd, path, false) {
        Ok(i) => i,
        Err(e) => return neg(e),
    };
    if tmpfs::kind(ino) != Kind::Symlink {
        return neg(EINVAL);
    }
    let mut t = [0u8; 256];
    let n = tmpfs::read(ino, 0, &mut t).min(size as usize);
    if p.space.copy_out(gva(out), &t[..n]) { n as u64 } else { neg(EFAULT) }
}

pub fn fchmodat(p: &mut Process, dirfd: u64, path: u64, mode: u64) -> u64 {
    match resolve(p, dirfd, path, true) {
        Ok(ino) => {
            tmpfs::get(ino).mode = mode as u16 & 0o7777;
            0
        }
        Err(e) => neg(e),
    }
}

pub fn fchmod(p: &mut Process, fd: u64, mode: u64) -> u64 {
    match p.fds.get(fd as usize) {
        Some(Fd::File { ino, .. } | Fd::Dir { ino, .. }) => {
            tmpfs::get(*ino).mode = mode as u16 & 0o7777;
            0
        }
        Some(Fd::Free) | None => neg(EBADF),
        Some(_) => 0,
    }
}

/// `fchownat` and `fchown`: the owner is recorded, nothing checks it. -1 leaves a field alone.
#[must_use]
pub fn chown_ino(ino: Ino, uid: u64, gid: u64) -> u64 {
    let n = tmpfs::get(ino);
    if uid as u32 != u32::MAX {
        n.uid = uid as u32;
    }
    if gid as u32 != u32::MAX {
        n.gid = gid as u32;
    }
    0
}

pub fn fchownat(p: &mut Process, dirfd: u64, path: u64, uid: u64, gid: u64, flags: u64) -> u64 {
    match resolve(p, dirfd, path, flags & AT_SYMLINK_NOFOLLOW == 0) {
        Ok(ino) => chown_ino(ino, uid, gid),
        Err(e) => neg(e),
    }
}

pub fn fchown(p: &mut Process, fd: u64, uid: u64, gid: u64) -> u64 {
    match p.fds.get(fd as usize) {
        Some(Fd::File { ino, .. } | Fd::Dir { ino, .. }) => chown_ino(*ino, uid, gid),
        Some(Fd::Free) | None => neg(EBADF),
        Some(_) => 0,
    }
}

/// `utimensat(dirfd, path, times, flags)`: only the modification time is kept.
pub fn utimensat(p: &mut Process, dirfd: u64, path: u64, times: u64, flags: u64) -> u64 {
    const UTIME_NOW: u64 = 0x3fff_ffff;
    const UTIME_OMIT: u64 = 0x3fff_fffe;
    let ino = if path == 0 {
        match p.fds.get(dirfd as usize) {
            Some(Fd::File { ino, .. } | Fd::Dir { ino, .. }) => *ino,
            _ => return neg(EBADF),
        }
    } else {
        match resolve(p, dirfd, path, flags & AT_SYMLINK_NOFOLLOW == 0) {
            Ok(i) => i,
            Err(e) => return neg(e),
        }
    };
    let mtime = if times == 0 {
        now()
    } else {
        let (Some(sec), Some(nsec)) = (p.space.get_u64(gva(times + 16)), p.space.get_u64(gva(times + 24))) else { return neg(EFAULT) };
        match nsec {
            UTIME_OMIT => return 0,
            UTIME_NOW => now(),
            _ => sec,
        }
    };
    tmpfs::get(ino).mtime = mtime;
    0
}

#[allow(dead_code)]
const _UNUSED: u32 = S_IFMT;
