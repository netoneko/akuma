//! Synchronous filesystem facade over this crate's mount table.
//!
//! Was `src/fs.rs`. It moved in with the layer it delegates to on 2026-09-01:
//! it is a thin sync wrapper over `crate`'s mount table and namespaces, and
//! keeping it up in the binary meant `src/syscall/` reached 13 symbols across a
//! crate boundary for functions whose whole body is a `with_fs` call.
//!
//! The binary re-exports it as `crate::fs`, so no call site changed.

//! Synchronous Filesystem API
//!
//! Provides a synchronous filesystem API that delegates to the VFS layer.
//! This module maintains backward compatibility with the original FAT32-based API.

use akuma_primitives::FileKey;
use alloc::vec::Vec;
use spinning_top::Spinlock;


// Re-export types from VFS for backward compatibility
pub use crate::{DirEntry, FsError};

// ============================================================================
// Filesystem Statistics (backward compatible wrapper)
// ============================================================================




// ============================================================================
// Filesystem State
// ============================================================================

static FS_INITIALIZED: Spinlock<bool> = Spinlock::new(false);

// ============================================================================
// Public API
// ============================================================================

/// Initialize the filesystem
pub fn init() -> Result<(), FsError> {
    log("[FS] Initializing filesystem...\n");

    if !akuma_virtio::block::is_initialized() {
        log("[FS] Error: Block device not initialized\n");
        return Err(FsError::BlockDeviceNotInitialized);
    }

    // Initialize VFS subsystem
    crate::init();

    // Orphaned-lock recovery, rebuilt 2026-08-31 (`docs/archive/AKUMA_EXT2_CLEANUP.md`
    // §4). This was `akuma_ext2::init_thread_hooks(current_thread_id,
    // is_thread_terminated)`: ext2 recorded the write-lock owner's tid and, every 10 000
    // spins, *asked* whether that tid was still alive so it could force-unlock. The
    // question is unanswerable — a recycled tid makes it read a **new** occupant's
    // liveness, so on a busy system recovery simply never fired (§4.2a) — and
    // `force_unlock_write` is an unconditional store whose "no guard exists" contract no
    // crate can check.
    //
    // Now nobody asks. Two registrations replace it, and ext2 names no tid at all:
    //
    // 1. The runtime *reports* a death. `reap_dead_thread` runs at the TERMINATED→FREE
    //    transition, where the tid is genuinely dead and its slot cannot yet be
    //    reissued, and performs the same CAS-guarded release a live holder performs.
    // 2. The waiter-side backstop keeps the property the 10 000-spin poll actually
    //    provided: any waiter, alone, can unblock the system when a reap is late.
    //    `reclaim_terminated_slots` is the collector-independent recycler pass (it
    //    exists because thread 0's idle loop does not run while the system is busy —
    //    `BKL_VFS_CARVE_OUT.md` §11.4), so a blocked waiter drives the very sweep that
    //    frees it. Unregistered it degrades to a plain spin, which is why host tests and
    //    early boot need no hook.
    akuma_exec::threading::set_slot_reap_callback(crate::reap_dead_thread);
    akuma_locks_rw::register_backstop(|| {
        akuma_exec::threading::reclaim_terminated_slots();
    });

    // The file-page caches' inode-freed hook and the shared writable table's
    // write observers — see `init_shared_write`.
    crate::init_shared_write();

    // Size the ext2 block cache from detected RAM before mounting (the cache is
    // allocated in Ext2Filesystem::new). Cap at min(12.5% RAM, 384 MB): enough to
    // keep the read-only toolchain's hot pages resident across the many
    // rustc/cc/ld spawns, bounded so it can't starve user pages.
    //
    // The ceiling was 128 MB from 2026-08-02 to 2026-08-05. That was too small:
    // it was sized against `rustc --version` (~71 distinct 1 MB windows), which
    // is not the workload. A *real* rustc compile touches far more —
    // librustc_driver.so alone is 295 MB and rust-lld is 154 MB — so at 128 MB
    // the cache sat pegged full and evicted blocks before they were reused.
    // Measured 2026-08-05, 8 sequential in-VM `rustc -O` compiles at
    // MEMORY=4096, one disk-image clone per arm, `[FSCACHE]` from PSTATS:
    //
    //   cap     s/compile (warm)   misses    slots        heap    HEAP-GROW
    //   128 MB      10.72            701 822  32 768 full  256 MB  none
    //   256 MB      10.79            155 416  65 536 full  267 MB  none
    //   384 MB       9.03            226 605  98 304 full  398 MB  none
    //   512 MB       8.91            206 961 131 072 full  528 MB  total=512MB
    //
    // The response is a step, not a slope: 256 MB buys nothing measurable, 384 MB
    // buys 15.8%, and the extra 128 MB on top of that buys only 1.1 point more
    // while pushing the heap over the 512 MB boundary. 384 MB is that knee.
    //
    // Why this does not re-run the 2026-08-02 regression (heap 1152 MB,
    // `claimed=131074 pages`, PMM 908 518 -> 678 073 never returned, sshd
    // resetting at key exchange): that blowup was the contiguous `Vec` doubling a
    // 256 MB buffer to 512 MB with both live, and it was fixed by chunking the
    // backing store (CACHE_CHUNK_BYTES, akuma-ext2). The largest claim observed
    // at 512 MB here is `claimed=258 pages`, and sshd completed key exchange
    // after every arm. Still, the cache never shrinks — whatever it fills is
    // committed for the boot's lifetime, which is why the ceiling stays well
    // under the RAM/8 term rather than chasing the working set (>512 MB: even
    // the 512 MB arm ran full).
    //
    // See docs/archive/BKL_RUSTC_SCALING_BASELINE.md.
    {
        const PAGE: usize = 4096;
        // The ceiling is `akuma_config::FSCACHE_CEILING_MB` since 2026-09-03 (was a
        // hardcoded 384 MB here). The measurement table above is the reason it is
        // 384 by default and the reason it is safe to lower on a small box.
        let ceiling = akuma_config::FSCACHE_CEILING_MB * 1024 * 1024;
        let ram_bytes = akuma_pmm::total_count().saturating_mul(PAGE);
        let cap = core::cmp::min(ram_bytes / 8, ceiling);
        akuma_ext2::set_cache_cap_bytes(cap);
        // Sized from the same RAM figure, but a *different* kind of consumer: this
        // one dedupes frames that would otherwise exist per-process anyway.
        crate::fpcache_init(ram_bytes);
    }

    // Mount ext2 filesystem at root
    let ext2_fs = crate::ext2::mount()?;
    crate::mount_with(akuma_primitives::HostRoot::kernel_boot(), "/", Some("/dev/vda"), 0, ext2_fs)?;

    log("[FS] Ext2 filesystem mounted at /\n");

    // Mount procfs at /proc
    let proc_fs = alloc::sync::Arc::new(crate::proc::ProcFilesystem::new());
    crate::mount_with(akuma_primitives::HostRoot::kernel_boot(), "/proc", Some("proc"), 0, proc_fs)?;

    log("[FS] Procfs mounted at /proc\n");

    mount_dev_shm();

    // Verify by listing root directory
    match crate::list_dir("/") {
        Ok(entries) => {
            log("[FS] Root directory accessible\n");
            log("[FS] Files in root: ");
            akuma_primitives::safe_print!(32, "{}\n", entries.len());
        }
        Err(e) => {
            log("[FS] Failed to list root directory: ");
            akuma_primitives::safe_print!(32, "{}\n", e);
            return Err(e);
        }
    }

    *FS_INITIALIZED.lock() = true;
    log("[FS] Filesystem initialized\n");
    Ok(())
}

