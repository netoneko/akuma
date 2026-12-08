//! In-memory filesystem: what `mount -t tmpfs` gives, and where `memfd_create` puts its files (`/dev/shm`).
//!
//! Directories are a path tree. Every regular file is an **inode** in one table that the tree's entries name, so a file keeps
//! its number across `rename` and outlives its name: an fd or a mapping holds an [`InodePin`](akuma_primitives::InodePin)
//! on it, the by-inode operations (`read_at_by_inode`, `write_at_by_inode`, `truncate_by_inode`, ...) reach it after `unlink`,
//! and `unlink` of a pinned inode only drops the name; the data goes when the last pin does. That is the contract ext2 keeps
//! (`docs/reference/subsystems/vfs.md`), and it is what an unlinked-at-once memfd needs.
//!
//! Until 2026-12-08 a file's inode number was a hash of its path and nothing could address it, so memfds went to ext2, where
//! every write is synchronous (`docs/archive/MEMFD_FTRUNCATE_SPARSE.md`).

// The spinlock guard must stay alive while we borrow from the locked data.
#![allow(clippy::significant_drop_tightening)]

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use spinning_top::Spinlock;
use spinning_top::guard::SpinlockGuard;

use akuma_primitives::{inode_pin, text_busy};

use crate::types::{DirEntry, Filesystem, FsError, FsStats, Metadata};

/// A node's permission bits (`0o7777`: rwx for three classes plus setuid,
/// setgid and sticky) and owner. Recorded, never enforced here — permission
/// checks belong to the syscall layer.
#[derive(Clone, Copy)]
struct Perm {
    mode: u32,
    uid: u32,
    gid: u32,
}

impl Perm {
    const FILE: Self = Self { mode: 0o644, uid: 0, gid: 0 };
    const DIR: Self = Self { mode: 0o755, uid: 0, gid: 0 };
    /// A tmpfs root, as Linux mounts one by default: world-writable and sticky,
    /// so unprivileged processes can create files in it without being able to
    /// delete each other's.
    const ROOT: Self = Self { mode: 0o1777, uid: 0, gid: 0 };
}

/// A regular file: its bytes and attributes, named by zero or more directory entries.
struct FileInode {
    data: Vec<u8>,
    created: u64,
    modified: u64,
    perm: Perm,
    /// Directory entries naming it. At 0 the inode is an orphan: kept while pinned, freed when not.
    links: u32,
}

enum FsNode {
    /// A regular file: the inode it names.
    File(u32),
    Directory {
        children: BTreeMap<String, Self>,
        created: u64,
        perm: Perm,
    },
}

impl FsNode {
    const fn new_directory(now: u64, perm: Perm) -> Self {
        Self::Directory {
            children: BTreeMap::new(),
            created: now,
            perm,
        }
    }

    const fn is_dir(&self) -> bool {
        matches!(self, Self::Directory { .. })
    }
}

/// File inode numbers start here. Pins are keyed on the inode number alone (`inode_pin`), so a number another filesystem also
/// issues can only defer a free on both, never lose one; starting high keeps ext2's low numbers from sharing pins with these.
const FIRST_INODE: u32 = 0x4000_0000;

struct State {
    root: FsNode,
    /// File inodes, slot `i` holding inode `FIRST_INODE + i`. A slab, not a `BTreeMap`: O(1) by number, and the map's
    /// code cost the AArch64 image 8 KB it did not have under its 4 MB cap.
    files: Vec<Option<FileInode>>,
    /// Unlinked inodes still pinned when their last name went.
    orphans: Vec<u32>,
    /// `inode_pin::unpin_epoch()` at the last orphan sweep.
    drained_at: u64,
}

impl State {
    fn used(&self) -> u64 {
        self.files.iter().flatten().map(|f| f.data.len() as u64).sum()
    }

