// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! File syscalls over [`akuma_rootfs`]: a fixed table of 64 descriptors per process, path resolution with symbolic
//! links, a working directory, and the calls that read and change the tree.
//!
//! Every call answers without sleeping and none allocates: a path is copied into a 1 KiB stack buffer, a file is
//! read or written through a 4 KiB stack chunk. Permissions are not enforced (every process is root), `dup` and
//! `fork` copy a file's offset instead of sharing it, and there are no hard links (`link` is `EPERM`).

use akuma_primitives::errno::{
    EBADF, EBUSY, EEXIST, EFAULT, EINVAL, EISDIR, ELOOP, EMFILE, ENAMETOOLONG, ENOENT, ENOTDIR, ERANGE,
    ESPIPE, neg_errno,
};
use crate::process::{Process, gva};
use crate::rootfs::disk;
use akuma_rootfs::{Ino, Kind};
use akuma_primitives::addr::VirtAddr;
use akuma_syscalls_linux::dirent;
use akuma_syscalls_linux::flags::{at::*, open::*};
use akuma_syscalls_linux::flags::utimensat::{UTIME_NOW, UTIME_OMIT};
use akuma_syscalls_linux::stat::{Stat, Statfs};

const PATH_MAX: usize = 1024;
const CHUNK: usize = 4096;
pub const NFD: usize = 64;

const SEEK_SET: u64 = 0;
const SEEK_CUR: u64 = 1;
const SEEK_END: u64 = 2;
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
    /// The console, as the host descriptor `n` writes go to (0 reads as end of file).
    Console(u8),
    /// One end of a pipe.
    Pipe { id: akuma_pipes::PipeId, write: bool },
    /// A socket slot of [`crate::net`].
    Socket { id: u8 },
    File { ino: Ino, pos: u64, flags: u8 },
    /// A directory; `cursor` is the next position of `getdents64`'s stream (0 `.`, 1 `..`, then inode index + 2).
    Dir { ino: Ino, cursor: u32 },
    /// A character device: [`crate::rootfs::DEV_NULL`], `DEV_ZERO`, `DEV_RANDOM`, `DEV_TTY`.
    Dev(u8),
    /// An `eventfd` of [`crate::eventfd`].
    Event { id: u8 },
}

/// A descriptor gains a holder (`dup`, `fork`).
pub fn retain(f: &Fd) {
    if let Fd::File { ino, .. } | Fd::Dir { ino, .. } = *f {
        disk().hold(ino);
    }
}

/// A descriptor loses a holder (`close`, `exit`).
pub fn release(f: &Fd) {
    if let Fd::File { ino, .. } | Fd::Dir { ino, .. } = *f {
        disk().release(ino);
    }
}

fn now() -> u64 {
    crate::host::now_ns() / 1_000_000_000
}

// ---- paths ----

/// The directory a relative path starts from: the working directory, or the directory descriptor `dirfd`.
fn start_dir(p: &Process, dirfd: u64) -> Result<Ino, i32> {
    if dirfd as i32 == AT_FDCWD {
        return Ok(p.cwd);
    }
    match p.fd(dirfd) {
        Some(Fd::Dir { ino, .. }) => Ok(ino),
        None => Err(EBADF),
        Some(_) => Err(ENOTDIR),
    }
}

/// Copies the user path at `at` into `buf`; its length.
fn read_path<'a>(p: &Process, at: VirtAddr, buf: &'a mut [u8; PATH_MAX]) -> Result<&'a [u8], i32> {
    match p.space.copy_in_cstr(at, buf) {
        Some(0) => Err(ENOENT),
        Some(n) => Ok(&buf[..n]),
        None => Err(if p.space.get_u64(at).is_none() { EFAULT } else { ENAMETOOLONG }),
    }
}

/// Resolves the user path, returning the inode.
fn resolve(p: &Process, dirfd: u64, path: VirtAddr, follow: bool) -> Result<Ino, i32> {
    let mut buf = [0u8; PATH_MAX];
    let path = read_path(p, path, &mut buf)?;
    disk().resolve(start_dir(p, dirfd)?, path, follow)
}