/// Check if filesystem is initialized
pub fn is_initialized() -> bool {
    *FS_INITIALIZED.lock()
}

/// Mark the facade ready for a kernel that brought its VFS up by another
/// route.
///
/// [`init()`](crate::fs::init) is the AArch64 boot path: it checks the
/// virtio-blk device, mounts ext2 at `/` and procfs at `/proc`, sizes the
/// block cache and wires the orphaned-lock recovery hooks, and only then sets
/// [`FS_INITIALIZED`]. A target whose boot reaches the same state by different
/// means — amd64 mounts its root from virtio-blk *or* a USB disk *or* a
/// RAM image, and registers its own reap hooks — cannot run that function, and
/// before this existed every `sys_mkdirat`/`sys_unlinkat`/`sys_renameat` it
/// folded into `akuma-syscalls-glue` answered `NotInitialized`, which the
/// errno table flattens to `EIO`: a working VFS reporting a hardware fault.
/// Call this once the target's own mounts are live.
pub fn mark_initialized() {
    *FS_INITIALIZED.lock() = true;
}

/// List directory contents
pub fn list_dir(path: &str) -> Result<Vec<DirEntry>, FsError> {
    if !is_initialized() {
        return Err(FsError::NotInitialized);
    }
    crate::list_dir(path)
}

