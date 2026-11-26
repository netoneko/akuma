// SPDX-License-Identifier: BSD-2-Clause
// Copyright (C) 2026 Akuma contributors
//! A writable in-memory file system with no heap: a static table of 4096 inodes, file data in 4 KiB frames from
//! a caller-supplied [`Frames`] backend.
//!
//! An inode carries its own name and parent, so a directory is the set of inodes whose `parent` it is: a lookup is
//! a scan, which is fine for the thousands of files a package database holds and costs no allocation. The price is
//! that there are no hard links (`link` is `EPERM`). File data lives in frames reached through 12 direct slots, one
//! indirect frame and one double-indirect frame (a file may be 1 GiB; a hole reads as zeros). The boot archive's
//! files stay in the archive (`Backing::Archive`, read in place) until first written, when they are copied into
//! frames.
//!
//! Callers get errnos as `u64`; this module knows nothing about processes or descriptors.

#![no_std]
#![forbid(unsafe_code)]

mod archive;

use akuma_primitives::addr::{PAGE_SIZE, PhysAddr};

const PAGE: u64 = PAGE_SIZE as u64;
const MAX_LINKS: u32 = 8;
const ELOOP: u64 = 40;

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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Free,
    File,
    Dir,
    Symlink,
    /// A character device. The caller stores its device number in `size`.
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
    opens: u16,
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
    pub fn name(&self) -> &[u8] {
        &self.name[..usize::from(self.name_len)]
    }
}

/// Zeroed 4 KiB frames and the byte and word accesses within them.
pub trait Frames: Sized {
    const INITIAL: Self;

    fn alloc_frame(&self) -> Option<PhysAddr>;
    fn free_frame(&self, frame: PhysAddr);
    fn read64(&self, at: PhysAddr) -> Option<u64>;
    fn write64(&self, at: PhysAddr, value: u64) -> bool;
    fn read_bytes(&self, at: PhysAddr, out: &mut [u8]) -> bool;
    fn write_bytes(&self, at: PhysAddr, data: &[u8]) -> bool;
}

/// The inode table and frame backend. Keep the table in static storage on small stacks.
pub struct RootFs<'a, F> {
    archive: Option<&'a [u8]>,
    inodes: [Inode; NINODE],
    used: usize,
    frames: F,
}

impl<'a, F: Frames> RootFs<'a, F> {
    #[allow(clippy::large_stack_arrays)] // Used to initialize static inode storage.
    pub const EMPTY: Self = Self {
        archive: None,
        inodes: [const { Inode::FREE }; NINODE],
        used: 0,
        frames: F::INITIAL,
    };

    /// Mounts the archive into an empty filesystem. Returns the number of imported entries.
    pub fn mount(&mut self, archive: &'a [u8], now: u64) -> usize {
        self.archive = Some(archive);
        let root = self.get_mut(ROOT);
        root.kind = Kind::Dir;
        root.mode = 0o755;
        root.mtime = now;
        self.used = 1;
        archive::import(self, archive, now)
    }

    #[must_use]
    pub fn get(&self, ino: Ino) -> &Inode {
        &self.inodes[usize::from(ino)]
    }

    pub fn get_mut(&mut self, ino: Ino) -> &mut Inode {
        &mut self.inodes[usize::from(ino)]
    }

    /// Number of inodes in use.
    #[must_use]
    pub fn used(&self) -> usize {
        self.used
    }

    /// Children of `dir` in inode order, starting at `first`.
    pub fn children(&self, dir: Ino, first: usize) -> impl Iterator<Item = (Ino, &Inode)> {
        self.inodes.iter().enumerate().skip(first.max(1))
            .filter(move |(_, n)| n.kind != Kind::Free && !n.unlinked && n.parent == dir)
            .map(|(i, n)| (i as Ino, n))
    }

