// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! The root file system: a read-only ustar archive the host hands over, parsed in place.
//!
//! No allocation and no index: every lookup walks the 512-byte headers of the archive, which is fine for the
//! hundreds of entries a PoC image has and keeps the kernel free of a heap. Directories are the archive's own
//! directory entries plus every path prefix of a file (a tar made with `tar cf x -C dir .` names both; one made
//! from a file list may name only the files). Symbolic links, hard links and names that use the ustar `prefix`
//! field (more than 100 bytes) are skipped: a path through one answers `ENOENT`.
//!
//! This is the stand-in for the work-list item "a file system" in `docs/reference/subsystems/wasm.md`; the real
//! one is `akuma-vfs` over an `akuma-ext2` block device once the kernel has an allocator.

use crate::mem::Global;

/// Largest archive the host may hand over.
pub const ROOTFS_MAX: usize = 32 << 20;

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

fn blob() -> &'static [u8] {
    &BLOB.get()[..*LEN.get()]
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    File,
    Dir,
}

/// A path's node: what it is, and where its bytes are in the archive.
#[derive(Clone, Copy, Debug)]
pub struct Node {
    pub kind: Kind,
    /// Offset of the first data byte in the archive, and its length (0 for a directory).
    pub start: usize,
    pub len: usize,
    /// Permission bits from the header (0o755 for a directory that has no entry of its own).
    pub mode: u32,
    /// Header index + 1; 1 for the root.
    pub ino: u64,
}

struct Entry<'a> {
    /// Normalised: no leading `./` or `/`, no trailing `/`. Empty for the root.
    name: &'a [u8],
    node: Node,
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

fn trim(mut name: &[u8]) -> &[u8] {
    loop {
        if let Some(rest) = name.strip_prefix(b"./") {
            name = rest;
        } else if let Some(rest) = name.strip_prefix(b"/") {
            name = rest;
        } else {
            break;
        }
    }
    while let Some(rest) = name.strip_suffix(b"/") {
        name = rest;
    }
    if name == b"." { b"" } else { name }
}

/// The archive's file and directory entries in order.
fn entries() -> impl Iterator<Item = Entry<'static>> {
    let b = blob();
    let mut off = 0usize;
    let mut index = 0u64;
    core::iter::from_fn(move || {
        loop {
            let h = b.get(off..off + 512)?;
            if h.iter().all(|x| *x == 0) {
                return None;
            }
            let size = octal(&h[124..136])?;
            let mode = octal(&h[100..108]).unwrap_or(0o644) as u32 & 0o7777;
            let kind = h[156];
            let start = off + 512;
            off = start.checked_add(size.div_ceil(512) * 512)?;
            index += 1;
            let name_len = h[..100].iter().position(|c| *c == 0).unwrap_or(100);
            let has_prefix = h[345] != 0;
            let node = |kind, len| Node { kind, start, len, mode, ino: index + 1 };
            match kind {
                b'0' | 0 if !has_prefix && start + size <= b.len() => return Some(Entry { name: trim(&h[..name_len]), node: node(Kind::File, size) }),
                b'5' if !has_prefix => return Some(Entry { name: trim(&h[..name_len]), node: node(Kind::Dir, 0) }),
                _ => {}
            }
        }
    })
}

/// Resolves `path` (absolute, or relative to `/`) to the normalised form `a/b/c` in `out` (`.` and `..` folded,
/// repeated slashes dropped); returns its length, or `None` if it is longer than `out`.
pub fn normalize(path: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut n = 0usize;
    for comp in path.split(|c| *c == b'/') {
        match comp {
            b"" | b"." => {}
            b".." => {
                n = out[..n].iter().rposition(|c| *c == b'/').unwrap_or(0);
            }
            c => {
                if n > 0 {
                    *out.get_mut(n)? = b'/';
                    n += 1;
                }
                out.get_mut(n..n + c.len())?.copy_from_slice(c);
                n += c.len();
            }
        }
    }
    Some(n)
}

/// The node at the normalised path `name`.
#[must_use]
pub fn lookup(name: &[u8]) -> Option<Node> {
    if name.is_empty() {
        return Some(Node { kind: Kind::Dir, start: 0, len: 0, mode: 0o755, ino: 1 });
    }
    let mut implicit = false;
    for e in entries() {
        if e.name == name {
            return Some(e.node);
        }
        if e.name.len() > name.len() && e.name.starts_with(name) && e.name[name.len()] == b'/' {
            implicit = true;
        }
    }
    implicit.then_some(Node { kind: Kind::Dir, start: 0, len: 0, mode: 0o755, ino: 0x1_0000 + name.len() as u64 })
}

/// The children of the directory at the normalised path `dir`: `(name, is_dir)`, each name once, in archive order.
pub fn children(dir: &[u8]) -> impl Iterator<Item = (&'static str, bool)> {
    entries().enumerate().filter_map(move |(i, e)| {
        let rest = if dir.is_empty() { e.name } else { e.name.strip_prefix(dir)?.strip_prefix(b"/")? };
        if rest.is_empty() {
            return None;
        }
        let (child, is_dir) = match rest.iter().position(|c| *c == b'/') {
            Some(slash) => (&rest[..slash], true),
            None => (rest, e.node.kind == Kind::Dir),
        };
        // Report a child at its first mention only (a directory entry, or the first file below an implicit one).
        let first = entries().take(i).all(|p| {
            let prest = if dir.is_empty() { Some(p.name) } else { p.name.strip_prefix(dir).and_then(|r| r.strip_prefix(b"/")) };
            prest.is_none_or(|r| r.split(|c| *c == b'/').next() != Some(child))
        });
        first.then(|| core::str::from_utf8(child).ok().map(|s| (s, is_dir))).flatten()
    })
}

/// The data bytes of a file node.
#[must_use]
pub fn data(n: &Node) -> &'static [u8] {
    &blob()[n.start..n.start + n.len]
}