/// Read entire file contents as bytes
pub fn read_file(path: &str) -> Result<Vec<u8>, FsError> {
    if !is_initialized() {
        return Err(FsError::NotInitialized);
    }
    // Gated 2026-08-30. The filter was `path.contains("git")` — meant to trace the
    // `git` binary during a specific investigation, but "git" is a substring of
    // "github", so in a devbox whose source tree lives under
    // `/src/github.com/<user>/<repo>` it matched EVERY file read of the build,
    // including the whole `target/` tree. At `safe_print!(128, ...)` those paths
    // also overrun the buffer, so the lines truncate mid-path and lose their
    // newline — which is what makes them run into the next line in the log.
    // `SYSCALL_DEBUG_IO_ENABLED` is the existing flag for exactly this ("verbose
    // file I/O logging"); no substring test replaces it, because a filter that
    // silently widens is worse than a flag you have to turn on.
    match crate::read_file(path) {
        Ok(data) => {
            if crate::cfg_syscall_debug_io_enabled() {
                akuma_primitives::safe_print!(128, "[FS] read_file(\"{}\") -> {} bytes\n", path, data.len());
            }
            Ok(data)
        },
        Err(e) => {
            if crate::cfg_syscall_debug_io_enabled() {
                akuma_primitives::safe_print!(128, "[FS] read_file(\"{}\") -> Error: {}\n", path, e);
            }
            Err(e)
        }
    }
}


/// Write data to a file (creates or truncates)
pub fn write_file(path: &str, data: &[u8]) -> Result<(), FsError> {
    if !is_initialized() {
        return Err(FsError::NotInitialized);
    }
    crate::write_file(path, data)
}

/// Read data from a specific offset within a file
pub fn read_at(path: &str, offset: usize, buf: &mut [u8]) -> Result<usize, FsError> {
    if !is_initialized() {
        return Err(FsError::NotInitialized);
    }
    crate::read_at(path, offset, buf)
}

/// Read for an open file description — by the inode `open(2)` resolved, when it
/// resolved one. See [`crate::read_at_open_file`].
pub fn read_at_open_file(path: &str, key: Option<FileKey>, offset: usize, buf: &mut [u8]) -> Result<usize, FsError> {
    if !is_initialized() {
        return Err(FsError::NotInitialized);
    }
    crate::read_at_open_file(path, key, offset, buf)
}

/// `stat` for an open file description — by the inode `open(2)` resolved, when
/// it resolved one. See [`crate::metadata_open_file`].
pub fn metadata_open_file(path: &str, key: Option<FileKey>) -> Result<crate::Metadata, FsError> {
    if !is_initialized() {
        return Err(FsError::NotInitialized);
    }
    crate::metadata_open_file(path, key)
}

