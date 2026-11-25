// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! A writable in-memory file system with no heap: a static table of 4096 inodes, file data in 4 KiB frames from
//! [`crate::mem`].
//!
//! An inode carries its own name and parent, so a directory is the set of inodes whose `parent` it is: a lookup is
//! a scan, which is fine for the thousands of files a package database holds and costs no allocation. The price is
//! that there are no hard links (`link` is `EPERM`). File data lives in frames reached through 12 direct slots, one
//! indirect frame and one double-indirect frame (a file may be 1 GiB; a hole reads as zeros). The boot archive's
//! files stay in the archive (`Backing::Archive`, read in place) until first written, when they are copied into
//! frames.
//!
//! Callers get errnos as `u64`; this module knows nothing about processes or descriptors.

use crate::mem::{self, Global, PAGE};
use akuma_primitives::addr::PhysAddr;

pub const NINODE: usize = 4096;
pub const NAME_MAX: usize = 255;
pub type Ino = u16;
pub const ROOT: Ino = 0;

const DIRECT: usize = 12;
const PER_FRAME: u64 = PAGE / 8;
/// The most pages a file can address.
const MAX_PAGES: u64 = DIRECT as u64 + PER_FRAME + PER_FRAME * PER_FRAME;

pub const ENOENT: u64 = 2;
pub const EEXIST: u64 = 17;
pub const ENOTDIR: u64 = 20;
pub const EISDIR: u64 = 21;
pub const EINVAL: u64 = 22;
pub const ENOSPC: u64 = 28;
pub const ENAMETOOLONG: u64 = 36;
pub const ENOTEMPTY: u64 = 39;
pub const EFBIG: u64 = 27;

pub const DEV_NULL: u64 = 1;
pub const DEV_ZERO: u64 = 2;
pub const DEV_RANDOM: u64 = 3;
pub const DEV_TTY: u64 = 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Free,
    File,
    Dir,
    Symlink,
    /// A character device (`/dev/null` and friends); `size` holds the device number ([`DEV_NULL`], ...).
    Char,
}

#[derive(Clone, Copy)]
enum Backing {
    Pages,
    /// Bytes of the boot archive, read in place until the first write.
    Archive { start: usize, len: usize },
}

pub struct Inode {
    pub kind: Kind,
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub mtime: u64,
    pub parent: Ino,
    /// Open descriptors and working directories that name this inode; it is freed when unlinked and at zero.
    pub opens: u16,
    unlinked: bool,
    name_len: u8,
    name: [u8; NAME_MAX],
    backing: Backing,
    direct: [u64; DIRECT],
    ind: u64,
    dind: u64,
}

impl Inode {
    const FREE: Self = Self {
        kind: Kind::Free,
        mode: 0,
        uid: 0,
        gid: 0,
        size: 0,
        mtime: 0,
        parent: 0,
        opens: 0,
        unlinked: false,
        name_len: 0,
        name: [0; NAME_MAX],
        backing: Backing::Pages,
        direct: [0; DIRECT],
        ind: 0,
        dind: 0,
    };

    #[must_use]
    pub fn is_unlinked(&self) -> bool {
        self.unlinked
    }

    #[must_use]
    pub fn name(&self) -> &[u8] {
        &self.name[..usize::from(self.name_len)]
    }
}

static INODES: Global<[Inode; NINODE]> = Global::new([Inode::FREE; NINODE]);
static INODE_COUNT: Global<usize> = Global::new(0);

fn table() -> &'static mut [Inode; NINODE] {
    INODES.get()
}

/// Makes the root directory. Call once, after [`mem::init`].
pub fn init(now: u64) {
    let root = &mut table()[0];
    *root = Inode::FREE;
    root.kind = Kind::Dir;
    root.mode = 0o755;
    root.mtime = now;
    *INODE_COUNT.get() = 1;
}

#[must_use]
pub fn get(ino: Ino) -> &'static mut Inode {
    &mut table()[usize::from(ino)]
}

