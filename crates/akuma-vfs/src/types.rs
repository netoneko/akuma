//! VFS types and the `Filesystem` trait.

use alloc::string::String;
use alloc::vec::Vec;

/// Filesystem error type
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsError {
    BlockDeviceNotInitialized,
    NotInitialized,
    NotFound,
    PermissionDenied,
    AlreadyExists,
    NotADirectory,
    NotAFile,
    DirectoryNotEmpty,
    IoError,
    InvalidPath,
    NoSpace,
    TooManyOpenFiles,
    InvalidHandle,
    Corrupt,
    EndOfFile,
    NoFilesystem,
    Internal,
    ReadOnly,
    NotSupported,
    /// The two paths of a `rename` or `link` are on different filesystems, or
    /// the filesystem cannot do this one in place (overlayfs renaming a
    /// directory that lives in a lower layer). `EXDEV` — which is what makes
    /// `mv` fall back to copy-and-delete instead of failing.
    CrossDevice,
    /// A `link` would push an inode past the filesystem's link-count limit
    /// (`EMLINK`).
    TooManyLinks,
    /// The file is being executed and its data may not be changed (`ETXTBSY`). Unlink and rename over it stay allowed.
    TextBusy,
}

impl core::fmt::Display for FsError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let msg = match self {
            Self::BlockDeviceNotInitialized => "Block device not initialized",
            Self::NotInitialized => "Filesystem not initialized",
            Self::NotFound => "Not found",
            Self::PermissionDenied => "Permission denied",
            Self::AlreadyExists => "Already exists",
            Self::NotADirectory => "Not a directory",
            Self::NotAFile => "Not a file",
            Self::DirectoryNotEmpty => "Directory not empty",
            Self::IoError => "I/O error",
            Self::InvalidPath => "Invalid path",
            Self::NoSpace => "No space left",
            Self::TooManyOpenFiles => "Too many open files",
            Self::InvalidHandle => "Invalid file handle",
            Self::Corrupt => "Filesystem corrupt",
            Self::EndOfFile => "End of file",
            Self::NoFilesystem => "No filesystem found",
            Self::Internal => "Internal error",
            Self::ReadOnly => "Read-only filesystem",
            Self::NotSupported => "Operation not supported",
            Self::CrossDevice => "Invalid cross-device link",
            Self::TooManyLinks => "Too many links",
            Self::TextBusy => "Text file busy",
        };
        f.write_str(msg)
    }
}

/// Directory entry information
#[derive(Debug, Clone)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
}

/// File or directory metadata
#[derive(Debug, Clone)]
pub struct Metadata {
    pub is_dir: bool,
    pub size: u64,
    pub inode: u64,
    /// File mode (type + permissions), e.g. `0o100755` for executable file
    pub mode: u32,
    pub created: Option<u64>,
    pub modified: Option<u64>,
    pub accessed: Option<u64>,
    /// Hard-link count (`st_nlink`), when the filesystem knows it. `None`
    /// derives the conventional answer — 2 for a directory, 1 otherwise —
    /// which is what every `stat` reported before this field existed.
    ///
    /// Added 2026-10-08 for `/proc/<pid>/task`, whose link count *is* data:
    /// Linux reports `2 + threads`, and Chromium's sandbox helper decides
    /// "single-threaded" by `st_nlink == 3` after a `CHECK_LE(3, nlink)` —
    /// so the fixed 2 was a `CHECK` failure in every zygote.
    pub links: Option<u32>,
    /// Owner and group (`st_uid`/`st_gid`). `0`/`0` for a filesystem that
    /// records no ownership — procfs, devfs, and anything synthetic — which is
    /// what Linux reports for those too. Added 2026-10-14 with real credentials
    /// (`docs/archive/UNIX_PERMISSIONS.md` §5); `stat` returned 0 for both
    /// before, whatever ext2 had on disk.
    pub uid: u32,
    pub gid: u32,
}

impl Metadata {
    /// `st_nlink`: [`Self::links`], or the conventional 2/1 when unknown.
    #[must_use]
    pub fn nlink(&self) -> u32 {
        self.links.unwrap_or(if self.is_dir { 2 } else { 1 })
    }
}