/// Write data at a specific offset within a file
pub fn write_at(path: &str, offset: usize, data: &[u8]) -> Result<usize, FsError> {
    if !is_initialized() {
        return Err(FsError::NotInitialized);
    }
    crate::write_at(path, offset, data)
}

/// Write by inode, for a file that may have no name. See
/// [`crate::write_at_open_file`].
pub fn write_at_open_file(key: FileKey, offset: usize, data: &[u8]) -> Result<usize, FsError> {
    if !is_initialized() {
        return Err(FsError::NotInitialized);
    }
    crate::write_at_open_file(key, offset, data)
}

/// Write for an open file description — by inode when `open(2)` bound one. See
/// [`crate::write_at_open_file_or_path`].
pub fn write_at_open_file_or_path(path: &str, key: Option<FileKey>, offset: usize, data: &[u8]) -> Result<usize, FsError> {
    if !is_initialized() {
        return Err(FsError::NotInitialized);
    }
    crate::write_at_open_file_or_path(path, key, offset, data)
}

/// `O_APPEND` write for an open file description, by inode once the name is
/// gone. See [`crate::append_open_file`].
pub fn append_open_file(path: &str, key: Option<FileKey>, data: &[u8]) -> Result<(usize, usize), FsError> {
    if !is_initialized() {
        return Err(FsError::NotInitialized);
    }
    crate::append_open_file(path, key, data)
}

/// `O_APPEND` write, atomic against other appenders — see [`crate::append`].
pub fn append(path: &str, data: &[u8]) -> Result<(usize, usize), FsError> {
    if !is_initialized() {
        return Err(FsError::NotInitialized);
    }
    crate::append(path, data)
}


/// Create a directory
pub fn create_dir(path: &str) -> Result<(), FsError> {
    if !is_initialized() {
        return Err(FsError::NotInitialized);
    }
    crate::create_dir(path)
}

/// Remove a file
pub fn remove_file(path: &str) -> Result<(), FsError> {
    if !is_initialized() {
        return Err(FsError::NotInitialized);
    }
    crate::remove_file(path)
}

/// Remove a directory
pub fn remove_dir(path: &str) -> Result<(), FsError> {
    if !is_initialized() {
        return Err(FsError::NotInitialized);
    }
    crate::remove_dir(path)
}

/// Rename/move a file or directory
pub fn rename(old_path: &str, new_path: &str) -> Result<(), FsError> {
    if !is_initialized() {
        return Err(FsError::NotInitialized);
    }
    crate::rename(old_path, new_path)
}

/// Check if a file or directory exists
#[must_use]
pub fn exists(path: &str) -> bool {
    if !is_initialized() {
        return false;
    }
    crate::exists(path)
}

/// Get file size
pub fn file_size(path: &str) -> Result<u64, FsError> {
    if !is_initialized() {
        return Err(FsError::NotInitialized);
    }
    crate::file_size(path)
}


// ============================================================================
// Logging
// ============================================================================

fn log(msg: &str) {
    akuma_primitives::console::print_str(msg);
}

/// Mount a memory filesystem at `/dev/shm` in the host namespace, as Linux does.
///
/// It is `shm_open`'s home, and where `memfd_create` puts its files (`akuma_syscalls_glue::mem::sys_memfd_create`), so a memfd is RAM, not an ext2 file whose
/// every write is synchronous (`docs/archive/MEMFD_FTRUNCATE_SPARSE.md`). Every Akuma kernel calls this once its root is up;
/// a second call (`AlreadyExists`) is not a failure.
pub fn mount_dev_shm() {
    let shm = alloc::sync::Arc::new(akuma_vfs::MemoryFilesystem::new());
    match crate::mount_with(akuma_primitives::HostRoot::kernel_boot(), "/dev/shm", Some("tmpfs"), 0, shm) {
        Ok(()) | Err(akuma_vfs::FsError::AlreadyExists) => {}
        Err(e) => akuma_primitives::safe_print!(64, "[FS] WARN: /dev/shm mount failed: {}\n", e),
    }
}