/// Number of inodes in use.
#[must_use]
pub fn used() -> usize {
    *INODE_COUNT.get()
}

#[must_use]
pub fn kind(ino: Ino) -> Kind {
    get(ino).kind
}

/// The child of `dir` called `name`.
#[must_use]
pub fn lookup(dir: Ino, name: &[u8]) -> Option<Ino> {
    table()
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, n)| n.kind != Kind::Free && !n.unlinked && n.parent == dir && n.name() == name)
        .map(|(i, _)| i as Ino)
}

/// A new, empty inode of `kind` named `name` under `dir`.
pub fn create(dir: Ino, name: &[u8], kind: Kind, mode: u16, now: u64) -> Result<Ino, u64> {
    if get(dir).kind != Kind::Dir {
        return Err(ENOTDIR);
    }
    if name.is_empty() || name.len() > NAME_MAX {
        return Err(if name.is_empty() { ENOENT } else { ENAMETOOLONG });
    }
    if lookup(dir, name).is_some() {
        return Err(EEXIST);
    }
    let Some(i) = table().iter().skip(1).position(|n| n.kind == Kind::Free).map(|i| i + 1) else { return Err(ENOSPC) };
    let n = &mut table()[i];
    *n = Inode::FREE;
    n.kind = kind;
    n.mode = mode;
    n.mtime = now;
    n.parent = dir;
    n.name_len = name.len() as u8;
    n.name[..name.len()].copy_from_slice(name);
    *INODE_COUNT.get() += 1;
    get(dir).mtime = now;
    Ok(i as Ino)
}

/// True if directory `dir` has no children.
#[must_use]
pub fn is_empty_dir(dir: Ino) -> bool {
    !table().iter().skip(1).any(|n| n.kind != Kind::Free && !n.unlinked && n.parent == dir)
}

/// Removes the name of a file or symlink, or of an empty directory. The inode lives on while it is open.
pub fn unlink(ino: Ino, now: u64) -> Result<(), u64> {
    let n = get(ino);
    if ino == ROOT {
        return Err(EINVAL);
    }
    if n.kind == Kind::Dir && !is_empty_dir(ino) {
        return Err(ENOTEMPTY);
    }
    n.unlinked = true;
    let parent = n.parent;
    get(parent).mtime = now;
    reap(ino);
    Ok(())
}

fn reap(ino: Ino) {
    let n = get(ino);
    if n.unlinked && n.opens == 0 && n.kind != Kind::Free {
        free_data(ino, 0);
        *n = Inode::FREE;
        *INODE_COUNT.get() -= 1;
    }
}

/// An open descriptor or a working directory starts or stops naming `ino`.
pub fn hold(ino: Ino) {
    let n = get(ino);
    n.opens = n.opens.saturating_add(1);
}

pub fn release(ino: Ino) {
    let n = get(ino);
    n.opens = n.opens.saturating_sub(1);
    reap(ino);
}

/// Moves `ino` to `new_dir`/`new_name`, replacing an existing target of a compatible kind.
pub fn rename(ino: Ino, new_dir: Ino, new_name: &[u8], now: u64) -> Result<(), u64> {
    if new_name.is_empty() || new_name.len() > NAME_MAX {
        return Err(if new_name.is_empty() { ENOENT } else { ENAMETOOLONG });
    }
    if get(new_dir).kind != Kind::Dir {
        return Err(ENOTDIR);
    }
    // A directory cannot move under itself.
    let mut up = new_dir;
    while up != ROOT {
        if up == ino {
            return Err(EINVAL);
        }
        up = get(up).parent;
    }
    if let Some(target) = lookup(new_dir, new_name) {
        if target == ino {
            return Ok(());
        }
        match (get(ino).kind, get(target).kind) {
            (Kind::Dir, Kind::Dir) => {}
            (Kind::Dir, _) => return Err(ENOTDIR),
            (_, Kind::Dir) => return Err(EISDIR),
            _ => {}
        }
        unlink(target, now)?;
    }
    let n = get(ino);
    let old_parent = n.parent;
    n.parent = new_dir;
    n.name_len = new_name.len() as u8;
    n.name[..new_name.len()].copy_from_slice(new_name);
    get(old_parent).mtime = now;
    get(new_dir).mtime = now;
    Ok(())
}