/// The inode of the user path `path`, followed through symlinks, for the loader.
pub fn resolve_user(p: &Process, path: VirtAddr) -> Result<Ino, i32> {
    resolve(p, u64::from(AT_FDCWD.cast_unsigned()), path, true)
}

/// The parent directory and the last component.
fn parent_and_name<'a>(p: &Process, dirfd: u64, buf: &'a [u8]) -> Result<(Ino, &'a [u8]), i32> {
    let mut end = buf.len();
    while end > 1 && buf[end - 1] == b'/' {
        end -= 1;
    }
    let start = buf[..end].iter().rposition(|c| *c == b'/').map_or(0, |i| i + 1);
    let name = &buf[start..end];
    if name.is_empty() || name == b"." || name == b".." {
        return Err(EEXIST);
    }
    let base = start_dir(p, dirfd)?;
    let dir = if start == 0 { base } else { disk().resolve(base, &buf[..start], true)? };
    if disk().kind(dir) != Kind::Dir {
        return Err(ENOTDIR);
    }
    Ok((dir, name))
}

// ---- descriptors ----

fn alloc_fd(p: &mut Process, fd: &Fd, cloexec: bool) -> Result<u64, i32> {
    let index = p.install(*fd, 0, cloexec).ok_or(EMFILE)?;
    retain(fd);
    Ok(index as u64)
}

pub fn openat(p: &mut Process, dirfd: u64, path: VirtAddr, flags: u64, mode: u64) -> Result<u64, i32> {
    let flags = flags as u32;
    let mut buf = [0u8; PATH_MAX];
    let path = read_path(p, path, &mut buf)?;
    let start = start_dir(p, dirfd)?;
    let follow = flags & O_NOFOLLOW == 0;
    let ino = if flags & O_CREAT != 0 {
        let (dir, name) = parent_and_name(p, dirfd, path).map_err(|e| if e == EEXIST { EISDIR } else { e })?;
        match disk().lookup(dir, name) {
            Some(_) if flags & O_EXCL != 0 => return Err(EEXIST),
            Some(_) => disk().resolve(start, path, follow)?,
            None => disk().create(dir, name, Kind::File, (mode as u16 & 0o7777) & !p.umask, now())?,
        }
    } else {
        disk().resolve(start, path, follow)?
    };
    let acc = flags & O_ACCMODE;
    let mut fl = if acc == O_WRONLY { FLAG_W } else if acc == O_RDWR { FLAG_R | FLAG_W } else { FLAG_R };
    if flags & O_APPEND != 0 {
        fl |= FLAG_APPEND;
    }
    let cloexec = flags & O_CLOEXEC != 0;
    match disk().kind(ino) {
        Kind::Dir => {
            if fl & FLAG_W != 0 {
                return Err(EISDIR);
            }
            alloc_fd(p, &Fd::Dir { ino, cursor: 0 }, cloexec)
        }
        Kind::Symlink => Err(ELOOP), // only reached with O_NOFOLLOW
        Kind::Char => alloc_fd(p, &Fd::Dev(u8::try_from(disk().get(ino).size).unwrap_or(0)), cloexec),
        _ => {
            if flags & O_DIRECTORY != 0 {
                return Err(ENOTDIR);
            }
            if flags & O_TRUNC != 0 && fl & FLAG_W != 0 {
                disk().truncate(ino, 0, now())?;
            }
            alloc_fd(p, &Fd::File { ino, pos: 0, flags: fl }, cloexec)
        }
    }
}