    /// Writes the absolute path and its terminating NUL into the end of `out`.
    pub fn path<'b>(&self, mut ino: Ino, out: &'b mut [u8]) -> Result<&'b [u8], u64> {
        let Some((nul, path)) = out.split_last_mut() else { return Err(ENAMETOOLONG) };
        *nul = 0;
        let mut start = path.len();
        while ino != ROOT {
            let node = self.get(ino);
            let name = node.name();
            let end = start;
            start = start.checked_sub(name.len() + 1).ok_or(ENAMETOOLONG)?;
            path[start] = b'/';
            path[start + 1..end].copy_from_slice(name);
            ino = node.parent;
        }
        if start == path.len() {
            start = start.checked_sub(1).ok_or(ENAMETOOLONG)?;
            path[start] = b'/';
        }
        Ok(&out[start..])
    }

    /// Resolves a path from `start`, or from the root if it begins with `/`.
    pub fn resolve(&mut self, start: Ino, path: &[u8], follow_last: bool) -> Result<Ino, u64> {
        self.walk(start, path, follow_last, 0)
    }

    fn walk(&mut self, start: Ino, path: &[u8], follow_last: bool, depth: u32) -> Result<Ino, u64> {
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
                b".." => cur = self.get(cur).parent,
                name => {
                    if self.kind(cur) != Kind::Dir {
                        return Err(ENOTDIR);
                    }
                    let mut child = self.lookup(cur, name).ok_or(ENOENT)?;
                    if self.kind(child) == Kind::Symlink && (!last || follow_last) {
                        if depth >= MAX_LINKS {
                            return Err(ELOOP);
                        }
                        let mut target = [0u8; 256];
                        let n = self.read(child, 0, &mut target);
                        child = self.walk(cur, &target[..n], true, depth + 1)?;
                    }
                    if !last && self.kind(child) != Kind::Dir {
                        return Err(ENOTDIR);
                    }
                    cur = child;
                }
            }
        }
    }

    #[must_use]
    pub fn kind(&self, ino: Ino) -> Kind {
        self.get(ino).kind
    }

    /// The child of `dir` called `name`.
    #[must_use]
    pub fn lookup(&self, dir: Ino, name: &[u8]) -> Option<Ino> {
        self.children(dir, 1).find(|(_, n)| n.name() == name).map(|(i, _)| i)
    }

    /// A new, empty inode of `kind` named `name` under `dir`.
    pub fn create(&mut self, dir: Ino, name: &[u8], kind: Kind, mode: u16, now: u64) -> Result<Ino, u64> {
        if self.get(dir).kind != Kind::Dir {
            return Err(ENOTDIR);
        }
        if name.is_empty() || name.len() > NAME_MAX {
            return Err(if name.is_empty() { ENOENT } else { ENAMETOOLONG });
        }
        if self.lookup(dir, name).is_some() {
            return Err(EEXIST);
        }
        let Some(i) = self.inodes.iter().skip(1).position(|n| n.kind == Kind::Free).map(|i| i + 1) else { return Err(ENOSPC) };
        let n = &mut self.inodes[i];
        *n = Inode::FREE;
        n.kind = kind;
        n.mode = mode;
        n.mtime = now;
        n.parent = dir;
        n.name_len = name.len() as u8;
        n.name[..name.len()].copy_from_slice(name);
        self.used += 1;
        self.get_mut(dir).mtime = now;
        Ok(i as Ino)
    }

    fn is_empty_dir(&self, dir: Ino) -> bool {
        self.children(dir, 1).next().is_none()
    }

    /// Removes a name. The inode lives on while it is open.
    pub fn unlink(&mut self, ino: Ino, now: u64) -> Result<(), u64> {
        if ino == ROOT {
            return Err(EINVAL);
        }
        if self.get(ino).kind == Kind::Dir && !self.is_empty_dir(ino) {
            return Err(ENOTEMPTY);
        }
        let n = self.get_mut(ino);
        n.unlinked = true;
        let parent = n.parent;
        self.get_mut(parent).mtime = now;
        self.reap(ino);
        Ok(())
    }

    fn reap(&mut self, ino: Ino) {
        let n = self.get(ino);
        if n.unlinked && n.opens == 0 && n.kind != Kind::Free {
            self.free_data(ino, 0);
            *self.get_mut(ino) = Inode::FREE;
            self.used -= 1;
        }
    }

    /// An open descriptor or a working directory starts or stops naming `ino`.
    pub fn hold(&mut self, ino: Ino) {
        let n = self.get_mut(ino);
        n.opens = n.opens.saturating_add(1);
    }

    pub fn release(&mut self, ino: Ino) {
        let n = self.get_mut(ino);
        n.opens = n.opens.saturating_sub(1);
        self.reap(ino);
    }

    /// Moves `ino` to `new_dir`/`new_name`, replacing an existing target of a compatible kind.
    pub fn rename(&mut self, ino: Ino, new_dir: Ino, new_name: &[u8], now: u64) -> Result<(), u64> {
        if new_name.is_empty() || new_name.len() > NAME_MAX {
            return Err(if new_name.is_empty() { ENOENT } else { ENAMETOOLONG });
        }
        if self.get(new_dir).kind != Kind::Dir {
            return Err(ENOTDIR);
        }
        // A directory cannot move under itself.
        let mut up = new_dir;
        while up != ROOT {
            if up == ino {
                return Err(EINVAL);
            }
            up = self.get(up).parent;
        }
        if let Some(target) = self.lookup(new_dir, new_name) {
            if target == ino {
                return Ok(());
            }
            match (self.get(ino).kind, self.get(target).kind) {
                (Kind::Dir, Kind::Dir) => {}
                (Kind::Dir, _) => return Err(ENOTDIR),
                (_, Kind::Dir) => return Err(EISDIR),
                _ => {}
            }
            self.unlink(target, now)?;
        }
        let n = self.get_mut(ino);
        let old_parent = n.parent;
        n.parent = new_dir;
        n.name_len = new_name.len() as u8;
        n.name[..new_name.len()].copy_from_slice(new_name);
        self.get_mut(old_parent).mtime = now;
        self.get_mut(new_dir).mtime = now;
        Ok(())
    }

    // ---- data ----

    /// Makes the archive's bytes the file's contents without copying them.
    fn set_archive_backing(&mut self, ino: Ino, start: usize, len: usize) {
        let n = self.get_mut(ino);
        n.backing = Backing::Archive { start, len };
        n.size = len as u64;
    }

    /// The archive range `(start, len)` a file still reads from.
    #[must_use]
    fn archive_range(&self, ino: Ino) -> Option<(usize, usize)> {
        match self.get(ino).backing {
            Backing::Archive { start, len } => Some((start, len)),
            Backing::Pages => None,
        }
    }

    /// The file's bytes in place while it is archive-backed.
    #[must_use]
    pub fn contiguous(&self, ino: Ino) -> Option<&'a [u8]> {
        let (start, len) = self.archive_range(ino)?;
        self.archive?.get(start..start + len)
    }

    /// The frame holding page `idx` of the file, allocating it (and any table frame) when `alloc`.
    fn page(&mut self, ino: Ino, idx: u64, alloc: bool) -> Option<PhysAddr> {
        let frames = &self.frames;
        let n = &mut self.inodes[usize::from(ino)];
        if idx >= MAX_PAGES {
            return None;
        }
        let fetch = |slot: &mut u64| -> Option<PhysAddr> {
            if *slot == 0 {
                if !alloc {
                    return None;
                }
                *slot = frames.alloc_frame()?.get();
            }
            Some(PhysAddr::new(*slot))
        };
        // A slot inside a table frame: read it, or fill it.
        let in_table = |table: PhysAddr, i: u64| -> Option<PhysAddr> {
            let at = table + i * 8;
            let mut v = frames.read64(at)?;
            if v == 0 {
                if !alloc {
                    return None;
                }
                v = frames.alloc_frame()?.get();
                if !frames.write64(at, v) {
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
    fn materialize(&mut self, ino: Ino) -> Result<(), u64> {
        let Backing::Archive { start, len } = self.get(ino).backing else { return Ok(()) };
        self.get_mut(ino).backing = Backing::Pages;
        let src = &self.archive.expect("archive-backed inode")[start..start + len];
        for (i, chunk) in src.chunks(PAGE as usize).enumerate() {
            let Some(frame) = self.page(ino, i as u64, true) else {
                self.free_data(ino, 0);
                self.get_mut(ino).backing = Backing::Archive { start, len };
                return Err(ENOSPC);
            };
            if !self.frames.write_bytes(frame, chunk) {
                return Err(ENOSPC);
            }
        }
        Ok(())
    }

    /// Reads up to `out.len()` bytes at `off`; the count (0 at or past the end).
    pub fn read(&mut self, ino: Ino, off: u64, out: &mut [u8]) -> usize {
        let size = self.get(ino).size;
        if off >= size {
            return 0;
        }
        let want = (out.len() as u64).min(size - off) as usize;
        if let Backing::Archive { start, .. } = self.get(ino).backing {
            let s = start + off as usize;
            out[..want].copy_from_slice(&self.archive.expect("archive-backed inode")[s..s + want]);
            return want;
        }
        let mut done = 0;
        while done < want {
            let at = off + done as u64;
            let in_page = (at % PAGE) as usize;
            let n = (PAGE as usize - in_page).min(want - done);
            match self.page(ino, at / PAGE, false) {
                Some(frame) => {
                    if !self.frames.read_bytes(frame + in_page as u64, &mut out[done..done + n]) {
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
    pub fn write(&mut self, ino: Ino, off: u64, data: &[u8], now: u64) -> Result<usize, u64> {
        if off.checked_add(data.len() as u64).is_none_or(|end| end > MAX_PAGES * PAGE) {
            return Err(EFBIG);
        }
        self.materialize(ino)?;
        let mut done = 0;
        while done < data.len() {
            let at = off + done as u64;
            let in_page = (at % PAGE) as usize;
            let n = (PAGE as usize - in_page).min(data.len() - done);
            let Some(frame) = self.page(ino, at / PAGE, true) else { break };
            if !self.frames.write_bytes(frame + in_page as u64, &data[done..done + n]) {
                break;
            }
            done += n;
        }
        let node = self.get_mut(ino);
        node.size = node.size.max(off + done as u64);
        node.mtime = now;
        if done == 0 && !data.is_empty() { Err(ENOSPC) } else { Ok(done) }
    }

    /// Sets the length: shrinking frees the pages past it, growing leaves a hole.
    pub fn truncate(&mut self, ino: Ino, len: u64, now: u64) -> Result<(), u64> {
        if len > MAX_PAGES * PAGE {
            return Err(EFBIG);
        }
        if len > 0 && len < self.get(ino).size {
            self.materialize(ino)?;
        }
        if len < self.get(ino).size {
            if matches!(self.get(ino).backing, Backing::Archive { .. }) {
                self.get_mut(ino).backing = Backing::Pages; // truncating to 0: nothing to keep
            }
            // Zero the tail of the last kept page, so a later growth reads zeros, then free the rest.
            if !len.is_multiple_of(PAGE)
                && let Some(frame) = self.page(ino, len / PAGE, false)
            {
                let keep = (len % PAGE) as usize;
                let zeros = [0u8; PAGE as usize];
                let _ = self.frames.write_bytes(frame + keep as u64, &zeros[keep..]);
            }
            self.free_data(ino, len.div_ceil(PAGE));
        }
        let n = self.get_mut(ino);
        n.size = len;
        n.mtime = now;
        Ok(())
    }

    /// Frees the file's pages from page `from` on (and the table frames that become empty).
    fn free_data(&mut self, ino: Ino, from: u64) {
        let frames = &self.frames;
        let n = &mut self.inodes[usize::from(ino)];
        for slot in n.direct.iter_mut().skip((from as usize).min(DIRECT)) {
            if *slot != 0 {
                frames.free_frame(PhysAddr::new(*slot));
                *slot = 0;
            }
        }
        let ind_from = from.saturating_sub(DIRECT as u64);
        n.ind = Self::free_table(frames, PhysAddr::new(n.ind), ind_from, 1);
        let dind_from = ind_from.saturating_sub(PER_FRAME);
        n.dind = Self::free_table(frames, PhysAddr::new(n.dind), dind_from, 2);
        if from == 0 {
            n.backing = Backing::Pages;
        }
    }

    /// Frees entries `from..` of the table frame `t` (`levels` deep: 1 = entries are data pages); returns the table's
    /// new address, 0 if it is now empty and was freed.
    fn free_table(frames: &F, table: PhysAddr, from: u64, levels: u32) -> u64 {
        if table.get() == 0 {
            return 0;
        }
        let span = if levels == 2 { PER_FRAME } else { 1 };
        let mut any = false;
        for i in 0..PER_FRAME {
            let Some(v) = frames.read64(table + i * 8) else { continue };
            if v == 0 {
                continue;
            }
            let first = i * span;
            if first + span <= from {
                any = true; // wholly kept
            } else if levels == 2 {
                let keep = Self::free_table(frames, PhysAddr::new(v), from.saturating_sub(first), 1);
                let _ = frames.write64(table + i * 8, keep);
                any |= keep != 0;
            } else {
                frames.free_frame(PhysAddr::new(v));
                let _ = frames.write64(table + i * 8, 0);
            }
        }
        if any {
            table.get()
        } else {
            frames.free_frame(table);
            0
        }
    }
}