    /// A free slot's inode (the lowest), or a new one; `NoSpace` past `u32`.
    fn alloc_inode(&mut self, now: u64, perm: Perm) -> Result<u32, FsError> {
        let f = FileInode { data: Vec::new(), created: now, modified: now, perm, links: 1 };
        let idx = if let Some(i) = self.files.iter().position(Option::is_none) {
            self.files[i] = Some(f);
            i
        } else {
            self.files.try_reserve(1).map_err(|_| FsError::NoSpace)?;
            self.files.push(Some(f));
            self.files.len() - 1
        };
        u32::try_from(idx).ok().and_then(|i| FIRST_INODE.checked_add(i)).ok_or(FsError::NoSpace)
    }

    fn slot(ino: u32) -> Option<usize> {
        ino.checked_sub(FIRST_INODE).map(|i| i as usize)
    }

    /// Free `ino` and tell the page caches its number is up for reuse (`inode_freed`): a cached page of the dead file
    /// must never be served to the next file that takes the number.
    fn free(&mut self, ino: u32) {
        if let Some(e) = Self::slot(ino).and_then(|i| self.files.get_mut(i))
            && e.take().is_some()
        {
            crate::inode_freed::on_inode_freed(ino);
        }
    }

    /// Drop one name of `ino`; free it if that was the last and nothing pins it.
    fn unlink(&mut self, ino: u32) {
        let Ok(f) = self.file_mut(ino) else { return };
        f.links = f.links.saturating_sub(1);
        if f.links == 0 {
            if inode_pin::is_pinned(ino) {
                self.orphans.push(ino);
            } else {
                self.free(ino);
            }
        }
    }

    fn get(&self, ino: u32) -> Option<&FileInode> {
        self.files.get(Self::slot(ino)?)?.as_ref()
    }

    fn file(&self, ino: u32) -> Result<&FileInode, FsError> {
        self.get(ino).ok_or(FsError::NotFound)
    }

    fn file_mut(&mut self, ino: u32) -> Result<&mut FileInode, FsError> {
        let i = Self::slot(ino).ok_or(FsError::NotFound)?;
        self.files.get_mut(i).and_then(Option::as_mut).ok_or(FsError::NotFound)
    }
}

/// In-memory filesystem implementation.
///
/// Optionally takes a `time_fn` callback to provide timestamps.
/// If `None`, all timestamps are 0.
pub struct MemoryFilesystem {
    state: Spinlock<State>,
    max_size: u64,
    time_fn: Option<fn() -> u64>,
    id: u32,
}

impl MemoryFilesystem {
    fn now(&self) -> u64 {
        self.time_fn.map_or(0, |f| f())
    }

