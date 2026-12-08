//! The "this inode number is being reissued" callback.
//!
//! Shared by every filesystem that reuses inode numbers (ext2, the memory filesystem). Moved from `akuma-ext2`
//! 2026-12-08; it re-exports `init_inode_freed_hook`.

use akuma_primitives::Registered;

/// Kernel callback invoked when an inode number is returned to the allocator.
///
/// The kernel's `file_page_cache` is keyed on **`(inode, file_offset)`**, so a
/// recycled inode number silently inherits the previous file's cached pages
/// unless they are dropped at the moment the number is released. Path-keyed
/// invalidation at `unlink` is not enough: a mapping of an unlinked file goes on
/// faulting and publishing pages under that number right up until its last
/// reference drops.
///
/// This was not hypothetical. Deferring the free (so unlinked-but-mapped files
/// keep their data) removed an *accidental* protection: before it, those fills
/// hit the truncated inode, returned `Ok(0)` and were withheld from the cache by
/// `fill_complete`. Once they started succeeding, the stale entries became
/// reachable and the next file to take the number read the dead file's bytes —
/// which showed up as `rust-lld: ELF section name out of range` on a freshly
/// built `libsyn.rlib`. See `docs/archive/SELFHOST_ZERO_PAGE_HUNT.md` §15.
#[derive(Clone, Copy)]
struct InodeFreedHook {
    invalidate_pages: fn(u32),
}

static INODE_FREED_HOOK: Registered<InodeFreedHook> =
    Registered::new("akuma-vfs: InodeFreedHook not registered");

/// Register the "this inode number is being reissued" callback.
///
/// Called once by the kernel at boot; unregistered (host tests, early boot)
/// degrades to a no-op, which is correct because neither has a page cache.
pub fn init_inode_freed_hook(invalidate_pages: fn(u32)) {
    INODE_FREED_HOOK.register(InodeFreedHook { invalidate_pages });
}

/// Tell the page caches `inode` is being reissued. Called by every filesystem that frees an inode number.
pub fn on_inode_freed(inode: u32) {
    if let Some(h) = INODE_FREED_HOOK.get() {
        (h.invalidate_pages)(inode);
    }
}