fn read_into_user(p: &mut Process, ino: Ino, mut pos: u64, buf: u64, len: u64) -> Result<u64, i32> {
    let mut chunk = [0u8; CHUNK];
    let mut done = 0u64;
    while done < len {
        let want = (len - done).min(CHUNK as u64) as usize;
        let n = disk().read(ino, pos, &mut chunk[..want]);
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

fn write_from_user(p: &Process, ino: Ino, mut pos: u64, buf: u64, len: u64) -> Result<u64, i32> {
    let mut chunk = [0u8; CHUNK];
    let mut done = 0u64;
    while done < len {
        let want = (len - done).min(CHUNK as u64) as usize;
        if !p.space.copy_in(gva(buf + done), &mut chunk[..want]) {
            return if done > 0 { Ok(done) } else { Err(EFAULT) };
        }
        match disk().write(ino, pos, &chunk[..want], now()) {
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
    match p.fd(fd) {
        Some(Fd::Console(_)) => 0, // no input: end of file
        Some(Fd::File { ino, pos, flags }) if flags & FLAG_R != 0 => match read_into_user(p, ino, pos, buf, len) {
            Ok(n) => {
                p.put_fd(fd, Fd::File { ino, pos: pos + n, flags });
                n
            }
            Err(e) => neg_errno(e),
        },
        Some(Fd::Dir { .. }) => neg_errno(EISDIR),
        _ => neg_errno(EBADF),
    }
}

pub fn write(p: &mut Process, fd: u64, buf: u64, len: u64) -> u64 {
    let Some(Fd::File { ino, pos, flags }) = p.fd(fd) else {
        return neg_errno(if matches!(p.fd(fd), Some(Fd::Dir { .. })) { EISDIR } else { EBADF });
    };
    if flags & FLAG_W == 0 {
        return neg_errno(EBADF);
    }
    let at = if flags & FLAG_APPEND != 0 { disk().get(ino).size } else { pos };
    match write_from_user(p, ino, at, buf, len) {
        Ok(n) => {
            p.put_fd(fd, Fd::File { ino, pos: at + n, flags });
            n
        }
        Err(e) => neg_errno(e),
    }
}

pub fn pread(p: &mut Process, fd: u64, buf: u64, len: u64, off: u64) -> u64 {
    match p.fd(fd) {
        Some(Fd::File { ino, flags, .. }) if flags & FLAG_R != 0 => read_into_user(p, ino, off, buf, len).unwrap_or_else(neg_errno),
        Some(Fd::Console(_) | Fd::Dev(_) | Fd::Pipe { .. } | Fd::Socket { .. } | Fd::Event { .. }) => neg_errno(ESPIPE),
        Some(Fd::Dir { .. }) => neg_errno(EISDIR),
        _ => neg_errno(EBADF),
    }
}

pub fn pwrite(p: &mut Process, fd: u64, buf: u64, len: u64, off: u64) -> u64 {
    match p.fd(fd) {
        Some(Fd::File { ino, flags, .. }) if flags & FLAG_W != 0 => write_from_user(p, ino, off, buf, len).unwrap_or_else(neg_errno),
        Some(Fd::Console(_) | Fd::Dev(_) | Fd::Pipe { .. } | Fd::Socket { .. } | Fd::Event { .. }) => neg_errno(ESPIPE),
        Some(Fd::Dir { .. }) => neg_errno(EISDIR),
        _ => neg_errno(EBADF),
    }
}

pub fn lseek(p: &mut Process, fd: u64, off: u64, whence: u64) -> u64 {
    match p.fd(fd) {
        Some(Fd::File { ino, pos, flags }) => {
            let base = match whence {
                SEEK_SET => 0,
                SEEK_CUR => pos,
                SEEK_END => disk().get(ino).size,
                _ => return neg_errno(EINVAL),
            };
            // `off` is a signed offset in a u64 register: add it modulo 2^64 and refuse a result "below zero".
            let np = base.wrapping_add(off);
            if np >= 1 << 62 {
                return neg_errno(EINVAL);
            }
            p.put_fd(fd, Fd::File { ino, pos: np, flags });
            np
        }
        Some(Fd::Dir { ino, .. }) if whence == SEEK_SET && off == 0 => {
            p.put_fd(fd, Fd::Dir { ino, cursor: 0 });
            0
        }
        Some(Fd::Console(_) | Fd::Dev(_) | Fd::Pipe { .. } | Fd::Socket { .. } | Fd::Event { .. }) => neg_errno(ESPIPE),
        Some(Fd::Dir { .. }) => neg_errno(EINVAL),
        _ => neg_errno(EBADF),
    }
}

pub fn ftruncate(p: &mut Process, fd: u64, len: u64) -> u64 {
    match p.fd(fd) {
        Some(Fd::File { ino, flags, .. }) if flags & FLAG_W != 0 => disk().truncate(ino, len, now()).map_or_else(neg_errno, |()| 0),
        Some(Fd::Dir { .. }) => neg_errno(EISDIR),
        _ => neg_errno(EBADF),
    }
}

pub fn truncate(p: &mut Process, path: u64, len: u64) -> u64 {
    match resolve(p, u64::from(AT_FDCWD.cast_unsigned()), gva(path), true) {
        Ok(ino) if disk().kind(ino) == Kind::File => disk().truncate(ino, len, now()).map_or_else(neg_errno, |()| 0),
        Ok(_) => neg_errno(EISDIR),
        Err(e) => neg_errno(e),
    }
}

// ---- stat ----

fn stat_of(ino: Ino) -> Stat {
    let n = disk().get(ino);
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
    if p.space.copy_out(gva(out), akuma_pod::bytes_of(st)) { 0 } else { neg_errno(EFAULT) }
}

pub fn fstat(p: &mut Process, fd: u64, out: u64) -> u64 {
    match p.fd(fd) {
        // A character device: what `isatty`-style probes and stdio's buffering choice look at.
        Some(Fd::Console(_) | Fd::Dev(_)) => put_stat(p, &Stat { st_mode: S_IFCHR | 0o620, st_nlink: 1, st_blksize: 1024, ..Stat::default() }, out),
        Some(Fd::Pipe { .. }) => put_stat(p, &Stat { st_mode: S_IFIFO | 0o600, st_nlink: 1, st_blksize: 4096, ..Stat::default() }, out),
        Some(Fd::Event { .. }) => put_stat(p, &Stat { st_mode: 0o600, st_nlink: 1, st_blksize: 4096, ..Stat::default() }, out),
        Some(Fd::Socket { .. }) => put_stat(p, &Stat { st_mode: S_IFSOCK | 0o777, st_nlink: 1, st_blksize: 4096, ..Stat::default() }, out),
        Some(Fd::File { ino, .. } | Fd::Dir { ino, .. }) => put_stat(p, &stat_of(ino), out),
        _ => neg_errno(EBADF),
    }
}

pub fn fstatat(p: &mut Process, dirfd: u64, path: u64, out: u64, flags: u64) -> u64 {
    if flags & u64::from(AT_EMPTY_PATH) != 0 && p.space.get_u64(gva(path)).is_some_and(|w| w.trailing_zeros() >= 8) {
        return fstat(p, dirfd, out);
    }
    match resolve(p, dirfd, gva(path), flags & u64::from(AT_SYMLINK_NOFOLLOW) == 0) {
        Ok(ino) => put_stat(p, &stat_of(ino), out),
        Err(e) => neg_errno(e),
    }
}

pub fn faccessat(p: &mut Process, dirfd: u64, path: u64) -> u64 {
    resolve(p, dirfd, gva(path), true).map_or_else(neg_errno, |_| 0)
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
        f_files: i64::try_from(akuma_rootfs::NINODE).unwrap_or(0),
        f_ffree: i64::try_from(akuma_rootfs::NINODE - disk().used()).unwrap_or(0),
        f_namelen: i64::try_from(akuma_rootfs::NAME_MAX).unwrap_or(0),
        f_frsize: 4096,
        ..Statfs::default()
    };
    if p.space.copy_out(gva(out), akuma_pod::bytes_of(&st)) { 0 } else { neg_errno(EFAULT) }
}

// ---- directories ----

pub fn getdents64(p: &mut Process, fd: u64, buf: u64, len: u64) -> u64 {
    let Some(Fd::Dir { ino, cursor }) = p.fd(fd) else {
        return neg_errno(if matches!(p.fd(fd), Some(Fd::File { .. } | Fd::Console(_) | Fd::Pipe { .. } | Fd::Socket { .. } | Fd::Event { .. })) { ENOTDIR } else { EBADF });
    };
    let mut rec = [0u8; 2048];
    let cap = (len as usize).min(rec.len());
    let (mut written, mut cur) = (0usize, cursor);
    let mut more = false;
    let fs = disk();
    loop {
        // The entry at `cur`: `.`, `..`, then each child in table order.
        let (name, d_type, child_ino, next): (&[u8], u8, u64, u32) = match cur {
            0 => (b".", dirent::DT_DIR, u64::from(ino) + 1, 1),
            1 => (b"..", dirent::DT_DIR, u64::from(fs.get(ino).parent) + 1, 2),
            index => {
                let Some((child, node)) = fs.children(ino, (index - 2) as usize + 1).next() else { break };
                let kind = match node.kind {
                    Kind::Dir => dirent::DT_DIR,
                    Kind::Symlink => dirent::DT_LNK,
                    _ => dirent::DT_REG,
                };
                (node.name(), kind, u64::from(child) + 1, u32::from(child) + 2)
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
        return if more { neg_errno(EINVAL) } else { 0 };
    }
    if !p.space.copy_out(gva(buf), &rec[..written]) {
        return neg_errno(EFAULT);
    }
    p.put_fd(fd, Fd::Dir { ino, cursor: cur });
    written as u64
}

pub fn getcwd(p: &mut Process, buf: u64, size: u64) -> u64 {
    let mut out = [0u8; PATH_MAX + 1];
    let path = match disk().path(p.cwd, &mut out) {
        Ok(path) => path,
        Err(e) => return neg_errno(e),
    };
    if path.len() as u64 > size {
        return neg_errno(ERANGE);
    }
    if p.space.copy_out(gva(buf), path) { path.len() as u64 } else { neg_errno(EFAULT) }
}

pub fn chdir(p: &mut Process, path: u64) -> u64 {
    match resolve(p, u64::from(AT_FDCWD.cast_unsigned()), gva(path), true) {
        Ok(ino) if disk().kind(ino) == Kind::Dir => set_cwd(p, ino),
        Ok(_) => neg_errno(ENOTDIR),
        Err(e) => neg_errno(e),
    }
}

pub fn fchdir(p: &mut Process, fd: u64) -> u64 {
    match p.fd(fd) {
        Some(Fd::Dir { ino, .. }) => {
            set_cwd(p, ino)
        }
        None => neg_errno(EBADF),
        Some(_) => neg_errno(ENOTDIR),
    }
}

fn set_cwd(p: &mut Process, ino: Ino) -> u64 {
    disk().hold(ino);
    disk().release(p.cwd);
    p.cwd = ino;
    0
}

// ---- changing the tree ----

pub fn mkdirat(p: &mut Process, dirfd: u64, path: VirtAddr, mode: u64) -> Result<u64, i32> {
    let mut buf = [0u8; PATH_MAX];
    let path = read_path(p, path, &mut buf)?;
    let (dir, name) = parent_and_name(p, dirfd, path)?;
    disk().create(dir, name, Kind::Dir, (mode as u16 & 0o7777) & !p.umask, now()).map(|_| 0)
}

pub fn unlinkat(p: &mut Process, dirfd: u64, path: VirtAddr, flags: u64) -> Result<u64, i32> {
    let mut buf = [0u8; PATH_MAX];
    let path = read_path(p, path, &mut buf)?;
    let (dir, name) = parent_and_name(p, dirfd, path).map_err(|e| if e == EEXIST { EBUSY } else { e })?;
    let ino = disk().lookup(dir, name).ok_or(ENOENT)?;
    let is_dir = disk().kind(ino) == Kind::Dir;
    let remove_dir = flags & u64::from(AT_REMOVEDIR) != 0;
    if is_dir != remove_dir {
        return Err(if is_dir { EISDIR } else { ENOTDIR });
    }
    disk().unlink(ino, now()).map(|()| 0)
}

pub fn renameat(p: &mut Process, olddir: u64, old: VirtAddr, newdir: u64, new: VirtAddr) -> Result<u64, i32> {
    let (mut old_buf, mut new_buf) = ([0u8; PATH_MAX], [0u8; PATH_MAX]);
    let old = read_path(p, old, &mut old_buf)?;
    let new = read_path(p, new, &mut new_buf)?;
    let busy = |e| if e == EEXIST { EBUSY } else { e };
    let (old_dir, old_name) = parent_and_name(p, olddir, old).map_err(busy)?;
    let (dest, name) = parent_and_name(p, newdir, new).map_err(busy)?;
    let ino = disk().lookup(old_dir, old_name).ok_or(ENOENT)?;
    disk().rename(ino, dest, name, now()).map(|()| 0)
}

pub fn symlinkat(p: &mut Process, target: VirtAddr, dirfd: u64, link: VirtAddr) -> Result<u64, i32> {
    let (mut target_buf, mut link_buf) = ([0u8; PATH_MAX], [0u8; PATH_MAX]);
    let target = read_path(p, target, &mut target_buf)?;
    let link = read_path(p, link, &mut link_buf)?;
    if target.len() > 255 {
        return Err(ENAMETOOLONG);
    }
    let (dir, name) = parent_and_name(p, dirfd, link)?;
    let fs = disk();
    let ino = fs.create(dir, name, Kind::Symlink, 0o777, now())?;
    fs.write(ino, 0, target, now()).map(|_| 0)
}

pub fn readlinkat(p: &mut Process, dirfd: u64, path: u64, out: u64, size: u64) -> u64 {
    let ino = match resolve(p, dirfd, gva(path), false) {
        Ok(i) => i,
        Err(e) => return neg_errno(e),
    };
    if disk().kind(ino) != Kind::Symlink {
        return neg_errno(EINVAL);
    }
    let mut t = [0u8; 256];
    let n = disk().read(ino, 0, &mut t).min(size as usize);
    if p.space.copy_out(gva(out), &t[..n]) { n as u64 } else { neg_errno(EFAULT) }
}

pub fn fchmodat(p: &mut Process, dirfd: u64, path: u64, mode: u64) -> u64 {
    match resolve(p, dirfd, gva(path), true) {
        Ok(ino) => {
            disk().get_mut(ino).mode = mode as u16 & 0o7777;
            0
        }
        Err(e) => neg_errno(e),
    }
}

pub fn fchmod(p: &mut Process, fd: u64, mode: u64) -> u64 {
    match p.fd(fd) {
        Some(Fd::File { ino, .. } | Fd::Dir { ino, .. }) => {
            disk().get_mut(ino).mode = mode as u16 & 0o7777;
            0
        }
        None => neg_errno(EBADF),
        Some(_) => 0,
    }
}

/// `fchownat` and `fchown`: the owner is recorded, nothing checks it. -1 leaves a field alone.
#[must_use]
pub fn chown_ino(ino: Ino, uid: u64, gid: u64) -> u64 {
    let n = disk().get_mut(ino);
    if uid as u32 != u32::MAX {
        n.uid = uid as u32;
    }
    if gid as u32 != u32::MAX {
        n.gid = gid as u32;
    }
    0
}

pub fn fchownat(p: &mut Process, dirfd: u64, path: u64, uid: u64, gid: u64, flags: u64) -> u64 {
    match resolve(p, dirfd, gva(path), flags & u64::from(AT_SYMLINK_NOFOLLOW) == 0) {
        Ok(ino) => chown_ino(ino, uid, gid),
        Err(e) => neg_errno(e),
    }
}

pub fn fchown(p: &mut Process, fd: u64, uid: u64, gid: u64) -> u64 {
    match p.fd(fd) {
        Some(Fd::File { ino, .. } | Fd::Dir { ino, .. }) => chown_ino(ino, uid, gid),
        None => neg_errno(EBADF),
        Some(_) => 0,
    }
}

/// `utimensat(dirfd, path, times, flags)`: only the modification time is kept.
pub fn utimensat(p: &mut Process, dirfd: u64, path: u64, times: u64, flags: u64) -> u64 {
    let ino = if path == 0 {
        match p.fd(dirfd) {
            Some(Fd::File { ino, .. } | Fd::Dir { ino, .. }) => ino,
            _ => return neg_errno(EBADF),
        }
    } else {
        match resolve(p, dirfd, gva(path), flags & u64::from(AT_SYMLINK_NOFOLLOW) == 0) {
            Ok(i) => i,
            Err(e) => return neg_errno(e),
        }
    };
    let mtime = if times == 0 {
        now()
    } else {
        let (Some(sec), Some(nsec)) = (p.space.get_u64(gva(times + 16)), p.space.get_u64(gva(times + 24))) else { return neg_errno(EFAULT) };
        match nsec.cast_signed() {
            UTIME_OMIT => return 0,
            UTIME_NOW => now(),
            _ => sec,
        }
    };
    disk().get_mut(ino).mtime = mtime;
    0
}