    fn path_inode(path: &str) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in path.bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h
    }

    #[must_use]
    pub fn new() -> Self {
        Self::with_max_size(0)
    }

    /// Create with a size limit (`0`: none).
    #[must_use]
    pub fn with_max_size(max_bytes: u64) -> Self {
        Self {
            state: Spinlock::new(State {
                root: FsNode::new_directory(0, Perm::ROOT),
                files: Vec::new(),
                orphans: Vec::new(),
                drained_at: 0,
            }),
            max_size: max_bytes,
            time_fn: None,
            id: text_busy::next_fs_identity(),
        }
    }

    /// The state, after freeing every orphan whose last pin has gone since the previous sweep (an fd closed, a mapping went).
    fn lock(&self) -> SpinlockGuard<'_, State> {
        let mut st = self.state.lock();
        if !st.orphans.is_empty() {
            let epoch = inode_pin::unpin_epoch();
            if st.drained_at != epoch {
                st.drained_at = epoch;
                let mut i = 0;
                while i < st.orphans.len() {
                    let ino = st.orphans[i];
                    if inode_pin::is_pinned(ino) {
                        i += 1;
                    } else {
                        st.orphans.swap_remove(i);
                        st.free(ino);
                    }
                }
            }
        }
        st
    }

    /// Orphaned inodes still held by a pin (for tests and `/proc` diagnostics).
    #[must_use]
    pub fn orphan_count(&self) -> usize {
        self.lock().orphans.len()
    }

    fn navigate<'a>(node: &'a FsNode, path: &str) -> Result<&'a FsNode, FsError> {
        let mut current = node;
        for component in path.split('/').filter(|s| !s.is_empty()) {
            match current {
                FsNode::Directory { children, .. } => {
                    current = children.get(component).ok_or(FsError::NotFound)?;
                }
                FsNode::File(_) => return Err(FsError::NotADirectory),
            }
        }
        Ok(current)
    }

    fn navigate_mut<'a>(node: &'a mut FsNode, path: &str) -> Result<&'a mut FsNode, FsError> {
        let mut current = node;
        for component in path.split('/').filter(|s| !s.is_empty()) {
            match current {
                FsNode::Directory { children, .. } => {
                    current = children.get_mut(component).ok_or(FsError::NotFound)?;
                }
                FsNode::File(_) => return Err(FsError::NotADirectory),
            }
        }
        Ok(current)
    }

    fn navigate_parent<'a>(
        node: &'a mut FsNode,
        path: &str,
    ) -> Result<(&'a mut BTreeMap<String, FsNode>, String), FsError> {
        let path = path.trim_matches('/');
        let (parent_path, filename) =
            path.rfind('/').map_or(("", path), |idx| (&path[..idx], &path[idx + 1..]));

        if filename.is_empty() {
            return Err(FsError::InvalidPath);
        }

        match Self::navigate_mut(node, parent_path)? {
            FsNode::Directory { children, .. } => Ok((children, String::from(filename))),
            FsNode::File(_) => Err(FsError::NotADirectory),
        }
    }

    /// The inode a regular file's path names.
    fn file_inode(st: &State, path: &str) -> Result<u32, FsError> {
        match Self::navigate(&st.root, path)? {
            FsNode::File(ino) => Ok(*ino),
            FsNode::Directory { .. } => Err(FsError::NotAFile),
        }
    }

    fn deny_if_text_busy(&self, ino: u32) -> Result<(), FsError> {
        if text_busy::is_busy(self.id, ino) { Err(FsError::TextBusy) } else { Ok(()) }
    }

    /// Room for a file to grow by `grow` bytes under `max_size`.
    fn check_room(&self, st: &State, grow: usize) -> Result<(), FsError> {
        if self.max_size > 0 && grow > 0 && st.used() + grow as u64 > self.max_size {
            return Err(FsError::NoSpace);
        }
        Ok(())
    }

    /// Resize `ino`'s data to `len`, new bytes zero. Fallible: an allocation failure is `NoSpace`, never a panic.
    fn resize(&self, st: &mut State, ino: u32, len: usize) -> Result<(), FsError> {
        self.deny_if_text_busy(ino)?;
        let cur = st.file(ino)?.data.len();
        self.check_room(st, len.saturating_sub(cur))?;
        let now = self.now();
        let f = st.file_mut(ino)?;
        if len > cur {
            f.data.try_reserve_exact(len - cur).map_err(|_| FsError::NoSpace)?;
        }
        f.data.resize(len, 0);
        f.modified = now;
        Ok(())
    }

    fn write_inode(&self, st: &mut State, ino: u32, offset: usize, data: &[u8]) -> Result<usize, FsError> {
        if data.is_empty() {
            return Ok(0);
        }
        let end = offset.checked_add(data.len()).ok_or(FsError::NoSpace)?;
        if end > st.file(ino)?.data.len() {
            self.resize(st, ino, end)?;
        } else {
            self.deny_if_text_busy(ino)?;
        }
        let now = self.now();
        let f = st.file_mut(ino)?;
        f.data[offset..end].copy_from_slice(data);
        f.modified = now;
        Ok(data.len())
    }

    fn read_inode(st: &State, ino: u32, offset: usize, buf: &mut [u8]) -> Result<usize, FsError> {
        let data = &st.file(ino)?.data;
        if offset >= data.len() {
            return Ok(0);
        }
        let n = buf.len().min(data.len() - offset);
        buf[..n].copy_from_slice(&data[offset..offset + n]);
        Ok(n)
    }

    fn fallocate_inode(&self, st: &mut State, ino: u32, mode: i32, offset: u64, len: u64) -> Result<(), FsError> {
        if mode != 0 {
            return Err(FsError::NotSupported);
        }
        let end = usize::try_from(offset.saturating_add(len)).map_err(|_| FsError::NoSpace)?;
        if end > st.file(ino)?.data.len() {
            self.resize(st, ino, end)?;
        }
        Ok(())
    }

    fn file_metadata(f: &FileInode, ino: u32) -> Metadata {
        Metadata {
            is_dir: false,
            size: f.data.len() as u64,
            inode: u64::from(ino),
            mode: 0o10_0000 | f.perm.mode,
            created: Some(f.created),
            modified: Some(f.modified),
            accessed: None,
            links: Some(f.links),
            uid: f.perm.uid,
            gid: f.perm.gid,
        }
    }

    /// The permission record of the node at `path`: a directory's own, a file's inode's.
    fn perm_mut<'a>(st: &'a mut State, path: &str) -> Result<&'a mut Perm, FsError> {
        let file = match Self::navigate_mut(&mut st.root, path)? {
            FsNode::File(ino) => *ino,
            FsNode::Directory { perm, .. } => return Ok(perm),
        };
        st.file_mut(file).map(|f| &mut f.perm)
    }
}

