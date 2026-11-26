// SPDX-License-Identifier: BSD-2-Clause
// Copyright (C) 2026 Akuma contributors
//! Walks ustar in place. Regular-file inodes borrow data from the archive.

use super::{Frames, Ino, Kind, ROOT, RootFs};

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
fn parent_of<'p, F: Frames>(fs: &mut RootFs<'_, F>, path: &'p [u8], now: u64) -> Option<(Ino, &'p [u8])> {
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
        cur = match fs.lookup(cur, comp) {
            Some(i) if fs.kind(i) == Kind::Dir => i,
            Some(_) => return None,
            None => fs.create(cur, comp, Kind::Dir, 0o755, now).ok()?,
        };
    }
}

/// Imports the archive into the tmpfs. Returns the number of entries imported.
pub fn import<F: Frames>(fs: &mut RootFs<'_, F>, b: &[u8], now: u64) -> usize {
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
        let Some((dir, leaf)) = parent_of(fs, full, now) else { continue };
        if leaf.is_empty() || leaf == b"." {
            continue; // the root itself
        }
        let uid = octal(&h[108..116]).unwrap_or(0) as u32;
        let gid = octal(&h[116..124]).unwrap_or(0) as u32;
        let made = match typ {
            b'5' => match fs.lookup(dir, leaf) {
                Some(i) => Ok(i),
                None => fs.create(dir, leaf, Kind::Dir, mode, now),
            },
            b'0' | 0 if start + size <= b.len() => fs.create(dir, leaf, Kind::File, mode, now).inspect(|i| fs.set_archive_backing(*i, start, size)),
            b'2' => fs.create(dir, leaf, Kind::Symlink, 0o777, now).inspect(|i| {
                let _ = fs.write(*i, 0, cstr(&h[157..257]), now);
            }),
            b'1' => {
                // A hard link: the same archive bytes under a second name.
                let target = cstr(&h[157..257]);
                let mut t = target;
                while let Some(r) = t.strip_prefix(b"./") {
                    t = r;
                }
                let found = parent_of(fs, t, now).and_then(|(d, l)| fs.lookup(d, l)).and_then(|i| fs.archive_range(i));
                match found {
                    Some((s, len)) => fs.create(dir, leaf, Kind::File, mode, now).inspect(|i| fs.set_archive_backing(*i, s, len)),
                    None => continue,
                }
            }
            _ => continue,
        };
        if let Ok(i) = made {
            let node = fs.get_mut(i);
            node.uid = uid;
            node.gid = gid;
            count += 1;
        }
    }
    count
}