/// Filesystem statistics
#[derive(Debug, Clone)]
pub struct FsStats {
    pub block_size: u32,
    pub total_blocks: u64,
    pub free_blocks: u64,
}

impl FsStats {
    #[must_use]
    pub const fn total_bytes(&self) -> u64 {
        self.total_blocks * self.block_size as u64
    }

    #[must_use]
    pub const fn free_bytes(&self) -> u64 {
        self.free_blocks * self.block_size as u64
    }

}

/// Information about a mounted filesystem
#[derive(Debug, Clone)]
pub struct MountInfo {
    pub path: String,
    pub fs_type: String,
}

/// Trait for filesystem implementations (object-safe).
pub trait Filesystem: Send + Sync {
    fn name(&self) -> &str;
    /// Whether this filesystem instance can only be mounted read-only.
    fn is_read_only(&self) -> bool { false }
    fn read_dir(&self, path: &str) -> Result<Vec<DirEntry>, FsError>;
    fn read_file(&self, path: &str) -> Result<Vec<u8>, FsError>;
    fn write_file(&self, path: &str, data: &[u8]) -> Result<(), FsError>;

    fn read_at(&self, path: &str, offset: usize, buf: &mut [u8]) -> Result<usize, FsError> {
        let data = self.read_file(path)?;
        if offset >= data.len() {
            return Ok(0);
        }
        let n = buf.len().min(data.len() - offset);
        buf[..n].copy_from_slice(&data[offset..offset + n]);
        Ok(n)
    }

    fn write_at(&self, path: &str, offset: usize, data: &[u8]) -> Result<usize, FsError> {
        let mut contents = self.read_file(path).unwrap_or_default();
        let end = offset + data.len();
        if end > contents.len() {
            contents.resize(end, 0);
        }
        contents[offset..end].copy_from_slice(data);
        self.write_file(path, &contents)?;
        Ok(data.len())
    }

    /// `O_APPEND`: write `data` at the end of the file, returning `(offset it
    /// landed at, bytes written)`.
    ///
    /// **A filesystem that can be written concurrently must override this** so
    /// that reading the size and writing past it are one critical section.
    /// This default asks `metadata` and then calls `write_at`, which is two
    /// steps: two appenders can read the same size and the second overwrites
    /// the first — the lost-line bug `AKUMA_AMD64_EXT2_CROSS_FILE_CORRUPTION.md`
    /// §5 measured (298 of 300 lines from two `>>` loops). It is kept for the
    /// in-memory filesystems, which have no concurrent writers in practice.
    fn append(&self, path: &str, data: &[u8]) -> Result<(usize, usize), FsError> {
        let offset = self.metadata(path).map_or(0, |m| m.size as usize);
        let n = self.write_at(path, offset, data)?;
        Ok((offset, n))
    }

    fn create_dir(&self, path: &str) -> Result<(), FsError>;
    fn remove_file(&self, path: &str) -> Result<(), FsError>;
    fn remove_dir(&self, path: &str) -> Result<(), FsError>;
    fn exists(&self, path: &str) -> bool;
    fn metadata(&self, path: &str) -> Result<Metadata, FsError>;

    /// Release everything thread `tid` was holding on this filesystem, and
    /// answer whether anything was. `tid` is dead; this is not a request to
    /// interrupt it.
    ///
    /// # Why this is on `Filesystem` and not somewhere thread-shaped
    ///
    /// Orphaned-lock recovery needs a set of "filesystems that might be holding
    /// a dead thread's lock", and the only handle the mount path has to a
    /// filesystem is `Arc<dyn Filesystem>`. A registry typed to a *concrete*
    /// filesystem cannot serve two kernels whose roots are different
    /// instantiations of the same generic — which is exactly what happened:
    /// `akuma-vfs-glue`'s registry was `Weak<Ext2Filesystem<KernelBlockDevice>>`
    /// and the amd64 kernel mounts `Ext2Filesystem<RootDevice>`, so registering
    /// into it was not a type error to work around but a different set, empty on
    /// that target while looking wired
    /// (`docs/archive/AKUMA_AMD64_NO_SLOT_RECYCLER.md` §8.3).
    ///
    /// Defaulted to "nothing to release", which is the truth for every
    /// filesystem with no recoverable locks — the synthetic ones, and any
    /// filesystem whose locking cannot outlive a thread.
    fn abandon_tid(&self, _tid: usize) -> bool {
        false
    }

