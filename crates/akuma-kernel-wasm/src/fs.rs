// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! File syscalls over [`crate::rootfs`]: a fixed table of 32 descriptors (0, 1 and 2 are the console), read-only.
//!
//! Every call answers without sleeping, and none allocates: a path is copied into a 256-byte stack buffer and
//! normalised into another; a directory descriptor keeps its normalised path and a record cursor.

use crate::process::{Process, gva};
use crate::rootfs::{self, Kind, Node};
use crate::syscall::{EBADF, EFAULT, EINVAL, ENOENT, ESPIPE, neg};
use akuma_primitives::addr::VirtAddr;
use akuma_syscalls_linux::dirent::{self, DOT_ENTRIES, DT_DIR, DT_REG};
use akuma_syscalls_linux::flags::at::AT_EMPTY_PATH;
use akuma_syscalls_linux::stat::Stat;

pub const EISDIR: u64 = 21;
pub const ENOTDIR: u64 = 20;
pub const EMFILE: u64 = 24;
pub const EROFS: u64 = 30;
pub const ENAMETOOLONG: u64 = 36;
pub const ERANGE: u64 = 34;

const PATH_MAX: usize = 256;
/// `O_ACCMODE`, `O_CREAT`, `O_TRUNC`, `O_DIRECTORY` (arm64 values).
const O_ACCMODE: u64 = 3;
const O_CREAT: u64 = 0o100;
const O_TRUNC: u64 = 0o1000;
const O_DIRECTORY: u64 = 0o40000;
pub const O_CLOEXEC: u64 = 0o2000000;
const SEEK_SET: u64 = 0;
const SEEK_CUR: u64 = 1;
const SEEK_END: u64 = 2;
const S_IFCHR: u32 = 0o020000;
const S_IFIFO: u32 = 0o010000;
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;

/// One open descriptor. A fixed table of these is the whole file state, so the `Dir` variant's path lives inline.
#[derive(Clone, Copy)]
#[allow(clippy::large_enum_variant)]
pub enum Fd {
    Free,
    /// The console, as the host descriptor `n` writes go to (0 reads as end of file).
    Console(u8),
    /// One end of a pipe.
    Pipe { id: u8, write: bool },
    File { node: Node, pos: usize },
    Dir { path: [u8; PATH_MAX], plen: usize, cursor: usize, node: Node },
}

pub const NFD: usize = 32;

#[must_use]
pub const fn new_table() -> [Fd; NFD] {
    let mut t = [Fd::Free; NFD];
    t[0] = Fd::Console(0);
    t[1] = Fd::Console(1);
    t[2] = Fd::Console(2);
    t
}

/// Reads and normalises the user path at `ptr`. `Err` is the errno.
pub fn user_path(p: &Process, at: VirtAddr, out: &mut [u8; PATH_MAX]) -> Result<usize, u64> {
    let mut raw = [0u8; PATH_MAX];
    let n = p.space.copy_in_cstr(at, &mut raw).ok_or(EFAULT)?;
    if n == 0 {
        return Err(ENOENT);
    }
    // Relative paths resolve against `/`: there is no chdir.
    rootfs::normalize(&raw[..n], out).ok_or(ENAMETOOLONG)
}

fn alloc_fd(p: &mut Process, fd: &Fd, cloexec: bool) -> u64 {
    match p.fds.iter().position(|f| matches!(f, Fd::Free)) {
        Some(i) => {
            p.fds[i] = *fd;
            p.cloexec = (p.cloexec & !(1 << i)) | (u32::from(cloexec) << i);
            i as u64
        }
        None => neg(EMFILE),
    }
}

pub fn openat(p: &mut Process, dirfd: u64, path: u64, flags: u64) -> u64 {
    let _ = dirfd; // every path is resolved from `/`
    let mut name = [0u8; PATH_MAX];
    let n = match user_path(p, gva(path), &mut name) {
        Ok(n) => n,
        Err(e) => return neg(e),
    };
    if flags & O_ACCMODE != 0 || flags & (O_CREAT | O_TRUNC) != 0 {
        // A read-only file system: creating, truncating or writing is EROFS, but a missing file is still ENOENT.
        return neg(if flags & O_CREAT != 0 || rootfs::lookup(&name[..n]).is_some() { EROFS } else { ENOENT });
    }
    let Some(node) = rootfs::lookup(&name[..n]) else { return neg(ENOENT) };
    match node.kind {
        Kind::File if flags & O_DIRECTORY != 0 => neg(ENOTDIR),
        Kind::File => alloc_fd(p, &Fd::File { node, pos: 0 }, flags & O_CLOEXEC != 0),
        Kind::Dir => alloc_fd(p, &Fd::Dir { path: name, plen: n, cursor: 0, node }, flags & O_CLOEXEC != 0),
    }
}

fn read_at(p: &mut Process, node: Node, pos: usize, buf: u64, len: u64) -> Result<usize, u64> {
    let all = rootfs::data(&node);
    let n = all.len().saturating_sub(pos).min(len as usize);
    if n > 0 && !p.space.copy_out(gva(buf), &all[pos..pos + n]) {
        return Err(EFAULT);
    }
    Ok(n)
}

pub fn read(p: &mut Process, fd: u64, buf: u64, len: u64) -> u64 {
    match p.fds.get(fd as usize).copied() {
        Some(Fd::Console(_)) => 0, // no input: end of file
        Some(Fd::File { node, pos }) => match read_at(p, node, pos, buf, len) {
            Ok(n) => {
                p.fds[fd as usize] = Fd::File { node, pos: pos + n };
                n as u64
            }
            Err(e) => neg(e),
        },
        Some(Fd::Dir { .. }) => neg(EISDIR),
        _ => neg(EBADF),
    }
}