// ---- data ----

/// Makes the archive's bytes the file's contents without copying them.
pub fn set_archive_backing(ino: Ino, start: usize, len: usize) {
    let n = get(ino);
    n.backing = Backing::Archive { start, len };
    n.size = len as u64;
}

/// The archive range `(start, len)` a file still reads from.
#[must_use]
pub fn archive_range(ino: Ino) -> Option<(usize, usize)> {
    match get(ino).backing {
        Backing::Archive { start, len } => Some((start, len)),
        Backing::Pages => None,
    }
}

/// The file's bytes in place, if they are all in one slice (the archive-backed case).
#[must_use]
pub fn contiguous(ino: Ino) -> Option<&'static [u8]> {
    match get(ino).backing {
        Backing::Archive { start, len } => Some(&crate::rootfs::blob()[start..start + len]),
        Backing::Pages => None,
    }
}

/// The frame holding page `idx` of the file, allocating it (and any table frame) when `alloc`.
fn page(ino: Ino, idx: u64, alloc: bool) -> Option<PhysAddr> {
    let n = get(ino);
    if idx >= MAX_PAGES {
        return None;
    }
    let fetch = |slot: &mut u64| -> Option<PhysAddr> {
        if *slot == 0 {
            if !alloc {
                return None;
            }
            *slot = mem::alloc_frame()?.get();
        }
        Some(PhysAddr::new(*slot))
    };
    // A slot inside a table frame: read it, or fill it.
    let in_table = |table: PhysAddr, i: u64| -> Option<PhysAddr> {
        let at = table + i * 8;
        let mut v = mem::read64(at)?;
        if v == 0 {
            if !alloc {
                return None;
            }
            v = mem::alloc_frame()?.get();
            if !mem::write64(at, v) {
                return None;
            }
        }
        Some(PhysAddr::new(v))
    };
    if (idx as usize) < DIRECT {
        return fetch(&mut n.direct[idx as usize]);
    }
    let idx = idx - DIRECT as u64;
    if idx < PER_FRAME {
        let table = fetch(&mut n.ind)?;
        return in_table(table, idx);
    }
    let idx = idx - PER_FRAME;
    let top = fetch(&mut n.dind)?;
    let second = in_table(top, idx / PER_FRAME)?;
    in_table(second, idx % PER_FRAME)
}

/// Copies an archive-backed file into frames so that it can be written.
fn materialize(ino: Ino) -> Result<(), u64> {
    let Backing::Archive { start, len } = get(ino).backing else { return Ok(()) };
    get(ino).backing = Backing::Pages;
    let src = &crate::rootfs::blob()[start..start + len];
    for (i, chunk) in src.chunks(PAGE as usize).enumerate() {
        let Some(frame) = page(ino, i as u64, true) else {
            free_data(ino, 0);
            get(ino).backing = Backing::Archive { start, len };
            return Err(ENOSPC);
        };
        if !mem::write_bytes(frame, chunk) {
            return Err(ENOSPC);
        }
    }
    Ok(())
}

/// Reads up to `out.len()` bytes at `off`; the count (0 at or past the end).
pub fn read(ino: Ino, off: u64, out: &mut [u8]) -> usize {
    let size = get(ino).size;
    if off >= size {
        return 0;
    }
    let want = (out.len() as u64).min(size - off) as usize;
    if let Backing::Archive { start, .. } = get(ino).backing {
        let s = start + off as usize;
        out[..want].copy_from_slice(&crate::rootfs::blob()[s..s + want]);
        return want;
    }
    let mut done = 0;
    while done < want {
        let at = off + done as u64;
        let in_page = (at % PAGE) as usize;
        let n = (PAGE as usize - in_page).min(want - done);
        match page(ino, at / PAGE, false) {
            Some(frame) => {
                if !mem::read_bytes(frame + in_page as u64, &mut out[done..done + n]) {
                    break;
                }
            }
            None => out[done..done + n].fill(0), // a hole
        }
        done += n;
    }
    done
}