    /// Does this filesystem want [`Self::abandon_tid`] called when a thread
    /// dies?
    ///
    /// The predicate exists so the reap registry holds only filesystems that can
    /// actually be recovered. Without it every mount — `/proc`, `/dev`, every
    /// container bind — would take a slot to answer `false`, and a "registry
    /// full" warning would stop meaning what it says.
    fn needs_tid_reap(&self) -> bool {
        false
    }

    fn create_symlink(&self, _link_path: &str, _target: &str) -> Result<(), FsError> {
        Err(FsError::NotSupported)
    }

    /// Create a socket node and pin its inode before releasing the filesystem
    /// lock. The bound endpoint keeps the pin so unlink cannot recycle its key.
    fn create_socket_node(&self, _path: &str) -> Result<akuma_primitives::InodePin, FsError> {
        Err(FsError::NotSupported)
    }

    /// Resolve and pin a socket node for an AF_UNIX destination lookup.
    fn lookup_socket_node(&self, _path: &str) -> Result<akuma_primitives::InodePin, FsError> {
        Err(FsError::NotSupported)
    }

    /// Create a FIFO node (`mkfifo(3)`, `mknod(S_IFIFO)`): an inode with only the
    /// type bits. The pipe it names lives in the kernel, not on disk.
    fn create_fifo_node(&self, _path: &str) -> Result<(), FsError> {
        Err(FsError::NotSupported)
    }

    /// Resolve and pin the FIFO node at `path`: `NotAFile` when `path` is
    /// something else. Its pin keys the kernel's pipe while it is open.
    fn lookup_fifo_node(&self, _path: &str) -> Result<akuma_primitives::InodePin, FsError> {
        Err(FsError::NotSupported)
    }

    fn read_symlink(&self, _path: &str) -> Result<String, FsError> {
        Err(FsError::NotFound)
    }

    fn is_symlink(&self, _path: &str) -> bool {
        false
    }

    fn chmod(&self, _path: &str, _mode: u32) -> Result<(), FsError> {
        Err(FsError::NotSupported)
    }

    /// Change a file's owner and/or group; `None` leaves that one alone
    /// (`chown`'s `-1`). Permission is the caller's business — this records.
    ///
    /// Defaults to `NotSupported`, for the reason `set_times` gives: a silent
    /// `Ok` on a filesystem that stores no owner would make `chown` report
    /// success and change nothing.
    fn chown(&self, _path: &str, _uid: Option<u32>, _gid: Option<u32>) -> Result<(), FsError> {
        Err(FsError::NotSupported)
    }

    /// Add `new_path` as another name for the inode at `old_path` (`link(2)`).
    ///
    /// Must fail with `AlreadyExists` when `new_path` exists, atomically with
    /// adding the entry — `link` is how programs create a name exclusively.
    /// A directory is `PermissionDenied`, a full link count `TooManyLinks`.
    /// Defaults to `NotSupported`, which the syscall reports as `EPERM`, as
    /// Linux does for a filesystem without hard links.
    fn link(&self, _old_path: &str, _new_path: &str) -> Result<(), FsError> {
        Err(FsError::NotSupported)
    }

    /// Set a file's access and modification times, in **seconds since the Unix
    /// epoch**. `None` leaves that one unchanged.
    ///
    /// `None` is `utimensat`'s `UTIME_OMIT`, and modelling it is the whole
    /// reason this takes two `Option`s rather than two `u64`s: `touch -a` sets
    /// only atime, and a signature that could not say "leave mtime alone" would
    /// force the caller to read-modify-write and clobber a concurrent update.
    /// `UTIME_NOW` is resolved by the caller — the syscall layer owns the clock,
    /// so a filesystem never has to.
    ///
    /// Defaults to `NotSupported` rather than `Ok(())`, deliberately. A
    /// filesystem that silently accepted timestamps it does not store would make
    /// `touch -d '2001-01-01' f` report success and change nothing — which is
    /// the exact shape of the bug that motivated the whole handler
    /// (`docs/archive/UTIMENSAT_STUB_TOUCH.md`): a success return that suppresses
    /// the caller's fallback.
    fn set_times(
        &self,
        _path: &str,
        _atime_secs: Option<u64>,
        _mtime_secs: Option<u64>,
    ) -> Result<(), FsError> {
        Err(FsError::NotSupported)
    }

