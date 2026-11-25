// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! The boot image: a ustar archive the host hands over, imported into [`crate::tmpfs`] at boot.
//!
//! Regular files stay in the archive (the inode points at the bytes, copied only if written); directories are made
//! on demand for every path prefix; symbolic links keep their target; a hard link becomes a second inode over the
//! same archive bytes. Names that use the ustar `prefix` field are joined. No allocation: the archive is walked in
//! place and each path is assembled in a stack buffer.

use crate::mem::Global;
use crate::tmpfs::{self, Ino, Kind, ROOT};

/// Largest archive the host may hand over.
pub const ROOTFS_MAX: usize = 48 << 20;

static BLOB: Global<[u8; ROOTFS_MAX]> = Global::new([0; ROOTFS_MAX]);
static LEN: Global<usize> = Global::new(0);

/// Where the host writes the archive; 0 if `len` does not fit.
pub fn buf(len: usize) -> usize {
    if len > ROOTFS_MAX {
        return 0;
    }
    *LEN.get() = len;
    BLOB.addr()
}

pub fn blob() -> &'static [u8] {
    &BLOB.get()[..*LEN.get()]
}

fn octal(field: &[u8]) -> Option<usize> {
    let mut v = 0usize;
    let mut seen = false;
    for &b in field {
        match b {
            b'0'..=b'7' => {
                v = v.checked_mul(8)?.checked_add(usize::from(b - b'0'))?;
                seen = true;
            }
            b' ' | 0 if seen => break,
            b' ' | 0 => {}
            _ => return None,
        }
    }
    Some(v)
}

fn cstr(field: &[u8]) -> &[u8] {
    &field[..field.iter().position(|c| *c == 0).unwrap_or(field.len())]
}

/// Walks `path` (no leading slash needed) from the root, making missing directories; the last component's parent
/// and name.
fn parent_of(path: &[u8], now: u64) -> Option<(Ino, &[u8])> {
    let mut cur = ROOT;
    let mut rest = path;
    loop {
        while let Some(r) = rest.strip_prefix(b"/") {
            rest = r;
        }
        while let Some(r) = rest.strip_prefix(b"./") {
            rest = r;
        }
        let slash = rest.iter().position(|c| *c == b'/');
        let Some(slash) = slash else { return Some((cur, rest)) };
        let comp = &rest[..slash];
        rest = &rest[slash + 1..];
        if comp.is_empty() || comp == b"." {
            continue;
        }
        cur = match tmpfs::lookup(cur, comp) {
            Some(i) if tmpfs::kind(i) == Kind::Dir => i,
            Some(_) => return None,
            None => tmpfs::create(cur, comp, Kind::Dir, 0o755, now).ok()?,
        };
    }
}

/// Imports the archive into the tmpfs. Returns the number of entries imported.
pub fn import(now: u64) -> usize {
    let b = blob();
    let (mut off, mut count) = (0usize, 0usize);
    while let Some(h) = b.get(off..off + 512) {
        if h.iter().all(|x| *x == 0) {
            break;
        }
        let Some(size) = octal(&h[124..136]) else { break };
        let mode = (octal(&h[100..108]).unwrap_or(0o644) & 0o7777) as u16;
        let typ = h[156];
        let start = off + 512;
        let Some(next) = start.checked_add(size.div_ceil(512) * 512) else { break };
        off = next;

        let mut path = [0u8; 512];
        let (prefix, name) = (cstr(&h[345..500]), cstr(&h[..100]));
        let mut n = if prefix.is_empty() {
            0
        } else {
            path[..prefix.len()].copy_from_slice(prefix);
            path[prefix.len()] = b'/';
            prefix.len() + 1
        };
        path[n..n + name.len()].copy_from_slice(name);
        n += name.len();
        let mut full = &path[..n];
        while let Some(r) = full.strip_suffix(b"/") {
            full = r;
        }
        let Some((dir, leaf)) = parent_of(full, now) else { continue };
        if leaf.is_empty() || leaf == b"." {
            continue; // the root itself
        }
        let uid = octal(&h[108..116]).unwrap_or(0) as u32;
        let gid = octal(&h[116..124]).unwrap_or(0) as u32;
        let made = match typ {
            b'5' => match tmpfs::lookup(dir, leaf) {
                Some(i) => Ok(i),
                None => tmpfs::create(dir, leaf, Kind::Dir, mode, now),
            },
            b'0' | 0 if start + size <= b.len() => tmpfs::create(dir, leaf, Kind::File, mode, now).inspect(|i| tmpfs::set_archive_backing(*i, start, size)),
            b'2' => tmpfs::create(dir, leaf, Kind::Symlink, 0o777, now).inspect(|i| {
                let _ = tmpfs::write(*i, 0, cstr(&h[157..257]), now);
            }),
            b'1' => {
                // A hard link: the same archive bytes under a second name.
                let target = cstr(&h[157..257]);
                let mut t = target;
                while let Some(r) = t.strip_prefix(b"./") {
                    t = r;
                }
                let found = parent_of(t, now).and_then(|(d, l)| tmpfs::lookup(d, l)).and_then(tmpfs::archive_range);
                match found {
                    Some((s, len)) => tmpfs::create(dir, leaf, Kind::File, mode, now).inspect(|i| tmpfs::set_archive_backing(*i, s, len)),
                    None => continue,
                }
            }
            _ => continue,
        };
        if let Ok(i) = made {
            let node = tmpfs::get(i);
            node.uid = uid;
            node.gid = gid;
            count += 1;
        }
    }
    count + devices(now)
}

/// Makes `/dev` and its character devices if the archive did not.
fn devices(now: u64) -> usize {
    let dir = tmpfs::lookup(ROOT, b"dev").or_else(|| tmpfs::create(ROOT, b"dev", Kind::Dir, 0o755, now).ok());
    let Some(dir) = dir else { return 0 };
    let mut made = 0;
    for (name, dev) in [(&b"null"[..], tmpfs::DEV_NULL), (b"zero", tmpfs::DEV_ZERO), (b"random", tmpfs::DEV_RANDOM), (b"urandom", tmpfs::DEV_RANDOM), (b"tty", tmpfs::DEV_TTY), (b"console", tmpfs::DEV_TTY)] {
        if tmpfs::lookup(dir, name).is_none()
            && let Ok(i) = tmpfs::create(dir, name, Kind::Char, 0o666, now)
        {
            tmpfs::get(i).size = dev;
            made += 1;
        }
    }
    made
}