pub fn pread(p: &mut Process, fd: u64, buf: u64, len: u64, off: u64) -> u64 {
    match p.fds.get(fd as usize).copied() {
        Some(Fd::File { node, .. }) => match read_at(p, node, off as usize, buf, len) {
            Ok(n) => n as u64,
            Err(e) => neg(e),
        },
        Some(Fd::Console(_) | Fd::Pipe { .. }) => neg(ESPIPE),
        Some(Fd::Dir { .. }) => neg(EISDIR),
        _ => neg(EBADF),
    }
}

pub fn lseek(p: &mut Process, fd: u64, off: u64, whence: u64) -> u64 {
    let Some(Fd::File { node, pos }) = p.fds.get(fd as usize).copied() else {
        return neg(if matches!(p.fds.get(fd as usize), Some(Fd::Console(_) | Fd::Pipe { .. })) { ESPIPE } else { EBADF });
    };
    let base = match whence {
        SEEK_SET => 0,
        SEEK_CUR => pos as u64,
        SEEK_END => node.len as u64,
        _ => return neg(EINVAL),
    };
    // `off` is a signed offset in a u64 register: add it modulo 2^64 and refuse a result "below zero".
    let np = base.wrapping_add(off);
    if np >= 1 << 62 {
        return neg(EINVAL);
    }
    p.fds[fd as usize] = Fd::File { node, pos: np as usize };
    np
}

fn stat_of(node: &Node) -> Stat {
    let (kind_bits, size) = match node.kind {
        Kind::File => (S_IFREG, node.len as u64),
        Kind::Dir => (S_IFDIR, 0u64),
    };
    Stat {
        st_ino: node.ino,
        st_mode: kind_bits | node.mode,
        st_nlink: 1,
        st_size: i64::try_from(size).unwrap_or(i64::MAX),
        st_blksize: 4096,
        st_blocks: i64::try_from(size.div_ceil(512)).unwrap_or(i64::MAX),
        ..Stat::default()
    }
}

fn put_stat(p: &mut Process, st: &Stat, out: u64) -> u64 {
    if p.space.copy_out(gva(out), akuma_pod::bytes_of(st)) { 0 } else { neg(EFAULT) }
}

pub fn fstat(p: &mut Process, fd: u64, out: u64) -> u64 {
    match p.fds.get(fd as usize).copied() {
        // A character device: what `isatty`-style probes and stdio's buffering choice look at.
        Some(Fd::Console(_)) => put_stat(p, &Stat { st_mode: S_IFCHR | 0o620, st_nlink: 1, st_blksize: 1024, ..Stat::default() }, out),
        Some(Fd::Pipe { .. }) => put_stat(p, &Stat { st_mode: S_IFIFO | 0o600, st_nlink: 1, st_blksize: 4096, ..Stat::default() }, out),
        Some(Fd::File { node, .. } | Fd::Dir { node, .. }) => put_stat(p, &stat_of(&node), out),
        _ => neg(EBADF),
    }
}

pub fn fstatat(p: &mut Process, dirfd: u64, path: u64, out: u64, flags: u64) -> u64 {
    if flags & u64::from(AT_EMPTY_PATH) != 0 && p.space.get_u64(gva(path)).is_some_and(|w| w.trailing_zeros() >= 8) {
        return fstat(p, dirfd, out);
    }
    let mut name = [0u8; PATH_MAX];
    let n = match user_path(p, gva(path), &mut name) {
        Ok(n) => n,
        Err(e) => return neg(e),
    };
    match rootfs::lookup(&name[..n]) {
        Some(node) => put_stat(p, &stat_of(&node), out),
        None => neg(ENOENT),
    }
}

pub fn faccessat(p: &mut Process, path: u64) -> u64 {
    let mut name = [0u8; PATH_MAX];
    match user_path(p, gva(path), &mut name) {
        Ok(n) if rootfs::lookup(&name[..n]).is_some() => 0,
        Ok(_) => neg(ENOENT),
        Err(e) => neg(e),
    }
}

pub fn getdents64(p: &mut Process, fd: u64, buf: u64, len: u64) -> u64 {
    let Some(Fd::Dir { path, plen, cursor, node }) = p.fds.get(fd as usize).copied() else {
        return neg(if matches!(p.fds.get(fd as usize), Some(Fd::File { .. } | Fd::Console(_) | Fd::Pipe { .. })) { ENOTDIR } else { EBADF });
    };
    let dir = &path[..plen];
    let mut rec = [0u8; 1024];
    let cap = (len as usize).min(rec.len());
    let entries = DOT_ENTRIES.iter().copied().chain(rootfs::children(dir).map(|(n, is_dir)| (n, if is_dir { DT_DIR } else { DT_REG }))).skip(cursor);
    let (bytes, count) = dirent::fill(entries, node.ino, &mut rec[..cap]);
    if bytes == 0 {
        // Either the end of the directory, or a buffer that cannot hold the next record.
        let more = DOT_ENTRIES.iter().copied().chain(rootfs::children(dir).map(|(n, _)| (n, 0))).nth(cursor).is_some();
        return if more { neg(EINVAL) } else { 0 };
    }
    if !p.space.copy_out(gva(buf), &rec[..bytes]) {
        return neg(EFAULT);
    }
    p.fds[fd as usize] = Fd::Dir { path, plen, cursor: cursor + count, node };
    bytes as u64
}

pub fn getcwd(p: &mut Process, buf: u64, size: u64) -> u64 {
    if size < 2 {
        return neg(ERANGE);
    }
    if p.space.copy_out(gva(buf), b"/\0") { 2 } else { neg(EFAULT) }
}