    fn truncate(&self, _path: &str, _length: u64) -> Result<(), FsError> {
        Err(FsError::NotSupported)
    }

    fn fallocate(&self, _path: &str, _mode: i32, _offset: u64, _len: u64) -> Result<(), FsError> {
        Err(FsError::NotSupported)
    }

    fn rename(&self, _old_path: &str, _new_path: &str) -> Result<(), FsError> {
        Err(FsError::NotSupported)
    }

    fn stats(&self) -> Result<FsStats, FsError>;

    fn sync(&self) -> Result<(), FsError> {
        Ok(())
    }

    fn resolve_inode(&self, _path: &str) -> Result<u32, FsError> {
        Err(FsError::NotSupported)
    }

    /// A number that names this filesystem *instance*, unique for the life of the kernel and never `0`; `0` (the default) means "this
    /// filesystem has no stable inode numbers to key on" (procfs, the memory filesystem). `akuma_primitives::text_busy` keys the
    /// "being executed" mark on `(identity, inode)` because inode numbers repeat across mounts: a mark on inode 12 of one ext2 must not
    /// make inode 12 of another read as busy.
    fn identity(&self) -> u32 {
        0
    }

    fn read_at_by_inode(
        &self,
        _inode: u32,
        _offset: usize,
        _buf: &mut [u8],
    ) -> Result<usize, FsError> {
        Err(FsError::NotSupported)
    }

    /// [`Filesystem::metadata`] for a caller that already holds the inode
    /// number — the `stat` half of [`Filesystem::read_at_by_inode`].
    ///
    /// An open fd carries the inode `open(2)` resolved (`KernelFile::inode`), so
    /// `fstat`, `statx(AT_EMPTY_PATH)` and `lseek(SEEK_END)` can answer without
    /// walking the directory tree — and, more importantly, can still answer once
    /// the fd's *name* is gone. Without this they resolve `f.path` and fail on an
    /// unlinked-but-open fd whose `read` works perfectly well.
    ///
    /// Defaults to `NotSupported`, so a filesystem with no inode addressing keeps
    /// serving those syscalls by path exactly as before.
    fn metadata_by_inode(&self, _inode: u32) -> Result<Metadata, FsError> {
        Err(FsError::NotSupported)
    }

    /// Write at `offset` into the file `inode` names, by number — the write
    /// half of [`Filesystem::read_at_by_inode`].
    ///
    /// For a write whose file may have **no name** any more: an unlinked file
    /// still mapped `MAP_SHARED` or still open elsewhere. Its contents live as
    /// long as any reference does, on Linux, so a writable shared mapping's
    /// write-back must still land when the path is gone — Chromium unlinks
    /// every shared-memory file right after creating it.
    ///
    /// Never creates: an inode number cannot name a file that does not exist.
    /// Defaults to `NotSupported`.
    fn write_at_by_inode(&self, _inode: u32, _offset: usize, _data: &[u8]) -> Result<usize, FsError> {
        Err(FsError::NotSupported)
    }

    /// [`Filesystem::append`] by inode, for an open file whose path does not lead
    /// to it from where the writer stands. The same rule: a filesystem written
    /// concurrently overrides this with one critical section.
    fn append_by_inode(&self, inode: u32, data: &[u8]) -> Result<(usize, usize), FsError> {
        let offset = self.metadata_by_inode(inode)?.size as usize;
        let n = self.write_at_by_inode(inode, offset, data)?;
        Ok((offset, n))
    }

    /// `ftruncate(2)` by inode, for the same nameless files as
    /// [`Filesystem::write_at_by_inode`]. Defaults to `NotSupported`.
    fn truncate_by_inode(&self, _inode: u32, _length: u64) -> Result<(), FsError> {
        Err(FsError::NotSupported)
    }

    /// `fallocate(2)` by inode. Defaults to `NotSupported`.
    fn fallocate_by_inode(&self, _inode: u32, _mode: i32, _offset: u64, _len: u64) -> Result<(), FsError> {
        Err(FsError::NotSupported)
    }
}