/// Writes `data` at `off`, growing the file; the count written (short if the frames run out).
pub fn write(ino: Ino, off: u64, data: &[u8], now: u64) -> Result<usize, u64> {
    if off.checked_add(data.len() as u64).is_none_or(|end| end > MAX_PAGES * PAGE) {
        return Err(EFBIG);
    }
    materialize(ino)?;
    let mut done = 0;
    while done < data.len() {
        let at = off + done as u64;
        let in_page = (at % PAGE) as usize;
        let n = (PAGE as usize - in_page).min(data.len() - done);
        let Some(frame) = page(ino, at / PAGE, true) else { break };
        if !mem::write_bytes(frame + in_page as u64, &data[done..done + n]) {
            break;
        }
        done += n;
    }
    let node = get(ino);
    node.size = node.size.max(off + done as u64);
    node.mtime = now;
    if done == 0 && !data.is_empty() { Err(ENOSPC) } else { Ok(done) }
}

/// Sets the length: shrinking frees the pages past it, growing leaves a hole.
pub fn truncate(ino: Ino, len: u64, now: u64) -> Result<(), u64> {
    if len > MAX_PAGES * PAGE {
        return Err(EFBIG);
    }
    if len > 0 && len < get(ino).size {
        materialize(ino)?;
    }
    if len < get(ino).size {
        if matches!(get(ino).backing, Backing::Archive { .. }) {
            get(ino).backing = Backing::Pages; // truncating to 0: nothing to keep
        }
        // Zero the tail of the last kept page, so a later growth reads zeros, then free the rest.
        if !len.is_multiple_of(PAGE)
            && let Some(frame) = page(ino, len / PAGE, false)
        {
            let keep = (len % PAGE) as usize;
            let zeros = [0u8; PAGE as usize];
            let _ = mem::write_bytes(frame + keep as u64, &zeros[keep..]);
        }
        free_data(ino, len.div_ceil(PAGE));
    }
    let n = get(ino);
    n.size = len;
    n.mtime = now;
    Ok(())
}

/// Frees the file's pages from page `from` on (and the table frames that become empty).
fn free_data(ino: Ino, from: u64) {
    let n = get(ino);
    for slot in n.direct.iter_mut().skip((from as usize).min(DIRECT)) {
        if *slot != 0 {
            mem::free_frame(PhysAddr::new(*slot));
            *slot = 0;
        }
    }
    let ind_from = from.saturating_sub(DIRECT as u64);
    n.ind = free_table(n.ind, ind_from, 1);
    let dind_from = ind_from.saturating_sub(PER_FRAME);
    n.dind = free_table(n.dind, dind_from, 2);
    if from == 0 {
        n.backing = Backing::Pages;
    }
}

/// Frees entries `from..` of the table frame `t` (`levels` deep: 1 = entries are data pages); returns the table's
/// new address, 0 if it is now empty and was freed.
fn free_table(t: u64, from: u64, levels: u32) -> u64 {
    if t == 0 {
        return 0;
    }
    let span = if levels == 2 { PER_FRAME } else { 1 };
    let table = PhysAddr::new(t);
    let mut any = false;
    for i in 0..PER_FRAME {
        let Some(v) = mem::read64(table + i * 8) else { continue };
        if v == 0 {
            continue;
        }
        let first = i * span;
        if first + span <= from {
            any = true; // wholly kept
        } else if levels == 2 {
            let keep = free_table(v, from.saturating_sub(first), 1);
            let _ = mem::write64(table + i * 8, keep);
            any |= keep != 0;
        } else {
            mem::free_frame(PhysAddr::new(v));
            let _ = mem::write64(table + i * 8, 0);
        }
    }
    if any {
        t
    } else {
        mem::free_frame(table);
        0
    }
}