impl Default for MemoryFilesystem {
    fn default() -> Self {
        Self::new()
    }
}

impl Filesystem for MemoryFilesystem {
    fn name(&self) -> &'static str {
        "memfs"
    }

    fn read_dir(&self, path: &str) -> Result<Vec<DirEntry>, FsError> {
        let st = self.lock();
        match Self::navigate(&st.root, path)? {
            FsNode::Directory { children, .. } => Ok(children
                .iter()
                .map(|(name, child)| DirEntry {
                    name: name.clone(),
                    is_dir: child.is_dir(),
                    is_symlink: false,
                    size: match child {
                        FsNode::File(ino) => st.get(*ino).map_or(0, |f| f.data.len() as u64),
                        FsNode::Directory { .. } => 0,
                    },
                })
                .collect()),
            FsNode::File(_) => Err(FsError::NotADirectory),
        }
    }

    fn read_file(&self, path: &str) -> Result<Vec<u8>, FsError> {
        let st = self.lock();
        let ino = Self::file_inode(&st, path)?;
        Ok(st.file(ino)?.data.clone())
    }

    fn read_at(&self, path: &str, offset: usize, buf: &mut [u8]) -> Result<usize, FsError> {
        let st = self.lock();
        let ino = Self::file_inode(&st, path)?;
        Self::read_inode(&st, ino, offset, buf)
    }

    fn write_file(&self, path: &str, data: &[u8]) -> Result<(), FsError> {
        let mut st = self.lock();
        let now = self.now();
        let existing = {
            let (parent, filename) = Self::navigate_parent(&mut st.root, path)?;
            match parent.get(&filename) {
                Some(FsNode::File(ino)) => Some(*ino),
                Some(FsNode::Directory { .. }) => return Err(FsError::NotAFile),
                None => None,
            }
        };
        let ino = if let Some(ino) = existing {
            // Replacing a file's contents keeps its inode, mode and owner, as a truncate-and-write would.
            self.deny_if_text_busy(ino)?;
            let old = st.file(ino)?.data.len();
            self.check_room(&st, data.len().saturating_sub(old))?;
            ino
        } else {
            self.check_room(&st, data.len())?;
            let ino = st.alloc_inode(now, Perm::FILE)?;
            let (parent, filename) = Self::navigate_parent(&mut st.root, path)?;
            parent.insert(filename, FsNode::File(ino));
            ino
        };
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(data.len()).map_err(|_| FsError::NoSpace)?;
        bytes.extend_from_slice(data);
        let f = st.file_mut(ino)?;
        f.data = bytes;
        f.modified = now;
        Ok(())
    }

    fn write_at(&self, path: &str, offset: usize, data: &[u8]) -> Result<usize, FsError> {
        if data.is_empty() {
            return Ok(0);
        }
        let mut st = self.lock();
        let ino = Self::file_inode(&st, path)?;
        self.write_inode(&mut st, ino, offset, data)
    }

    fn create_dir(&self, path: &str) -> Result<(), FsError> {
        let now = self.now();
        let mut st = self.lock();
        let (parent, dirname) = Self::navigate_parent(&mut st.root, path)?;
        if parent.contains_key(&dirname) {
            return Err(FsError::AlreadyExists);
        }
        parent.insert(dirname, FsNode::new_directory(now, Perm::DIR));
        Ok(())
    }

    fn remove_file(&self, path: &str) -> Result<(), FsError> {
        let mut st = self.lock();
        let (parent, filename) = Self::navigate_parent(&mut st.root, path)?;
        let ino = match parent.get(&filename) {
            Some(FsNode::File(ino)) => *ino,
            Some(FsNode::Directory { .. }) => return Err(FsError::NotAFile),
            None => return Err(FsError::NotFound),
        };
        parent.remove(&filename);
        st.unlink(ino);
        Ok(())
    }

    fn remove_dir(&self, path: &str) -> Result<(), FsError> {
        let mut st = self.lock();
        let (parent, dirname) = Self::navigate_parent(&mut st.root, path)?;
        match parent.get(&dirname) {
            Some(FsNode::Directory { children, .. }) => {
                if !children.is_empty() {
                    return Err(FsError::DirectoryNotEmpty);
                }
                parent.remove(&dirname);
                Ok(())
            }
            Some(FsNode::File(_)) => Err(FsError::NotADirectory),
            None => Err(FsError::NotFound),
        }
    }

    fn rename(&self, old_path: &str, new_path: &str) -> Result<(), FsError> {
        let mut st = self.lock();
        let root = &mut st.root;

        let (old_parent, old_filename) = Self::navigate_parent(root, old_path)?;
        let node = old_parent.remove(&old_filename).ok_or(FsError::NotFound)?;

        let (new_parent, new_filename) = match Self::navigate_parent(root, new_path) {
            Ok(p) => p,
            Err(e) => {
                let (old_parent_retry, _) = Self::navigate_parent(root, old_path)?;
                old_parent_retry.insert(old_filename, node);
                return Err(e);
            }
        };

        if new_parent.contains_key(&new_filename) {
            let (old_parent_retry, _) = Self::navigate_parent(root, old_path)?;
            old_parent_retry.insert(old_filename, node);
            return Err(FsError::AlreadyExists);
        }

        new_parent.insert(new_filename, node);
        Ok(())
    }

    fn exists(&self, path: &str) -> bool {
        let st = self.lock();
        Self::navigate(&st.root, path).is_ok()
    }

    /// `atime` is accepted and dropped: a file inode has no access-time field
    /// (its `metadata` reports `accessed: None`), so there is nowhere to put it.
    /// That is not the silent-success failure the trait's default guards against
    /// — `mtime`, the one anything actually compares, is stored — but it is why
    /// `touch -a` on a memfs path is a no-op.
    fn set_times(
        &self,
        path: &str,
        _atime_secs: Option<u64>,
        mtime_secs: Option<u64>,
    ) -> Result<(), FsError> {
        let Some(m) = mtime_secs else { return Ok(()) };
        let mut st = self.lock();
        let ino = Self::file_inode(&st, path)?;
        st.file_mut(ino)?.modified = m;
        Ok(())
    }

    fn chmod(&self, path: &str, mode: u32) -> Result<(), FsError> {
        let mut st = self.lock();
        Self::perm_mut(&mut st, path)?.mode = mode & 0o7777;
        Ok(())
    }

    fn chown(&self, path: &str, uid: Option<u32>, gid: Option<u32>) -> Result<(), FsError> {
        let mut st = self.lock();
        let perm = Self::perm_mut(&mut st, path)?;
        if let Some(u) = uid {
            perm.uid = u;
        }
        if let Some(g) = gid {
            perm.gid = g;
        }
        Ok(())
    }

    fn metadata(&self, path: &str) -> Result<Metadata, FsError> {
        let st = self.lock();
        match Self::navigate(&st.root, path)? {
            FsNode::File(ino) => Ok(Self::file_metadata(st.file(*ino)?, *ino)),
            FsNode::Directory { created, perm, .. } => Ok(Metadata {
                is_dir: true,
                size: 0,
                inode: Self::path_inode(path),
                mode: 0o4_0000 | perm.mode,
                created: Some(*created),
                modified: None,
                accessed: None,
                links: None,
                uid: perm.uid,
                gid: perm.gid,
            }),
        }
    }

    fn truncate(&self, path: &str, length: u64) -> Result<(), FsError> {
        let mut st = self.lock();
        let ino = Self::file_inode(&st, path)?;
        self.resize(&mut st, ino, usize::try_from(length).map_err(|_| FsError::NoSpace)?)
    }

    fn fallocate(&self, path: &str, mode: i32, offset: u64, len: u64) -> Result<(), FsError> {
        let mut st = self.lock();
        let ino = Self::file_inode(&st, path)?;
        self.fallocate_inode(&mut st, ino, mode, offset, len)
    }

    fn stats(&self) -> Result<FsStats, FsError> {
        let used = self.lock().used();
        let total = if self.max_size > 0 {
            self.max_size
        } else {
            used + 64 * 1024 * 1024 // report 64 MiB headroom when unlimited
        };

        Ok(FsStats {
            block_size: 4096,
            total_blocks: total / 4096,
            free_blocks: total.saturating_sub(used) / 4096,
        })
    }

    /// A regular file's inode. A directory has none to give (`NotSupported`), so a directory fd keeps working by path.
    fn resolve_inode(&self, path: &str) -> Result<u32, FsError> {
        let st = self.lock();
        match Self::navigate(&st.root, path)? {
            FsNode::File(ino) => Ok(*ino),
            FsNode::Directory { .. } => Err(FsError::NotSupported),
        }
    }

    fn identity(&self) -> u32 {
        self.id
    }

    fn read_at_by_inode(&self, inode: u32, offset: usize, buf: &mut [u8]) -> Result<usize, FsError> {
        Self::read_inode(&self.lock(), inode, offset, buf)
    }

    fn metadata_by_inode(&self, inode: u32) -> Result<Metadata, FsError> {
        let st = self.lock();
        Ok(Self::file_metadata(st.file(inode)?, inode))
    }

    fn write_at_by_inode(&self, inode: u32, offset: usize, data: &[u8]) -> Result<usize, FsError> {
        let mut st = self.lock();
        self.write_inode(&mut st, inode, offset, data)
    }

    fn truncate_by_inode(&self, inode: u32, length: u64) -> Result<(), FsError> {
        let mut st = self.lock();
        self.resize(&mut st, inode, usize::try_from(length).map_err(|_| FsError::NoSpace)?)
    }

    fn fallocate_by_inode(&self, inode: u32, mode: i32, offset: u64, len: u64) -> Result<(), FsError> {
        let mut st = self.lock();
        self.fallocate_inode(&mut st, inode, mode, offset, len)
    }
}
