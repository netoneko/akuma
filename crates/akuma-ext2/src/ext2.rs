//! Ext2 Filesystem Implementation (crate-internal module).

// Ext2 on-disk structures require raw pointer casts and low-level arithmetic
// that trigger many pedantic/nursery lints. Suppress the noisy ones here.
#![allow(
    clippy::cast_lossless,
    clippy::ptr_as_ptr,
    clippy::borrow_as_ptr,
    clippy::ref_as_ptr,
    clippy::doc_markdown,
    clippy::significant_drop_tightening,
    clippy::question_mark,
    clippy::collapsible_if,
    clippy::result_unit_err,
    clippy::unused_self,
    clippy::if_then_some_else_none,
    clippy::manual_div_ceil,
    clippy::str_to_string,
    clippy::needless_borrows_for_generic_args,
    clippy::return_self_not_must_use,
    clippy::unnecessary_struct_initialization,
    clippy::derivable_impls,
    clippy::needless_pass_by_value,
    clippy::ignored_unit_patterns,
    clippy::needless_collect,
    clippy::unnecessary_literal_bound,
    clippy::use_self,
    clippy::manual_repeat_n,
    clippy::missing_const_for_fn,
    clippy::no_effect_underscore_binding,
    clippy::manual_is_multiple_of,
    clippy::redundant_pub_crate,
)]

use alloc::collections::BTreeMap;
#[cfg(feature = "ext3")]
use alloc::collections::BTreeSet;
use alloc::boxed::Box;
use core::cell::Cell;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::mem::{offset_of, size_of};
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use spinning_top::Spinlock;

use akuma_locks_rw_cell::RecoverableCell;
use akuma_vfs::{DirEntry, Filesystem, FsError, FsStats, Metadata, path_components, split_path};
use crate::BlockDevice;

#[cfg(all(test, feature = "ext3"))]
mod journal_integration;
mod audit;
#[cfg(feature = "ext3")]
pub mod journal;
#[cfg(feature = "ext4")]
mod checksum;
pub use audit::AuditReport;

/// Device-write callback for cache flushes (eviction and `flush_dirty`).
/// `FnMut(block_num, bytes) -> device write result` — callers pass a closure
/// over `&self.dev`, which is field-disjoint from the `block_cache` lock.
pub(crate) type DevFlush<'a> = &'a mut dyn FnMut(u32, &[u8]) -> Result<(), FsError>;


// ============================================================================
// Clock-eviction block cache
// ============================================================================
//
// It replaced a 64-slot (~256 KB) ring, far smaller than a self-host build's
// working set (the toolchain `.so`s + rlibs are a few hundred MB), which gave
// no reuse: every rustc/cc/ld spawn re-streamed the toolchain off virtio-blk
// (docs/AKUMA_SELF_HOSTING.md §7a — measured warm/cold ratio = 1.00x).
//
// This cache is sized from detected RAM (capped, set by the kernel before mount)
// and evicts with a CLOCK (second-chance) policy so frequently-touched toolchain
// blocks stay resident even while cold blocks stream past — a pure ring would
// evict the hot set as soon as the working set exceeds the cache. Lookup is
// O(log n) via a `block_num -> slot` BTreeMap (a linear scan over ~131 072 slots
// per block read would dwarf the disk read it is trying to avoid).

/// Default cap if the kernel never calls [`set_cache_cap_bytes`] (host tests):
/// 16 MB — large enough to exercise eviction, small enough for `cargo test`.
const DEFAULT_CACHE_CAP_BYTES: usize = 16 * 1024 * 1024;

static CACHE_CAP_BYTES: AtomicUsize = AtomicUsize::new(DEFAULT_CACHE_CAP_BYTES);

/// Cache instrumentation for the boot self-test (cache_hit_test) and PSTATS.
/// **Deferred flushing** (`/dev/power` `ext2_flush_ms`, off by default). Off, every file
/// `write` ends with [`Ext2Filesystem::flush_meta`]: data and inode-table blocks reach the
/// device before the syscall returns, ~130 us per `write` on the yoga7's NVMe, so a program
/// logging 1,100 lines to a file paid 150 ms for it. On, the write leaves its blocks dirty in the
/// write-back cache and raises [`FLUSH_PENDING`]; the kernel's flusher runs `sync` on its period,
/// and `fsync`/`syncfs`/`sync`/`reboot` flush as before. A crash then loses at most one period
/// of writes, the class of a default (non-`sync`) Linux ext2 mount. Journaled (ext4) mounts keep
/// the per-op flush. `docs/archive/EXT2_SYNC_WRITE_COST.md`.
static DEFERRED_FLUSH: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// A deferred write left dirty blocks since the flusher last looked.
static FLUSH_PENDING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Turn deferred flushing on or off for every ext2 mount. Turning it off does not flush by
/// itself: the caller syncs once afterwards.
pub fn set_deferred_flush(on: bool) {
    DEFERRED_FLUSH.store(on, Ordering::Release);
}

/// Is deferred flushing on?
#[must_use]
pub fn deferred_flush() -> bool {
    DEFERRED_FLUSH.load(Ordering::Acquire)
}

/// Did a deferred write leave dirty blocks since the last call? Clears the flag; the caller
/// then syncs. A write racing the sync raises it again, so at worst one extra sync runs.
pub fn take_flush_pending() -> bool {
    FLUSH_PENDING.swap(false, Ordering::AcqRel)
}

static CACHE_HITS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static CACHE_MISSES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Slots currently allocated / total slots the cap allows. Occupancy is what
/// distinguishes "the cache is too small and thrashing" from "the working set
/// fits and misses are just cold-start": a cache that never fills cannot be
/// improved by raising the cap, whatever the miss count says.
static CACHE_SLOTS_USED: AtomicUsize = AtomicUsize::new(0);
static CACHE_SLOTS_CAP: AtomicUsize = AtomicUsize::new(0);

/// `ETXTBSY`: a file that some process is executing may not have its data changed (`akuma_primitives::text_busy`). Asked at every
/// place this filesystem writes a regular file's data or size, by inode, so a descriptor opened for writing before the `execve`
/// is stopped as well as a fresh `open`. Unlinking and renaming over the file stay allowed; the running image keeps its inode.
fn deny_if_text_busy(fs: u32, inode_num: u32) -> Result<(), FsError> {
    if akuma_primitives::text_busy::is_busy(fs, inode_num) { Err(FsError::TextBusy) } else { Ok(()) }
}


/// Set the upper bound (bytes) on the ext2 block cache backing store.
///
/// The kernel derives this from detected RAM — `min(RAM/8, 128 MB)` as of
/// `src/fs.rs` — and calls it once before mounting the filesystem.
pub fn set_cache_cap_bytes(bytes: usize) {
    CACHE_CAP_BYTES.store(bytes, Ordering::Relaxed);
}

/// `(hits, misses)` since boot for the block cache.
#[must_use]
pub fn cache_stats() -> (u64, u64) {
    (CACHE_HITS.load(Ordering::Relaxed), CACHE_MISSES.load(Ordering::Relaxed))
}

/// `(slots_in_use, slot_capacity)` for the large block cache.
///
/// Equal values mean the cache is full and the clock is evicting;
/// `slots_in_use` well under capacity means the whole touched working set is
/// resident and a larger cap would buy nothing.
#[must_use]
pub fn cache_occupancy() -> (usize, usize) {
    (CACHE_SLOTS_USED.load(Ordering::Relaxed), CACHE_SLOTS_CAP.load(Ordering::Relaxed))
}

/// Target size of one backing chunk. The backing grows a whole chunk at a time,
/// so this is the largest single allocation the cache ever asks for, regardless
/// of `capacity_blocks`.
///
/// **Sized 64 KB, not 1 MB (2026-09-03).** A kernel-heap span must be
/// *physically* contiguous (the heap lives in the `phys_to_virt` linear map), so
/// a 1 MB chunk demanded a 256-page run from a PMM that a running build has
/// checkerboarded. Measured at `MEMORY=2048`: `[OOM] allocation of 1048576 bytes
/// failed` with **893 MB still free** — `handle_oom`'s "true fragmentation OOM"
/// path, which kills a process. 64 KB needs a 16-page run instead, and costs
/// only a longer `chunks` vector (16x more entries, 8 bytes each). The cap and
/// the total footprint are unchanged.
///
/// A single contiguous `Vec<u8>` was the original design and it does not scale:
/// `Vec` growth doubles, so a 512 MB cap meant a `realloc(256 MB -> 512 MB)` with
/// both buffers live (~768 MB transient) and a 512 MB contiguous demand on the
/// kernel heap. Observed 2026-08-02 on the rustc benchmark: `[HEAP-GROW]
/// total=1152MB ... claimed=131074 pages`, PMM 908 518 -> 678 073 free pages
/// (~900 MB, never returned), after which sshd accepted connections but reset at
/// key exchange. Chunking bounds the allocation and never copies existing slots.
const CACHE_CHUNK_BYTES: usize = 1 << 16; // 64 KB

/// Clock (second-chance) block cache. Slots are allocated lazily (one backing
/// chunk at a time) up to `capacity_blocks`; thereafter the clock hand sweeps,
/// clearing reference bits, and evicts the first unreferenced slot.
///
/// **Write-back**: same dirty-bit contract as [`BlockRingCache`] — see the
/// struct docs there and `docs/archive/EXT2_WRITEBACK_DESIGN.md`.
pub(crate) struct ClockBlockCache {
    /// Slot data, split into fixed-size chunks of `chunk_blocks` slots each.
    /// Slot `i` lives in `chunks[i / chunk_blocks]` at byte offset
    /// `(i % chunk_blocks) * block_size`. Never reallocated once pushed, so a
    /// grow costs one `CACHE_CHUNK_BYTES` allocation and zero copying.
    chunks: Vec<Vec<u8>>,
    /// Slots per chunk; `>= 1` even when `block_size > CACHE_CHUNK_BYTES`.
    chunk_blocks: usize,
    /// Block number occupying each slot; `u32::MAX` = empty hole.
    tags: Vec<u32>,
    /// Clock reference bit per slot. `Cell` so a read (`get`) can set the bit
    /// through `&self` (it runs under the cache's spinlock, so no real sharing).
    ref_bits: Vec<Cell<bool>>,
    /// Write-back dirty bit per slot. Plain `bool`: only `&mut self` methods
    /// touch it, unlike `ref_bits`.
    dirty_bits: Vec<bool>,
    /// `block_num -> slot` for O(log n) lookup.
    index: BTreeMap<u32, usize>,
    hand: usize,
    block_size: usize,
    capacity_blocks: usize,
}

impl ClockBlockCache {
    pub(crate) fn new(block_size: usize) -> Self {
        let cap_bytes = CACHE_CAP_BYTES.load(Ordering::Relaxed);
        // At least the old ring's worth of slots; never zero.
        let capacity_blocks = core::cmp::max(64, cap_bytes / block_size.max(1));
        Self::with_capacity_blocks(block_size, capacity_blocks)
    }

    /// Construct with an explicit slot capacity (tests use this to avoid racing
    /// on the global `CACHE_CAP_BYTES` when run in parallel).
    pub(crate) fn with_capacity_blocks(block_size: usize, capacity_blocks: usize) -> Self {
        CACHE_SLOTS_CAP.store(capacity_blocks, Ordering::Relaxed);
        Self {
            chunks: Vec::new(),
            chunk_blocks: core::cmp::max(1, CACHE_CHUNK_BYTES / block_size.max(1)),
            tags: Vec::new(),
            ref_bits: Vec::new(),
            dirty_bits: Vec::new(),
            index: BTreeMap::new(),
            hand: 0,
            block_size,
            capacity_blocks,
        }
    }

    /// Byte range of `slot` within its chunk.
    fn slot_pos(&self, slot: usize) -> (usize, usize) {
        (slot / self.chunk_blocks, (slot % self.chunk_blocks) * self.block_size)
    }

    pub(crate) fn get(&self, block_num: u32) -> Option<&[u8]> {
        if let Some(&slot) = self.index.get(&block_num) {
            self.ref_bits[slot].set(true);
            let (chunk, off) = self.slot_pos(slot);
            Some(&self.chunks[chunk][off..off + self.block_size])
        } else {
            None
        }
    }

    /// Pick a slot for a new block: grow the backing while under capacity —
    /// pushing at most one `CACHE_CHUNK_BYTES` chunk, and only when the current
    /// chunk is full — otherwise run the clock. A dirty victim is flushed
    /// through `flush` before its slot is reused.
    fn alloc_slot(&mut self, flush: DevFlush<'_>) -> Result<usize, FsError> {
        let slots = self.tags.len();
        if slots < self.capacity_blocks {
            if slots % self.chunk_blocks == 0 {
                // New chunk needed. Its size is fixed, so heap demand never
                // scales with capacity_blocks and existing slots never move.
                self.chunks.push(vec![0u8; self.chunk_blocks * self.block_size]);
            }
            self.tags.push(u32::MAX);
            self.ref_bits.push(Cell::new(false));
            self.dirty_bits.push(false);
            CACHE_SLOTS_USED.store(self.tags.len(), Ordering::Relaxed);
            return Ok(slots);
        }
        loop {
            if self.hand >= slots {
                self.hand = 0;
            }
            if self.ref_bits[self.hand].get() {
                self.ref_bits[self.hand].set(false);
                self.hand = (self.hand + 1) % slots;
            } else {
                let victim_slot = self.hand;
                let victim = self.tags[victim_slot];
                if victim != u32::MAX && self.dirty_bits[victim_slot] {
                    let (chunk, off) = self.slot_pos(victim_slot);
                    let bs = self.block_size;
                    flush(victim, &self.chunks[chunk][off..off + bs])?;
                }
                self.hand = (victim_slot + 1) % slots;
                return Ok(victim_slot);
            }
        }
    }

    /// Occupy `slot` with `block_num`/`data` at dirtiness `dirty`, evicting the
    /// slot's prior occupant from the index.
    fn occupy(&mut self, slot: usize, block_num: u32, data: &[u8], dirty: bool) {
        let prev = self.tags[slot];
        if prev != u32::MAX {
            self.index.remove(&prev);
        }
        let (chunk, off) = self.slot_pos(slot);
        let bs = self.block_size;
        self.chunks[chunk][off..off + bs].copy_from_slice(data);
        self.tags[slot] = block_num;
        self.ref_bits[slot].set(true);
        self.dirty_bits[slot] = dirty;
        self.index.insert(block_num, slot);
    }

    /// Insert a clean block (device read fill). No duplicates; a dirty eviction
    /// victim is flushed first.
    pub(crate) fn insert(&mut self, block_num: u32, data: &[u8], flush: DevFlush<'_>) -> Result<(), FsError> {
        // Already present (another thread beat us, or a re-read): don't duplicate.
        if self.index.contains_key(&block_num) {
            return Ok(());
        }
        let slot = self.alloc_slot(flush)?;
        self.occupy(slot, block_num, data, false);
        Ok(())
    }

    /// Write a block's bytes into the cache, marking it dirty (write-back).
    pub(crate) fn write(&mut self, block_num: u32, data: &[u8], flush: DevFlush<'_>) -> Result<(), FsError> {
        if let Some(&slot) = self.index.get(&block_num) {
            let (chunk, off) = self.slot_pos(slot);
            let bs = self.block_size;
            self.chunks[chunk][off..off + bs].copy_from_slice(data);
            self.dirty_bits[slot] = true;
            self.ref_bits[slot].set(true);
            return Ok(());
        }
        let slot = self.alloc_slot(flush)?;
        self.occupy(slot, block_num, data, true);
        Ok(())
    }

    /// Overwrite a sub-block range of a resident block, marking it dirty.
    /// `false` (no-op) when not cached — caller falls back to fill-then-patch.
    pub(crate) fn patch(&mut self, block_num: u32, off: usize, data: &[u8]) -> bool {
        match self.index.get(&block_num) {
            Some(&slot) => {
                let (chunk, base) = self.slot_pos(slot);
                self.chunks[chunk][base + off..base + off + data.len()].copy_from_slice(data);
                self.dirty_bits[slot] = true;
                self.ref_bits[slot].set(true);
                true
            }
            None => false,
        }
    }

    /// Drop a block without flushing, dirty or not (invalidate-on-free, D-3).
    pub(crate) fn remove(&mut self, block_num: u32) {
        if let Some(slot) = self.index.remove(&block_num) {
            self.tags[slot] = u32::MAX;
            self.ref_bits[slot].set(false);
            self.dirty_bits[slot] = false;
        }
    }

    /// Is `block_num` resident with unflushed bytes? (See [`BlockRingCache::is_dirty`].)
    pub(crate) fn is_dirty(&self, block_num: u32) -> bool {
        match self.index.get(&block_num) {
            Some(&slot) => self.dirty_bits[slot],
            None => false,
        }
    }

    /// Flush dirty blocks passing `keep` to the device, in slot order (D-2).
    pub(crate) fn flush_dirty(
        &mut self,
        keep: &dyn Fn(u32) -> bool,
        flush: DevFlush<'_>,
    ) -> Result<(), FsError> {
        for slot in 0..self.tags.len() {
            let tag = self.tags[slot];
            if tag != u32::MAX && self.dirty_bits[slot] && keep(tag) {
                let (chunk, off) = self.slot_pos(slot);
                let bs = self.block_size;
                flush(tag, &self.chunks[chunk][off..off + bs])?;
                self.dirty_bits[slot] = false;
            }
        }
        Ok(())
    }
}

/// Diagnostic (2026-08-15 zero-page hunt): cache hits whose bytes did not match
/// a direct disk re-read (`[E2C-BAD]`). Non-zero means this layer is serving
/// stale data — the "wrong bytes" half of the self-host ICE residue.
pub static E2_CACHE_VERIFY_MISMATCH: AtomicUsize = AtomicUsize::new(0);

/// Runtime gate for the `[E2C-BAD]` verification — **default off**, and that is
/// load-bearing, not a nicety: re-reading every cache hit from disk doubles I/O
/// on the hottest path in the self-host build and serialises exactly the
/// interleavings a coherence race needs. The first instrumented arm went 4/4
/// green with it on and proved nothing (hunt §13, handoff rule 10). Turn it on
/// only when actively chasing T4, and never trust a rate scored with it on.
pub static E2_VERIFY_HITS: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Diagnostic (2026-08-15 zero-page hunt): `read_at_by_inode` calls that hit the
/// EOF arm with a non-zero offset (`[E2-EOF]`) — the caller's mmap-time `filesz`
/// said the file extended further than the inode's size says now. Normal EOFs
/// (pread at end of file) land here too, so this is a *rate* signal: a burst
/// correlated with `[FILL-SHORT]` is the defect.
pub static E2_READ_AT_EOF: AtomicUsize = AtomicUsize::new(0);

/// `free_block` calls for a block whose bitmap bit was already clear (ignored,
/// printed as `[E2-DFREE]` for the first 32).
pub static E2_DOUBLE_FREE: AtomicUsize = AtomicUsize::new(0);

// ==========================================================================
// Deferred inode frees — "unlinked but still mapped"
// ==========================================================================

/// Slots for inodes unlinked while still mapped.
///
/// Sized for the worst case observed in a `-j4` self-host build, where the whole
/// deferred set drains within a handful of unlinks (`cargo` unlinks ~1000 files
/// per build, and every one of them drains this list first).
///
/// A fixed array of atomics rather than a `Vec` because it is manipulated under
/// the state write lock on paths that must not allocate, and because a bounded
/// structure cannot itself become the reason a free is lost.
/// Slots for inodes awaiting a deferred free.
///
/// **256 until 2026-09-03, and that bound was the whole of the ~148 MB/build
/// on-disk leak.** `ext2probe`'s pinned phase unlinks 1200 files while a mapping
/// holds each one: 256 fitted the list and were freed correctly, and
/// `defer_leak` came out at **exactly 944** — `1200 - 256` — with 62.7 MB of
/// blocks abandoned (`EXT2_UNLINK_INODE_BLOCK_LEAK.md` §2.3).
///
/// Sized against *peak concurrent* deferrals rather than the cumulative total,
/// because the list drains as soon as pins drop (`defer=0` after every probe
/// run). 4096 entries is 16 KB of `.bss` and covers the probe's 1200 with room;
/// `release_last_link` additionally forces a drain and retries before it will
/// leak, so the bound has to be exceeded by inodes that are *all still pinned*
/// at one instant for anything to be lost.
const DEFERRED_FREE_SLOTS: usize = 4096;

/// The per-filesystem list of inodes whose last name was removed while a mapping
/// still held them pinned. The dirent is gone, but the inode keeps its size and
/// block pointers so the mapping goes on reading real data; the truncate and the
/// bitmap free happen in [`Ext2Filesystem::drain_deferred_frees`] once the last
/// pin drops. `0` means an empty slot.
///
/// **Per-filesystem, not global**, and that is a correctness requirement rather
/// than tidiness: an inode number only means something relative to the
/// filesystem that issued it, so a shared list would let one mount's drain free
/// an unrelated inode on another. (The global version of this list failed
/// exactly that way against the test suite's parallel mounts.)
struct DeferredFrees {
    // Construct directly on the heap: moving a 16 KiB inline array through
    // mount's return values overflowed the 32 KiB guest kernel stack.
    slots: Box<[AtomicU32]>,
    /// `inode_pin::unpin_epoch()` when this list was last drained. A queued
    /// inode becomes freeable the moment its last pin goes - an `munmap`, a
    /// `close`, a process exit - and none of those is a filesystem call, so
    /// [`Ext2Filesystem::write_state`] drains whenever the epoch has moved.
    /// Draining only on unlink, as before, left the blocks allocated until some
    /// unrelated file was deleted, and on disk across a crash.
    drained_at: AtomicU64,
}

impl DeferredFrees {
    fn new() -> Self {
        Self {
            slots: (0..DEFERRED_FREE_SLOTS).map(|_| AtomicU32::new(0)).collect::<Vec<_>>().into_boxed_slice(),
            drained_at: AtomicU64::new(0),
        }
    }

    /// Record `inode` for a later free. `false` means there was no room.
    ///
    /// `#[must_use]`, and that attribute is the fix for a real defect: the sole
    /// caller invoked this as a bare statement, so `false` — "I could not record
    /// this, you must handle it" — was silently discarded and the caller went on
    /// to zero `hard_links` and write the inode back, leaving it allocated with
    /// no name and no queued free. That is the on-disk leak.
    ///
    /// Deliberately does **not** touch [`DEFERRED_FREE_LEAKED`]: it does not
    /// know whether the caller will retry, and counting here double-counted a
    /// single inode across a drain-and-retry. The caller increments it at the
    /// point it actually gives up.
    #[must_use]
    fn push(&self, inode: u32) -> bool {
        for slot in &self.slots {
            if slot.load(Ordering::Relaxed) != 0 {
                continue;
            }
            if slot.compare_exchange(0, inode, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                DEFERRED_FREE_PENDING.fetch_add(1, Ordering::Relaxed);
                return true;
            }
        }
        false
    }
}

/// Inodes currently awaiting a deferred free, across every mount, for the
/// `[Mem]` dump. Tracked as a counter because the lists themselves are
/// per-filesystem and the dump has no filesystem in hand.
pub static DEFERRED_FREE_PENDING: AtomicUsize = AtomicUsize::new(0);

/// Inodes leaked rather than freed, because they were unlinked while pinned and
/// the deferral list was full.
///
/// Leaked blocks are recoverable (`e2fsck` reconnects them to `lost+found`);
/// bytes handed to the wrong reader are not, which is why this is the direction
/// the overflow falls. Non-zero here means the bound needs raising.
/// Times [`Ext2Filesystem::drain_deferred_frees`] has been entered, and inodes it
/// has actually freed.
///
/// These exist because the queue was observed climbing to 3022 entries across six
/// builds while at most 99 inodes were pinned and `pin_ovf` was 0 — a state that
/// the drain's own logic says is impossible, since one call sweeps every slot and
/// frees each unpinned entry, and `allocate_inode` calls it thousands of times
/// per build. The counters separate the three explanations that the queue length
/// alone cannot: **never ran** (`calls` flat), **ran and skipped** (`calls` rises,
/// `freed` flat — so `is_pinned` is answering `true`, e.g. for a reused inode
/// number), or **ran and was out-run** (both rise, queue still grows).
/// `EXT2_UNLINK_INODE_BLOCK_LEAK.md` §2.6.
///
/// Written only under `feature = "pmm-instr"`; without it they stay 0. The
/// statics remain compiled so `[INODE]`'s formatting needs no `cfg` of its own.
pub static DEFERRED_DRAIN_CALLS: AtomicUsize = AtomicUsize::new(0);
pub static DEFERRED_DRAIN_FREED: AtomicUsize = AtomicUsize::new(0);
/// Entries a drain pass skipped because [`is_pinned`] said the inode was still
/// mapped. A large value against a small `[INODE] pin=` is the "reused inode
/// number" signature.
pub static DEFERRED_DRAIN_SKIPPED: AtomicUsize = AtomicUsize::new(0);

pub static DEFERRED_FREE_LEAKED: AtomicUsize = AtomicUsize::new(0);

/// Inodes currently awaiting their deferred free, for the `[Mem]`/PSTATS dump.
#[must_use]
pub fn deferred_free_pending() -> usize {
    DEFERRED_FREE_PENDING.load(Ordering::Relaxed)
}

/// The thread hooks are **gone** (2026-08-31, `AKUMA_EXT2_CLEANUP.md` §4.4).
///
/// `init_thread_hooks(current_thread_id, is_thread_dead)` existed only to serve
/// the orphaned-write-lock recovery: the acquisition loops recorded a tid, and
/// every 10 000 spins asked the scheduler whether that tid was still alive so
/// they could `force_unlock_write()` a third-party lock. Both questions are now
/// somebody else's — the acquire-side identity is read natively by
/// `akuma_primitives::preempt::current_tid()` inside the lock, and liveness is
/// never *asked*: the runtime *reports* a death by calling
/// [`Ext2Filesystem::abandon_tid`]. This crate no longer names a tid at all.
// The "this inode number is being reissued" callback is `akuma_vfs::inode_freed` since 2026-12-08: the memory
// filesystem reissues numbers too. Re-exported here so every kernel's registration call is unchanged.
use akuma_vfs::inode_freed::on_inode_freed;
pub use akuma_vfs::inode_freed::init_inode_freed_hook;

// ============================================================================
// Constants
// ============================================================================

/// Ext2 superblock magic number
const EXT2_MAGIC: u16 = 0xEF53;

/// Superblock offset from start of disk (always 1024 bytes)
const SUPERBLOCK_OFFSET: u64 = 1024;

/// Root directory inode number
const ROOT_INODE: u32 = 2;

/// File type constants (from inode type_perms field)
const S_IFREG: u16 = 0x8000; // Regular file
const S_IFDIR: u16 = 0x4000; // Directory
const S_IFLNK: u16 = 0xA000; // Symbolic link
/// `i_flags`: the directory carries an htree index (`dir_index`). This driver does not maintain one.
const EXT2_INDEX_FL: u32 = 0x1000;
/// Unix-domain socket node. Created by `bind(2)` on an AF_UNIX pathname; it
/// carries no data, only the type bits.
///
/// Those bits are the whole point. A client connecting to a unix socket
/// `stat`s the path and checks `S_ISSOCK` first — before this existed, `bind`
/// created an ordinary file and `stat` reported `S_IFREG`, so a conformant
/// client refused to connect to a socket that was working perfectly. Caught by
/// `nettest-unix path` diffing against its Linux control arm
/// (`docs/archive/UNIX_SOCKET_IMPROVEMENTS.md` G7).
const S_IFSOCK: u16 = 0xC000; // Unix-domain socket
/// Named pipe (`mkfifo`). Like a socket node it carries no data blocks: the
/// pipe is the kernel's, keyed by this inode while anything has it open.
const S_IFIFO: u16 = 0x1000;

/// Default permissions for new files/directories
const DEFAULT_FILE_PERMS: u16 = S_IFREG | 0o644;
const DEFAULT_DIR_PERMS: u16 = S_IFDIR | 0o755;
const DEFAULT_SYMLINK_PERMS: u16 = S_IFLNK | 0o777;
/// A socket node is `srwxr-xr-x`: the permission bits are what govern who may
/// `connect`, and Linux applies the process umask to `0o777` here. There is no
/// per-process umask in this kernel, so 0o755 is used directly.
const DEFAULT_SOCKET_PERMS: u16 = S_IFSOCK | 0o755;
/// `prw-r--r--`: `mkfifo`'s 0o666 under the usual 022 umask (no per-process
/// umask in this kernel, as for sockets).
const DEFAULT_FIFO_PERMS: u16 = S_IFIFO | 0o644;

/// Size of the inline symlink window: direct_blocks[12] + indirect + double_indirect + triple_indirect = 60 bytes.
/// A target is **stored** there only when it is shorter than this (the format reserves the last byte for a NUL, and
/// `e2fsck` clears a 60-byte inline link); one of exactly 60 bytes is still read, older kernels wrote them.
pub(crate) const FAST_SYMLINK_MAX: usize = 60;

/// Directory entry file type constants
const FT_REG_FILE: u8 = 1;
const FT_DIR: u8 = 2;
/// `EXT2_FT_SOCK`. Recorded in the directory entry alongside the inode's type
/// bits so `getdents64` reports `DT_SOCK` without having to read the inode.
const FT_SOCK: u8 = 6;
/// `EXT2_FT_FIFO`.
const FT_FIFO: u8 = 5;
const FT_SYMLINK: u8 = 7;

/// `EXT2_FEATURE_INCOMPAT_FILETYPE`: directory entries carry a file type in byte 7.
/// Without it that byte is the high half of a 16-bit `name_len`: it must be written
/// 0 (e2fsck clears anything else, 42,815 entries on one guest disk) and read as
/// "unknown", never as a type.
const INCOMPAT_FILETYPE: u32 = 0x0002;

/// The type byte a new directory entry gets: `ft` on a filesystem with
/// [`INCOMPAT_FILETYPE`], else 0.
fn stored_dirent_type(state: &Ext2State, ft: u8) -> u8 {
    if state.superblock.feature_incompat & INCOMPAT_FILETYPE != 0 { ft } else { 0 }
}

/// `EXT2_LINK_MAX`: Linux refuses a link past this with `EMLINK`.
const LINK_MAX: u16 = 65_000;

/// The directory-entry file type for an inode's type bits — what `getdents64`
/// reports as `d_type` without reading the inode. Every type this filesystem
/// creates has its own code; anything else is "unknown" (0), which readers
/// resolve with a `stat`.
const fn dirent_type(type_perms: u16) -> u8 {
    match type_perms & 0xF000 {
        S_IFREG => FT_REG_FILE,
        S_IFDIR => FT_DIR,
        S_IFLNK => FT_SYMLINK,
        S_IFSOCK => FT_SOCK,
        S_IFIFO => FT_FIFO,
        _ => 0,
    }
}

/// Minimum directory entry size (inode + rec_len + name_len + file_type)
pub(crate) const DIR_ENTRY_HEADER_SIZE: usize = 8;

/// One directory block's outcome in [`Ext2Filesystem::find_in_dir`].
enum Scan {
    Found(u32),
    /// The entry chain ended (`rec_len == 0`): no entry in the rest of the
    /// directory is reachable, so the whole scan stops — `parse_directory`'s
    /// break, expressed per block.
    Broken,
    KeepGoing,
}

// ============================================================================
// On-disk Structures
// ============================================================================
//
// Layout is pinned twice, on purpose (docs/archive/AKUMA_EXT2_CLEANUP.md §2.2):
//
// 1. `repr(C)` + the `offset_of!`/`size_of` assertions below state the
//    on-disk layout the ext2 spec defines, and a wrong field order or width is
//    a compile error instead of a silent misparse of a real filesystem. The
//    structs were `packed` while code reinterpreted them as raw bytes; the
//    codec below made that unnecessary, and `repr(C)` keeps every asserted
//    offset (all fields land naturally aligned, which the size assertions
//    prove — any accidental padding changes the size and fails the build).
// 2. The `parse`/`serialize` impls under "On-disk layout codec" restate each
//    offset as an explicit little-endian read/write, bounds-checked and
//    host-endian-independent. Round-trip tests in `crates/akuma-kernel-tests-aarch64/src/tests.rs` prove the two
//    statements agree; a misplaced offset fails a test instead of a live disk.
//
// Nothing reinterprets these structs as bytes any more — every read from a
// device buffer goes through `parse` and every write through `serialize`.

/// Ext2 Superblock (located at byte offset 1024)
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Superblock {
    pub(crate) total_inodes: u32,
    pub(crate) total_blocks: u32,
    pub(crate) superuser_blocks: u32,
    pub(crate) unallocated_blocks: u32,
    pub(crate) unallocated_inodes: u32,
    pub(crate) first_data_block: u32,
    pub(crate) block_size_log: u32,
    pub(crate) fragment_size_log: u32,
    pub(crate) blocks_per_group: u32,
    pub(crate) fragments_per_group: u32,
    pub(crate) inodes_per_group: u32,
    pub(crate) last_mount_time: u32,
    pub(crate) last_written_time: u32,
    pub(crate) mount_count: u16,
    pub(crate) max_mount_count: u16,
    pub(crate) magic: u16,
    pub(crate) fs_state: u16,
    pub(crate) error_handling: u16,
    pub(crate) version_minor: u16,
    pub(crate) last_check_time: u32,
    pub(crate) check_interval: u32,
    pub(crate) creator_os: u32,
    pub(crate) version_major: u32,
    pub(crate) reserved_uid: u16,
    pub(crate) reserved_gid: u16,
    pub(crate) first_inode: u32,
    pub(crate) inode_size: u16,
    pub(crate) block_group: u16,
    pub(crate) feature_compat: u32,
    pub(crate) feature_incompat: u32,
    pub(crate) feature_ro_compat: u32,
    pub(crate) uuid: [u8; 16],
    pub(crate) volume_name: [u8; 16],
    pub(crate) last_mounted: [u8; 64],
    pub(crate) algo_bitmap: u32,
    pub(crate) _padding: [u8; 820],
}

/// Block Group Descriptor
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct BlockGroupDescriptor {
    pub(crate) block_bitmap: u32,
    pub(crate) inode_bitmap: u32,
    pub(crate) inode_table: u32,
    pub(crate) free_blocks_count: u16,
    pub(crate) free_inodes_count: u16,
    pub(crate) used_dirs_count: u16,
    pub(crate) _padding: u16,
    pub(crate) _reserved: [u8; 12],
}

/// Inode structure
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Inode {
    pub(crate) type_perms: u16,
    pub(crate) uid: u16,
    pub(crate) size_lower: u32,
    pub(crate) access_time: u32,
    pub(crate) creation_time: u32,
    pub(crate) modification_time: u32,
    pub(crate) deletion_time: u32,
    pub(crate) gid: u16,
    pub(crate) hard_links: u16,
    pub(crate) sectors_used: u32,
    pub(crate) flags: u32,
    pub(crate) os_specific_1: u32,
    pub(crate) direct_blocks: [u32; 12],
    pub(crate) indirect_block: u32,
    pub(crate) double_indirect_block: u32,
    pub(crate) triple_indirect_block: u32,
    pub(crate) generation: u32,
    pub(crate) file_acl: u32,
    pub(crate) size_upper: u32,
    pub(crate) fragment_addr: u32,
    pub(crate) os_specific_2: [u8; 12],
    /// In-memory identity for checksums; never serialized.
    pub(crate) number: u32,
}

impl Default for Inode {
    fn default() -> Self {
        Self {
            type_perms: 0,
            uid: 0,
            size_lower: 0,
            access_time: 0,
            creation_time: 0,
            modification_time: 0,
            deletion_time: 0,
            gid: 0,
            hard_links: 0,
            sectors_used: 0,
            flags: 0,
            os_specific_1: 0,
            direct_blocks: [0; 12],
            indirect_block: 0,
            double_indirect_block: 0,
            triple_indirect_block: 0,
            generation: 0,
            file_acl: 0,
            size_upper: 0,
            fragment_addr: 0,
            os_specific_2: [0; 12],
            number: 0,
        }
    }
}

/// Directory entry (variable size on disk)
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct DirEntryRaw {
    pub(crate) inode: u32,
    pub(crate) rec_len: u16,
    pub(crate) name_len: u8,
    pub(crate) file_type: u8,
}

// Layout assertions — see the section header above. The offsets are the ext2
// spec positions; the codec's explicit offsets must agree with these, which is
// what the round-trip tests prove.
const _: () = assert!(size_of::<Superblock>() == 1024);
const _: () = assert!(offset_of!(Superblock, magic) == 56);
const _: () = assert!(offset_of!(Superblock, version_major) == 76);
const _: () = assert!(offset_of!(Superblock, inode_size) == 88);
const _: () = assert!(offset_of!(Superblock, first_data_block) == 20);
const _: () = assert!(offset_of!(Superblock, block_size_log) == 24);
const _: () = assert!(offset_of!(Superblock, blocks_per_group) == 32);
const _: () = assert!(offset_of!(Superblock, inodes_per_group) == 40);
const _: () = assert!(offset_of!(Superblock, total_blocks) == 4);
const _: () = assert!(offset_of!(Superblock, total_inodes) == 0);
const _: () = assert!(offset_of!(Superblock, unallocated_blocks) == 12);
const _: () = assert!(offset_of!(Superblock, unallocated_inodes) == 16);

const _: () = assert!(size_of::<BlockGroupDescriptor>() == 32);
const _: () = assert!(offset_of!(BlockGroupDescriptor, block_bitmap) == 0);
const _: () = assert!(offset_of!(BlockGroupDescriptor, inode_bitmap) == 4);
const _: () = assert!(offset_of!(BlockGroupDescriptor, inode_table) == 8);
const _: () = assert!(offset_of!(BlockGroupDescriptor, free_blocks_count) == 12);
const _: () = assert!(offset_of!(BlockGroupDescriptor, free_inodes_count) == 14);
const _: () = assert!(offset_of!(BlockGroupDescriptor, used_dirs_count) == 16);

const _: () = assert!(offset_of!(Inode, number) == 128);
const _: () = assert!(offset_of!(Inode, type_perms) == 0);
const _: () = assert!(offset_of!(Inode, uid) == 2);
const _: () = assert!(offset_of!(Inode, size_lower) == 4);
const _: () = assert!(offset_of!(Inode, gid) == 24);
const _: () = assert!(offset_of!(Inode, hard_links) == 26);
const _: () = assert!(offset_of!(Inode, sectors_used) == 28);
const _: () = assert!(offset_of!(Inode, direct_blocks) == 40);
const _: () = assert!(offset_of!(Inode, indirect_block) == 88);
const _: () = assert!(offset_of!(Inode, double_indirect_block) == 92);
const _: () = assert!(offset_of!(Inode, triple_indirect_block) == 96);
const _: () = assert!(offset_of!(Inode, generation) == 100);
const _: () = assert!(offset_of!(Inode, file_acl) == 104);
const _: () = assert!(offset_of!(Inode, size_upper) == 108);
const _: () = assert!(offset_of!(Inode, fragment_addr) == 112);

const _: () = assert!(size_of::<DirEntryRaw>() == DIR_ENTRY_HEADER_SIZE);
const _: () = assert!(offset_of!(DirEntryRaw, inode) == 0);
const _: () = assert!(offset_of!(DirEntryRaw, rec_len) == 4);
const _: () = assert!(offset_of!(DirEntryRaw, name_len) == 6);
const _: () = assert!(offset_of!(DirEntryRaw, file_type) == 7);

// ============================================================================
// On-disk layout codec
// ============================================================================
//
// Explicit offset-based parse/serialize for the four on-disk structures
// (docs/archive/AKUMA_EXT2_CLEANUP.md §2.2). This replaces the old
// `read_unaligned`/`from_raw_parts` blits: every offset below is stated twice
// by hand (read and write), is checkable against the ext2 spec by eye, and is
// bounds-checked — a short or corrupt buffer yields `None`, never an out-of-
// bounds read. All multi-byte fields are `from_le_bytes`/`to_le_bytes`, so the
// format's little-endianness is explicit instead of borrowing the host's.
//
// The padding/reserved fields are carried verbatim (not interpreted) so a
// write-back of a parsed structure is byte-faithful to what was read; ext2
// reserves those bytes and e2fsck notices when drivers scribble on them.

/// Little-endian `u16` at byte offset `at`, or `None` past the end of `buf`.
fn le_u16(buf: &[u8], at: usize) -> Option<u16> {
    let b: [u8; 2] = buf.get(at..at + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(b))
}

/// Little-endian `u32` at byte offset `at`, or `None` past the end of `buf`.
fn le_u32(buf: &[u8], at: usize) -> Option<u32> {
    let b: [u8; 4] = buf.get(at..at + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(b))
}

fn put_u16(out: &mut [u8], at: usize, v: u16) {
    out[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

fn put_u32(out: &mut [u8], at: usize, v: u32) {
    out[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

impl Superblock {
    pub(crate) const SIZE: usize = size_of::<Self>();

    /// Parse the 1024-byte superblock image read from [`SUPERBLOCK_OFFSET`].
    /// `None` on a short buffer — the caller has already checked the magic by
    /// the time validation matters, and every disk-supplied *arithmetic* input
    /// is validated at the mount path (see `Ext2Filesystem::new_with_cache_cap`).
    pub(crate) fn parse(buf: &[u8]) -> Option<Self> {
        Some(Self {
            total_inodes: le_u32(buf, 0)?,
            total_blocks: le_u32(buf, 4)?,
            superuser_blocks: le_u32(buf, 8)?,
            unallocated_blocks: le_u32(buf, 12)?,
            unallocated_inodes: le_u32(buf, 16)?,
            first_data_block: le_u32(buf, 20)?,
            block_size_log: le_u32(buf, 24)?,
            fragment_size_log: le_u32(buf, 28)?,
            blocks_per_group: le_u32(buf, 32)?,
            fragments_per_group: le_u32(buf, 36)?,
            inodes_per_group: le_u32(buf, 40)?,
            last_mount_time: le_u32(buf, 44)?,
            last_written_time: le_u32(buf, 48)?,
            mount_count: le_u16(buf, 52)?,
            max_mount_count: le_u16(buf, 54)?,
            magic: le_u16(buf, 56)?,
            fs_state: le_u16(buf, 58)?,
            error_handling: le_u16(buf, 60)?,
            version_minor: le_u16(buf, 62)?,
            last_check_time: le_u32(buf, 64)?,
            check_interval: le_u32(buf, 68)?,
            creator_os: le_u32(buf, 72)?,
            version_major: le_u32(buf, 76)?,
            reserved_uid: le_u16(buf, 80)?,
            reserved_gid: le_u16(buf, 82)?,
            first_inode: le_u32(buf, 84)?,
            inode_size: le_u16(buf, 88)?,
            block_group: le_u16(buf, 90)?,
            feature_compat: le_u32(buf, 92)?,
            feature_incompat: le_u32(buf, 96)?,
            feature_ro_compat: le_u32(buf, 100)?,
            uuid: buf.get(104..120)?.try_into().ok()?,
            volume_name: buf.get(120..136)?.try_into().ok()?,
            last_mounted: buf.get(136..200)?.try_into().ok()?,
            algo_bitmap: le_u32(buf, 200)?,
            // Bytes 204..1024: reserved. Carried verbatim so a write-back is
            // byte-identical to the image we mounted.
            _padding: buf.get(204..Self::SIZE)?.try_into().ok()?,
        })
    }

    /// Serialize to the exact-size superblock image (1024 bytes). `out` shorter
    /// than that panics — callers pass a `[u8; 1024]`.
    pub(crate) fn serialize(&self, out: &mut [u8]) {
        put_u32(out, 0, self.total_inodes);
        put_u32(out, 4, self.total_blocks);
        put_u32(out, 8, self.superuser_blocks);
        put_u32(out, 12, self.unallocated_blocks);
        put_u32(out, 16, self.unallocated_inodes);
        put_u32(out, 20, self.first_data_block);
        put_u32(out, 24, self.block_size_log);
        put_u32(out, 28, self.fragment_size_log);
        put_u32(out, 32, self.blocks_per_group);
        put_u32(out, 36, self.fragments_per_group);
        put_u32(out, 40, self.inodes_per_group);
        put_u32(out, 44, self.last_mount_time);
        put_u32(out, 48, self.last_written_time);
        put_u16(out, 52, self.mount_count);
        put_u16(out, 54, self.max_mount_count);
        put_u16(out, 56, self.magic);
        put_u16(out, 58, self.fs_state);
        put_u16(out, 60, self.error_handling);
        put_u16(out, 62, self.version_minor);
        put_u32(out, 64, self.last_check_time);
        put_u32(out, 68, self.check_interval);
        put_u32(out, 72, self.creator_os);
        put_u32(out, 76, self.version_major);
        put_u16(out, 80, self.reserved_uid);
        put_u16(out, 82, self.reserved_gid);
        put_u32(out, 84, self.first_inode);
        put_u16(out, 88, self.inode_size);
        put_u16(out, 90, self.block_group);
        put_u32(out, 92, self.feature_compat);
        put_u32(out, 96, self.feature_incompat);
        put_u32(out, 100, self.feature_ro_compat);
        out[104..120].copy_from_slice(&self.uuid);
        out[120..136].copy_from_slice(&self.volume_name);
        out[136..200].copy_from_slice(&self.last_mounted);
        put_u32(out, 200, self.algo_bitmap);
        out[204..Self::SIZE].copy_from_slice(&self._padding);
    }
}

impl BlockGroupDescriptor {
    pub(crate) const SIZE: usize = size_of::<Self>();

    /// Parse one 32-byte block-group descriptor out of the BGD table block.
    pub(crate) fn parse(buf: &[u8]) -> Option<Self> {
        Some(Self {
            block_bitmap: le_u32(buf, 0)?,
            inode_bitmap: le_u32(buf, 4)?,
            inode_table: le_u32(buf, 8)?,
            free_blocks_count: le_u16(buf, 12)?,
            free_inodes_count: le_u16(buf, 14)?,
            used_dirs_count: le_u16(buf, 16)?,
            _padding: le_u16(buf, 18)?,
            _reserved: buf.get(20..Self::SIZE)?.try_into().ok()?,
        })
    }

    /// Serialize to the exact-size 32-byte descriptor image.
    pub(crate) fn serialize(&self, out: &mut [u8]) {
        put_u32(out, 0, self.block_bitmap);
        put_u32(out, 4, self.inode_bitmap);
        put_u32(out, 8, self.inode_table);
        put_u16(out, 12, self.free_blocks_count);
        put_u16(out, 14, self.free_inodes_count);
        put_u16(out, 16, self.used_dirs_count);
        put_u16(out, 18, self._padding);
        out[20..Self::SIZE].copy_from_slice(&self._reserved);
    }
}

/// The 15 block-pointer words of an inode (`direct_blocks[0..12]` plus the
/// three indirection pointers): bytes 40..100 of the serialized form. A fast
/// symlink's target lives in exactly this window — Linux's convention, so a
/// target written here is readable by Linux and e2fsck unchanged
/// (docs/archive/AKUMA_EXT2_CLEANUP.md §3).
pub(crate) const INODE_POINTER_WORDS: usize = 15;
pub(crate) const INODE_POINTERS_OFFSET: usize = offset_of!(Inode, direct_blocks);

impl Inode {
    pub(crate) const SIZE: usize = 128;

    /// Where Linux keeps the high 16 bits of the owner and group: `osd2`'s
    /// `l_i_uid_high` and `l_i_gid_high`, inode bytes 120 and 122. Without them
    /// an id above 65535 truncates on disk.
    const UID_HIGH: usize = 4;
    const GID_HIGH: usize = 6;

    /// The full 32-bit owner.
    pub(crate) fn owner_uid(&self) -> u32 {
        let o = &self.os_specific_2;
        u32::from(self.uid) | u32::from(u16::from_le_bytes([o[Self::UID_HIGH], o[Self::UID_HIGH + 1]])) << 16
    }

    /// The full 32-bit group.
    pub(crate) fn owner_gid(&self) -> u32 {
        let o = &self.os_specific_2;
        u32::from(self.gid) | u32::from(u16::from_le_bytes([o[Self::GID_HIGH], o[Self::GID_HIGH + 1]])) << 16
    }

    /// Set the owner, low half in the classic field and high half in `osd2`.
    pub(crate) fn set_owner_uid(&mut self, uid: u32) {
        self.uid = uid as u16;
        self.os_specific_2[Self::UID_HIGH..Self::UID_HIGH + 2].copy_from_slice(&((uid >> 16) as u16).to_le_bytes());
    }

    pub(crate) fn set_owner_gid(&mut self, gid: u32) {
        self.gid = gid as u16;
        self.os_specific_2[Self::GID_HIGH..Self::GID_HIGH + 2].copy_from_slice(&((gid >> 16) as u16).to_le_bytes());
    }

    /// The size in bytes. A regular file's high word is `i_size_high`
    /// (`RO_COMPAT_LARGE_FILE`); in anything else the field is `i_dir_acl`, and
    /// the size is the low word alone.
    pub(crate) fn file_size(&self) -> u64 {
        let lo = u64::from(self.size_lower);
        if self.type_perms & 0xF000 == S_IFREG { lo | (u64::from(self.size_upper) << 32) } else { lo }
    }

    /// Set [`Self::file_size`]: the high word only in a regular file.
    pub(crate) fn set_file_size(&mut self, size: u64) {
        self.size_lower = size as u32;
        if self.type_perms & 0xF000 == S_IFREG {
            self.size_upper = (size >> 32) as u32;
        }
    }

    /// The `i`-th pointer word (0..[`INODE_POINTER_WORDS`]) as a plain field
    /// access. This is what lets the fast-symlink window be read and written
    /// byte-exactly without ever taking a reference into a packed struct or
    /// reinterpreting the inode as bytes.
    fn pointer_word(&self, i: usize) -> u32 {
        debug_assert!(i < INODE_POINTER_WORDS);
        match i {
            0..=11 => self.direct_blocks[i],
            12 => self.indirect_block,
            13 => self.double_indirect_block,
            14 => self.triple_indirect_block,
            _ => 0,
        }
    }

    /// Mutable form of [`Self::pointer_word`].
    fn pointer_word_mut(&mut self, i: usize) -> &mut u32 {
        debug_assert!(i < INODE_POINTER_WORDS);
        match i {
            0..=11 => &mut self.direct_blocks[i],
            12 => &mut self.indirect_block,
            13 => &mut self.double_indirect_block,
            _ => &mut self.triple_indirect_block,
        }
    }

    /// Store a fast-symlink target in the pointer-word window, zeroing it
    /// first. `target` longer than [`FAST_SYMLINK_MAX`] is truncated by the
    /// caller (the fast/slow split happens before this is reached).
    pub(crate) fn set_fast_symlink_target(&mut self, target: &[u8]) {
        for w in 0..INODE_POINTER_WORDS {
            *self.pointer_word_mut(w) = 0;
        }
        for (i, &b) in target.iter().take(FAST_SYMLINK_MAX).enumerate() {
            *self.pointer_word_mut(i / 4) |= u32::from(b) << (8 * (i % 4));
        }
    }

    /// Read back a fast-symlink target of `len` bytes (≤ [`FAST_SYMLINK_MAX`])
    /// from the pointer-word window, little-endian — the exact inverse of
    /// [`Self::set_fast_symlink_target`], and the exact bytes 40..100 of the
    /// serialized inode.
    pub(crate) fn fast_symlink_target(&self, len: usize) -> [u8; FAST_SYMLINK_MAX] {
        let mut out = [0u8; FAST_SYMLINK_MAX];
        for (i, b) in out.iter_mut().take(len).enumerate() {
            *b = (self.pointer_word(i / 4) >> (8 * (i % 4))) as u8;
        }
        out
    }

    /// Parse one [`Self::SIZE`]-byte inode-table entry. `buf` may be longer
    /// (rev-1 filesystems with larger on-disk inodes): only the first 128 bytes
    /// are read, and bounds-checking makes a short buffer `None` instead of an
    /// over-read — the mount path separately rejects `inode_size < 128`.
    pub(crate) fn parse(buf: &[u8]) -> Option<Self> {
        let mut direct_blocks = [0u32; 12];
        for (i, w) in direct_blocks.iter_mut().enumerate() {
            *w = le_u32(buf, INODE_POINTERS_OFFSET + i * 4)?;
        }
        Some(Self {
            type_perms: le_u16(buf, 0)?,
            uid: le_u16(buf, 2)?,
            size_lower: le_u32(buf, 4)?,
            access_time: le_u32(buf, 8)?,
            creation_time: le_u32(buf, 12)?,
            modification_time: le_u32(buf, 16)?,
            deletion_time: le_u32(buf, 20)?,
            gid: le_u16(buf, 24)?,
            hard_links: le_u16(buf, 26)?,
            sectors_used: le_u32(buf, 28)?,
            flags: le_u32(buf, 32)?,
            os_specific_1: le_u32(buf, 36)?,
            direct_blocks,
            indirect_block: le_u32(buf, 88)?,
            double_indirect_block: le_u32(buf, 92)?,
            triple_indirect_block: le_u32(buf, 96)?,
            generation: le_u32(buf, 100)?,
            file_acl: le_u32(buf, 104)?,
            size_upper: le_u32(buf, 108)?,
            fragment_addr: le_u32(buf, 112)?,
            os_specific_2: buf.get(116..Self::SIZE)?.try_into().ok()?,
            number: 0,
        })
    }

    /// Serialize to the exact-size 128-byte inode-table entry.
    pub(crate) fn serialize(&self, out: &mut [u8]) {
        put_u16(out, 0, self.type_perms);
        put_u16(out, 2, self.uid);
        put_u32(out, 4, self.size_lower);
        put_u32(out, 8, self.access_time);
        put_u32(out, 12, self.creation_time);
        put_u32(out, 16, self.modification_time);
        put_u32(out, 20, self.deletion_time);
        put_u16(out, 24, self.gid);
        put_u16(out, 26, self.hard_links);
        put_u32(out, 28, self.sectors_used);
        put_u32(out, 32, self.flags);
        put_u32(out, 36, self.os_specific_1);
        for (i, w) in self.direct_blocks.iter().enumerate() {
            put_u32(out, INODE_POINTERS_OFFSET + i * 4, *w);
        }
        put_u32(out, 88, self.indirect_block);
        put_u32(out, 92, self.double_indirect_block);
        put_u32(out, 96, self.triple_indirect_block);
        put_u32(out, 100, self.generation);
        put_u32(out, 104, self.file_acl);
        put_u32(out, 108, self.size_upper);
        put_u32(out, 112, self.fragment_addr);
        out[116..Self::SIZE].copy_from_slice(&self.os_specific_2);
    }
}

impl DirEntryRaw {
    /// Parse the fixed 8-byte header at the start of `buf` (callers pass the
    /// directory slice from the entry's own offset). `None` on a short tail —
    /// every caller's loop guard already promises 8 bytes, so this is belt
    /// and braces, not the primary defense.
    pub(crate) fn parse(buf: &[u8]) -> Option<Self> {
        Some(Self {
            inode: le_u32(buf, 0)?,
            rec_len: le_u16(buf, 4)?,
            name_len: *buf.get(6)?,
            file_type: *buf.get(7)?,
        })
    }

    /// The entry at `offset` of a directory's data, checked before a caller
    /// edits through it. `rec_len == 0` is returned as is (the chain ends;
    /// every walker breaks on it). Any other `rec_len` must hold the header
    /// and, for a live entry, its name; be a multiple of 4; and stay inside
    /// both `data` and its own `block_size` block (ext2 dirents never cross a
    /// block). Anything else is `FsError::Corrupt`: `add_dir_entry` used to
    /// trust an overrunning `rec_len` and index past the directory, which
    /// panicked the kernel while it held the BKL and stopped every core
    /// (`docs/archive/EXT2_DIRENT_OVERRUN_PANIC.md`).
    pub(crate) fn parse_checked(data: &[u8], offset: usize, block_size: usize) -> Result<Self, FsError> {
        let entry = Self::parse(data.get(offset..).ok_or(FsError::Corrupt)?).ok_or(FsError::Corrupt)?;
        let rec_len = entry.rec_len as usize;
        if rec_len == 0 {
            return Ok(entry);
        }
        let needed = if entry.inode == 0 { 0 } else { entry.name_len as usize };
        let in_block = offset % block_size;
        if rec_len < DIR_ENTRY_HEADER_SIZE + needed
            || rec_len % 4 != 0
            || offset + rec_len > data.len()
            || in_block + rec_len > block_size
        {
            return Err(FsError::Corrupt);
        }
        Ok(entry)
    }

    /// Serialize the 8-byte header into `out` at its start. The entry's
    /// `rec_len` padding (a real entry's `rec_len` may exceed
    /// header + name length) lives outside the header and is untouched here.
    pub(crate) fn serialize(&self, out: &mut [u8]) {
        put_u32(out, 0, self.inode);
        put_u16(out, 4, self.rec_len);
        out[6] = self.name_len;
        out[7] = self.file_type;
    }
}

// ============================================================================
// Ext2 Filesystem State
// ============================================================================

/// Internal filesystem state. `pub(crate)` so `mod tests` can reach `fs.state`;
/// nothing outside the crate names it.
pub(crate) struct Ext2State {
    superblock: Superblock,
    block_size: usize,
    inodes_per_group: u32,
    inode_size: u16,
    block_group_count: u32,
    descriptor_size: usize,
    /// CRC32C seed for ext4 metadata, if enabled on disk.
    #[cfg(feature = "ext4")]
    checksum_seed: Option<u32>,
    blocks_per_group: u32,
    first_data_block: u32,

    // ---- deferred metadata writeback (see `flush_meta`) ----
    //
    // The superblock free counts and every block-group descriptor's free counts
    // are updated on *every* block/inode allocate and free. Writing them through
    // per operation cost a full 1 KB superblock write + a BGD-block RMW per
    // allocated block — ~1000 device writes for a 2 MB file (see
    // `crates/akuma-ext2/README.md` § Performance). These fields hold the
    // authoritative in-memory copy; `flush_meta` writes the dirty ones to disk
    // at the end of every mutating `Filesystem` method and on `sync()`. Only the
    // write-locked allocator paths touch them, so a plain `Vec` is safe (no
    // concurrent readers of *these* fields — read-only paths that call
    // `read_bgd` only ever read `bgd.inode_table`, which never changes).
    /// `bgd_cache[g]` = the current BGD for group `g`, `None` until first read.
    bgd_cache: Vec<Option<BlockGroupDescriptor>>,
    /// `bgd_dirty[g]` = group `g`'s BGD differs from disk.
    bgd_dirty: Vec<bool>,
    /// The in-memory superblock is ahead of disk.
    sb_dirty: bool,
    /// Allocation bitmap blocks (block-bitmap / inode-bitmap) touched by the
    /// allocators, `(physical block number, contents, dirty)`. Same rationale as
    /// `bgd_cache`: a 2 MB write set + cleared ~512 bits in one block, each a
    /// full-block RMW device write. Only the four allocators touch a bitmap
    /// block, and only through [`Self::bitmap_slot`], so this is the single
    /// source of truth for them; `flush_meta` writes the dirty ones. Bounded by
    /// `2 * block_group_count` entries, populated lazily.
    bitmap_cache: Vec<(u32, Vec<u8>, bool)>,
    /// Next-free-bit scan cursor per group for `allocate_block_inner`
    /// (design doc D-6). Sequential allocation used to rescan the bitmap from
    /// bit 0 on every call — O(N²) in blocks allocated. The cursor is only a
    /// hint (a miss wraps and rescans from 0), so it can never skip a free
    /// bit; frees pull it back so deleted-file space is reused immediately.
    block_hint: Vec<u32>,
    /// Same cursor for `allocate_inode` / `free_inode`.
    inode_hint: Vec<u32>,
}

/// Non-preemption/IRQ guard held for the lifetime of an [`Ext2State`] lock hold under
/// `smp-shared`; a zero-sized no-op otherwise.
///
/// Every ext2 lock hold does real block I/O (see [`Ext2Filesystem::read_block`]), so it
/// must never be descheduled mid-hold: the Big Kernel Lock is released on an EL1→EL0
/// return, and a stranded `state` guard means any other core that then spins for it does
/// so *while holding the BKL* — the holder can never be rescheduled to release it, and
/// every core piles into the BKL wait. Under `smp-shared` the same guard additionally
/// masks local IRQs, so a core inside an ext2 critical section without the BKL can't take
/// a nested IRQ whose `enter_kernel()` hard-spins for the BKL while this core holds the
/// inner lock (AB-BA — the SMP=4 wedge `no-bkl-network` closed the same way).
///
/// **IRQs are masked around the non-blocking `try_*` and the resulting hold only, never
/// across the acquisition backoff** — see [`Ext2Filesystem::read_state`].
#[cfg(feature = "bkl-smp")]
type StateHoldGuard = akuma_primitives::PreemptGuard;
#[cfg(not(feature = "bkl-smp"))]
type StateHoldGuard = NoStateHold;

/// The `StateHoldGuard` stand-in when `smp-shared` is off: a ZST that compiles to nothing.
///
/// Deliberately **not** `Copy`, and carrying an empty `Drop`, so that the explicit
/// `drop(hold)` before each backoff spin type-checks identically in both configurations —
/// without it, the same source line is a real release in one build and a lint
/// (`dropping_copy_types` / `drop_non_drop`) in the other.
#[cfg(not(feature = "bkl-smp"))]
struct NoStateHold;

#[cfg(not(feature = "bkl-smp"))]
impl Drop for NoStateHold {
    fn drop(&mut self) {}
}

/// Take a [`StateHoldGuard`] for one `try_*` attempt (and, on success, the hold).
#[inline]
fn state_hold_guard() -> StateHoldGuard {
    #[cfg(feature = "bkl-smp")]
    return akuma_primitives::PreemptGuard::new();
    #[cfg(not(feature = "bkl-smp"))]
    NoStateHold
}

/// RAII guard for read access to `Ext2State` (no ownership tracking needed — reads are
/// concurrent). Carries the [`StateHoldGuard`] so preemption/IRQ state is restored
/// exactly when the lock is released.
struct Ext2ReadGuard<'a> {
    // Declaration order IS drop order: release the lock first, THEN restore
    // preemption/IRQs — never the other way round, or the window this guard exists to
    // close would reopen for the instant between them.
    inner: akuma_locks_rw_cell::ReadGuard<'a, Ext2State>,
    #[allow(dead_code)]
    hold: StateHoldGuard,
}

impl core::ops::Deref for Ext2ReadGuard<'_> {
    type Target = Ext2State;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

/// RAII guard for write access to `Ext2State`.
///
/// The explicit owner-clearing `Drop` this used to carry is gone: the owner
/// cell belongs to the lock now, and `WriteTicket`'s own `Drop` clears it
/// before the writer bit falls — the same ordering, one layer down and
/// model-checked there.
struct Ext2WriteGuard<'a> {
    // See `Ext2ReadGuard` for why `inner` must precede `hold`.
    inner: akuma_locks_rw_cell::WriteGuard<'a, Ext2State>,
    #[allow(dead_code)]
    hold: StateHoldGuard,
}

impl core::ops::Deref for Ext2WriteGuard<'_> {
    type Target = Ext2State;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl core::ops::DerefMut for Ext2WriteGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

// ============================================================================
// Ext2 Filesystem Implementation
// ============================================================================

/// Ext2 filesystem implementation
pub struct Ext2Filesystem<B: BlockDevice> {
    dev: B,
    mode: MountMode,
    journal_writes: bool,
    /// Per-mount override of [`DEFERRED_FLUSH`]: 0 follows the global, 1 forces the per-op
    /// flush, 2 forces deferral. Host tests use it; a `static` would race their threads.
    defer_flush_local: core::sync::atomic::AtomicU8,
    write_epoch: AtomicU64,
    time_fn: fn() -> u64,
    /// Internal state behind the recoverable reader/writer lock. Reads proceed
    /// concurrently; a holder killed mid-hold is recovered by
    /// [`Self::abandon_tid`] rather than by this crate inferring liveness.
    /// `pub(crate)` for `mod tests`; not reachable outside the crate.
    pub(crate) state: Box<RecoverableCell<Ext2State>>,
    block_cache: Spinlock<BlockCache>,
    /// Inodes unlinked while a mapping still pinned them — see [`DeferredFrees`].
    deferred: DeferredFrees,
    /// This instance's [`Filesystem::identity`]: unique, non-zero, assigned at construction.
    id: u32,
    /// Directory-tree walks and block-cache accesses this instance has done, for
    /// [`Self::work_counters`].
    ///
    /// **Per-instance, and that is the point**: the crate's other counters
    /// (`CACHE_HITS`, `E2_READ_AT_EOF`) are global statics, so a test asserting
    /// on a delta across them races every other test `cargo test` runs in
    /// parallel. These belong to one mount and answer for one test's work only.
    #[cfg(test)]
    counters: WorkCounters,
}

/// Access requested at construction. A read-only mount never writes to its device.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MountMode {
    ReadOnly,
    ReadWrite,
}

/// A read-only device view with journal replay applied in memory.
#[cfg(feature = "ext3")]
pub struct RecoveryDevice<B> {
    dev: B,
    block_size: usize,
    blocks: BTreeMap<u32, Vec<u8>>,
}

#[cfg(feature = "ext3")]
impl<B: BlockDevice> BlockDevice for RecoveryDevice<B> {
    fn is_failed(&self) -> bool { self.dev.is_failed() }
    fn read_bytes(&self, offset: u64, buf: &mut [u8]) -> Result<(), ()> {
        self.dev.read_bytes(offset, buf)?;
        let end = offset.checked_add(buf.len() as u64).ok_or(())?;
        let bs = self.block_size as u64;
        if buf.is_empty() { return Ok(()); }
        let first = u32::try_from(offset / bs).map_err(|_| ())?;
        let last = u32::try_from((end - 1) / bs).map_err(|_| ())?;
        for (&block, data) in self.blocks.range(first..=last) {
            let start = u64::from(block) * bs;
            let stop = start + bs;
            let lo = offset.max(start);
            let hi = end.min(stop);
            if lo < hi {
                buf[(lo - offset) as usize..(hi - offset) as usize]
                    .copy_from_slice(&data[(lo - start) as usize..(hi - start) as usize]);
            }
        }
        Ok(())
    }
    fn write_bytes(&self, _: u64, _: &[u8]) -> Result<(), ()> { Err(()) }
}

/// Deterministic work counters for one filesystem instance — see
/// [`Ext2Filesystem::work_counters`]. Test-only: nothing outside `cargo test`
/// reads them, and the increments must not exist on the hot path in a shipped
/// kernel.
#[cfg(test)]
#[derive(Default)]
struct WorkCounters {
    /// Calls to `lookup_path_internal`, i.e. full directory-tree walks.
    path_walks: core::sync::atomic::AtomicU64,
    /// Calls to `with_block`, i.e. block-cache accesses (hit or miss).
    block_accesses: core::sync::atomic::AtomicU64,
}

/// The block cache type.
type BlockCache = ClockBlockCache;

/// Build the block cache for a new filesystem instance. `cap` is the
/// per-instance override from [`Ext2Filesystem::new_with_cache_cap`]; `None`
/// sizes from the crate-global cap as before.
pub(super) fn make_block_cache(block_size: usize, cap: Option<usize>) -> BlockCache {
    match cap {
        Some(bytes) => {
            let slots = core::cmp::max(64, bytes / block_size.max(1));
            ClockBlockCache::with_capacity_blocks(block_size, slots)
        }
        None => ClockBlockCache::new(block_size),
    }
}


impl<B: BlockDevice> Ext2Filesystem<B> {
    /// Create a new Ext2 filesystem backed by `dev`, with the block cache
    /// sized from the crate-global cap (`set_cache_cap_bytes`).
    ///
    /// `utc_time_us` returns the current UTC time in microseconds since epoch;
    /// pass `|| 0` if timestamps are not needed.
    pub fn new(dev: B, utc_time_us: fn() -> u64) -> Result<Self, FsError> {
        Self::new_with_cache_cap(dev, utc_time_us, None)
    }

    /// [`Self::new`] with an explicit block-cache cap in bytes, for the
    /// *second* and later ext2 instances a runtime `mount(2)` creates: the
    /// global cap is a budget for the root filesystem alone, and applying it
    /// per-instance again would double the committed heap (the cache never
    /// shrinks — see `src/fs.rs`). `None` means "use the global cap".
    pub fn new_with_cache_cap(
        dev: B,
        utc_time_us: fn() -> u64,
        cache_cap_bytes: Option<usize>,
    ) -> Result<Self, FsError> {
        Self::new_with_options(dev, utc_time_us, cache_cap_bytes, MountMode::ReadWrite)
    }

    /// Mount with an explicit access mode and optional block-cache cap.
    pub fn new_with_options(
        dev: B,
        utc_time_us: fn() -> u64,
        cache_cap_bytes: Option<usize>,
        mode: MountMode,
    ) -> Result<Self, FsError> {
        Self::new_internal(dev, utc_time_us, cache_cap_bytes, mode, false, false)
    }

    fn new_internal(
        dev: B,
        utc_time_us: fn() -> u64,
        cache_cap_bytes: Option<usize>,
        mode: MountMode,
        inspect_dirty_journal: bool,
        allow_validated_journal_writes: bool,
    ) -> Result<Self, FsError> {
        let mut sb_buf = [0u8; 1024];
        dev.read_bytes(SUPERBLOCK_OFFSET, &mut sb_buf).map_err(|_| FsError::IoError)?;

        let superblock = Superblock::parse(&sb_buf).ok_or(FsError::Corrupt)?;

        let magic = superblock.magic;
        let block_size_log = superblock.block_size_log;
        let version_major = superblock.version_major;
        let sb_inode_size = superblock.inode_size;
        let total_blocks = superblock.total_blocks;
        let _total_inodes = superblock.total_inodes;
        let blocks_per_group = superblock.blocks_per_group;
        let inodes_per_group = superblock.inodes_per_group;

        if magic != EXT2_MAGIC {
            return Err(FsError::NoFilesystem);
        }

        // Do not interpret newer ext-family layouts as legacy ext2. In
        // particular, HAS_JOURNAL is a compatible bit, but writing a
        // journaled filesystem without maintaining its journal is unsafe.
        // These masks describe the legacy layouts already used by our ext2
        // images, not a general ext3/ext4 compatibility claim.
        const COMPAT_SUPPORTED: u32 = 0x0008 | 0x0010 | 0x0020; // xattr, resize inode, dir index
        const INCOMPAT_SUPPORTED: u32 = 0x0002; // directory entry file type
        const RO_COMPAT_SUPPORTED: u32 = 0x0001 | 0x0002; // sparse super, large file
        let journal = superblock.feature_compat & 0x4 != 0;
        let compat_supported = COMPAT_SUPPORTED | if cfg!(feature = "ext3")
            && (mode == MountMode::ReadOnly || allow_validated_journal_writes) { 0x4 } else { 0 };
        let ext4_read = cfg!(feature = "ext4") && mode == MountMode::ReadOnly;
        let ext4_write = cfg!(feature = "ext4") && allow_validated_journal_writes && mode == MountMode::ReadWrite;
        let incompat_supported = INCOMPAT_SUPPORTED | if ext4_read { 0x40 | 0x80 | 0x200 } else if ext4_write { 0x40 } else { 0 }
            | if inspect_dirty_journal { 0x4 } else { 0 };
        let ro_compat_supported = RO_COMPAT_SUPPORTED | if ext4_read { 0x8 | 0x20 | 0x40 | 0x400 } else { 0 };
        if superblock.feature_compat & !compat_supported != 0
            || superblock.feature_incompat & !incompat_supported != 0
            || superblock.feature_ro_compat & !ro_compat_supported != 0
        {
            return Err(FsError::NotSupported);
        }
        if journal {
            // Journal replay and orphan recovery would write to the device.
            // Only accept clean, internal-journal volumes with neither pending.
            let journal_inode = le_u32(&sb_buf, 224).ok_or(FsError::Corrupt)?;
            let journal_device = le_u32(&sb_buf, 228).ok_or(FsError::Corrupt)?;
            let last_orphan = le_u32(&sb_buf, 232).ok_or(FsError::Corrupt)?;
            if superblock.fs_state != 1 || journal_inode == 0 || journal_device != 0 || last_orphan != 0 {
                return Err(FsError::NotSupported);
            }
        }
        #[cfg(feature = "ext4")]
        let checksum_seed = if superblock.feature_ro_compat & 0x400 != 0 {
            if sb_buf[373] != 1 { return Err(FsError::NotSupported); }
            if checksum::superblock(&sb_buf) != Some(true) { return Err(FsError::Corrupt); }
            Some(checksum::seed(&superblock.uuid))
        } else { None };

        // ── On-disk arithmetic validation (AKUMA_EXT2_CLEANUP.md §2.3) ──────
        //
        // Everything below feeds a division, a shift, or a heap allocation
        // length further down. A corrupt-but-magic-matching image used to be
        // able to panic at mount (÷0, shift overflow) or read past a heap
        // allocation (`read_inode` blitting 128 bytes out of an
        // `inode_size`-byte buffer). A filesystem driver must survive a
        // corrupted disk image, so reject it here instead.
        //
        // Max block size 64 KiB: `block_size_log` 0..=6 is the range Linux
        // accepts (mke2fs -b 1024..65536); anything above would wrap the
        // shift into a garbage block size.
        if block_size_log > 6 {
            return Err(FsError::Corrupt);
        }
        if blocks_per_group == 0 || inodes_per_group == 0 {
            // Both divide: block_group_count below, and inode-table indexing
            // (`inode_idx / inodes_per_group`) on every inode read.
            return Err(FsError::Corrupt);
        }
        if total_blocks < superblock.first_data_block {
            // `block_group_count` subtracts these; the underflow used to wrap
            // into a garbage group count on a corrupt image.
            return Err(FsError::Corrupt);
        }

        let block_size = 1024usize << block_size_log;
        let descriptor_size = if superblock.feature_incompat & 0x80 != 0 {
            // The current block device and allocator use 32-bit block IDs.
            // Accept the 64-bit layout only while its addresses fit that API.
            if le_u32(&sb_buf, 336).ok_or(FsError::Corrupt)? != 0 { return Err(FsError::NotSupported); }
            let size = le_u16(&sb_buf, 254).ok_or(FsError::Corrupt)? as usize;
            if size != 64 { return Err(FsError::NotSupported); }
            size
        } else {
            size_of::<BlockGroupDescriptor>()
        };
        let inode_size = if version_major >= 1 {
            sb_inode_size
        } else {
            // Revision 0 has no inode_size field; the entry is 128 bytes.
            128
        };
        // A whole `Inode` is read out of each `inode_size`-byte table entry —
        // anything smaller is the heap over-read §2.3 documents.
        if (inode_size as usize) < Inode::SIZE {
            return Err(FsError::Corrupt);
        }
        let first_data_block = superblock.first_data_block;
        let block_group_count = (total_blocks - first_data_block).div_ceil(blocks_per_group);

        let state = Ext2State {
            superblock,
            block_size,
            inodes_per_group,
            inode_size,
            block_group_count,
            descriptor_size,
            #[cfg(feature = "ext4")]
            checksum_seed,
            blocks_per_group,
            first_data_block,
            bgd_cache: vec![None; block_group_count as usize],
            bgd_dirty: vec![false; block_group_count as usize],
            sb_dirty: false,
            bitmap_cache: Vec::new(),
            block_hint: vec![0; block_group_count as usize],
            inode_hint: vec![0; block_group_count as usize],
        };

        let fs = Self {
            dev,
            mode,
            journal_writes: allow_validated_journal_writes,
            defer_flush_local: core::sync::atomic::AtomicU8::new(0),
            write_epoch: AtomicU64::new(0),
            time_fn: utc_time_us,
            state: Box::new(RecoverableCell::new(state)),
            block_cache: Spinlock::new(make_block_cache(block_size, cache_cap_bytes)),
            deferred: DeferredFrees::new(),
            id: akuma_primitives::text_busy::next_fs_identity(),
            #[cfg(test)]
            counters: WorkCounters::default(),
        };
        #[cfg(feature = "ext3")]
        if journal && !inspect_dirty_journal { fs.validate_clean_journal(le_u32(&sb_buf, 224).ok_or(FsError::Corrupt)?)?; }
        Ok(fs)
    }

    #[cfg(feature = "ext3")]
    fn validate_clean_journal(&self, inode_num: u32) -> Result<(), FsError> {
        let state = self.read_state();
        let inode = self.read_inode(&state, inode_num)?;
        if inode.type_perms & 0xf000 != S_IFREG { return Err(FsError::Corrupt); }
        let block = self.get_block_num(&state, &inode, 0)?.ok_or(FsError::Corrupt)?;
        let data = self.read_block(&state, block)?;
        journal::validate_clean(&data, state.block_size, inode.file_size() / state.block_size as u64, &state.superblock.uuid)
    }

    /// Recover a classic ext3 journal into a read-only in-memory overlay.
    /// The original device is never written. Only the bounded journal format
    /// accepted by [`journal::plan_replay`] is supported; orphan recovery,
    /// checksummed journals and ext4 features remain unsupported here.
    #[cfg(feature = "ext3")]
    pub fn recover_read_only(
        dev: B,
        utc_time_us: fn() -> u64,
        cache_cap_bytes: Option<usize>,
    ) -> Result<Ext2Filesystem<RecoveryDevice<B>>, FsError> {
        let mut sb = [0u8; 1024];
        dev.read_bytes(SUPERBLOCK_OFFSET, &mut sb).map_err(|_| FsError::IoError)?;
        let compat = le_u32(&sb, 92).ok_or(FsError::Corrupt)?;
        let incompat = le_u32(&sb, 96).ok_or(FsError::Corrupt)?;
        let ro = le_u32(&sb, 100).ok_or(FsError::Corrupt)?;
        // Limit recovery to classic ext3, with no orphan processing or
        // checksum-dependent ext4 metadata, until those paths are supported.
        if compat & 4 == 0 || incompat & 4 == 0 || incompat & !(4 | INCOMPAT_FILETYPE) != 0
            || ro & !(1 | 2) != 0 || le_u32(&sb, 232) != Some(0) {
            return Err(FsError::NotSupported);
        }
        let journal_inode = le_u32(&sb, 224).ok_or(FsError::Corrupt)?;
        let fs = Self::new_internal(dev, utc_time_us, cache_cap_bytes, MountMode::ReadOnly, true, false)?;
        let (mut blocks, journal_super, block_size) = {
            let state = fs.read_state();
            let inode = fs.read_inode(&state, journal_inode)?;
            if inode.type_perms & 0xf000 != S_IFREG { return Err(FsError::Corrupt); }
            let first = fs.get_block_num(&state, &inode, 0)?.ok_or(FsError::Corrupt)?;
            let superblock = fs.read_block(&state, first)?;
            if superblock.get(28..32) == Some(&[0, 0, 0, 0]) {
                return Err(FsError::NotSupported);
            }
            let max = u32::from_be_bytes(superblock.get(16..20).ok_or(FsError::Corrupt)?.try_into().map_err(|_| FsError::Corrupt)?);
            if u64::from(max) * state.block_size as u64 > 64 * 1024 * 1024
                || u64::from(max) > inode.file_size() / state.block_size as u64 {
                return Err(FsError::NotSupported);
            }
            let mut mapping = Vec::with_capacity(max as usize);
            let mut journal_phys = BTreeSet::new();
            for logical in 0..max {
                let physical = fs.get_block_num(&state, &inode, logical)?.ok_or(FsError::Corrupt)?;
                if physical >= state.superblock.total_blocks || !journal_phys.insert(physical) { return Err(FsError::Corrupt); }
                mapping.push(physical);
            }
            let plan = journal::plan_replay(&superblock, state.block_size, inode.file_size() / state.block_size as u64,
                state.superblock.total_blocks, &state.superblock.uuid, |index| {
                    fs.read_block(&state, *mapping.get(index as usize).ok_or(FsError::Corrupt)?)
                })?;
            if plan.iter().any(|entry| journal_phys.contains(&entry.home)) { return Err(FsError::Corrupt); }
            (plan.into_iter().map(|entry| (entry.home, entry.data)).collect::<BTreeMap<_, _>>(), first, state.block_size)
        };
        let dev = fs.dev;
        let sb_block = (SUPERBLOCK_OFFSET / block_size as u64) as u32;
        let sb_offset = (SUPERBLOCK_OFFSET % block_size as u64) as usize;
        let mut super_block = match blocks.remove(&sb_block) {
            Some(data) => data,
            None => {
                let mut data = vec![0; block_size];
                dev.read_bytes(u64::from(sb_block) * block_size as u64, &mut data).map_err(|_| FsError::IoError)?;
                data
            }
        };
        let recovered_sb = super_block.get_mut(sb_offset..sb_offset + 1024).ok_or(FsError::Corrupt)?;
        if le_u32(recovered_sb, 232) != Some(0) || le_u16(recovered_sb, 58) != Some(1) {
            return Err(FsError::NotSupported);
        }
        let recovered_flags = le_u32(recovered_sb, 96).ok_or(FsError::Corrupt)?;
        put_u32(recovered_sb, 96, recovered_flags & !4);
        blocks.insert(sb_block, super_block);
        let mut journal_header = vec![0; block_size];
        dev.read_bytes(u64::from(journal_super) * block_size as u64, &mut journal_header).map_err(|_| FsError::IoError)?;
        journal_header[28..32].fill(0);
        blocks.insert(journal_super, journal_header);
        Ext2Filesystem::new_with_options(RecoveryDevice { dev, block_size, blocks }, utc_time_us, cache_cap_bytes, MountMode::ReadOnly)
    }

    fn current_time(&self) -> u32 {
        ((self.time_fn)() / 1_000_000) as u32
    }

    fn require_writable(&self) -> Result<(), FsError> {
        if self.mode == MountMode::ReadOnly { Err(FsError::ReadOnly) } else { Ok(()) }
    }

    fn ensure_device_healthy(&self) -> Result<(), FsError> {
        if self.dev.is_failed() { Err(FsError::IoError) } else { Ok(()) }
    }

    /// Try to acquire a read lock with a retry limit (used by unit tests only).
    /// Returns None if it cannot be acquired within `max_retries` attempts.
    #[cfg(test)]
    pub fn try_lock_state(&self, max_retries: u32) -> Option<impl core::ops::Deref<Target = Ext2State> + '_> {
        for _ in 0..max_retries {
            let hold = state_hold_guard();
            if let Some(inner) = self.state.try_read() {
                return Some(Ext2ReadGuard { inner, hold });
            }
            drop(hold);
            for _ in 0..100 {
                core::hint::spin_loop();
            }
        }
        None
    }

    /// Acquire a read lock, blocking until available. Reads are concurrent.
    ///
    /// The [`StateHoldGuard`] is taken *per attempt*, immediately before the
    /// non-blocking try, and either kept (success — it now covers the hold) or
    /// dropped before the backoff spin. It deliberately does **not** wrap the whole
    /// wait: under `smp-shared` that guard masks local IRQs, and this wait is
    /// unbounded, so masking across it would starve this core's timer for the whole
    /// contended window — and if the current holder were a thread on this core,
    /// nothing could ever run to release it. Masking only the try + hold gives the
    /// property we actually need (no nested exception *while holding* the lock)
    /// with a bounded masked window.
    ///
    /// That discipline is why this calls `read_holding` rather than a plain
    /// `read()`: the loop lives in `akuma-locks-rw`, which takes the guard on the
    /// caller's behalf at exactly those two points. Before 2026-08-31 this
    /// function *was* the loop, in one of three drifting copies, each carrying its
    /// own 10 000-spin orphan-recovery branch that asked the scheduler whether the
    /// recorded owner tid was dead and then `force_unlock_write()`-ed on the
    /// answer. All of that is gone — `AKUMA_EXT2_CLEANUP.md` §4.2a for why the
    /// question was unanswerable (a recycled tid made it read a *new* occupant's
    /// liveness), §4.3a for what replaced it.
    #[allow(dead_code)]
    fn read_state(&self) -> Ext2ReadGuard<'_> {
        let (inner, hold) = self.state.read_holding(state_hold_guard);
        Ext2ReadGuard { inner, hold }
    }

    /// Acquire a write lock, blocking until available. Same per-attempt
    /// [`StateHoldGuard`] discipline as [`Self::read_state`] — see there.
    ///
    /// Every write hold first finishes the deferred frees whose last pin has
    /// gone since the previous drain (see [`DeferredFrees::drained_at`]); a
    /// drain that freed something flushes the free counts it staged.
    fn write_state(&self) -> Ext2WriteGuard<'_> {
        let (inner, hold) = self.state.write_holding(state_hold_guard);
        let mut guard = Ext2WriteGuard { inner, hold };
        if self.journal_writes { self.write_epoch.fetch_add(1, Ordering::Relaxed); }
        let epoch = akuma_primitives::inode_pin::unpin_epoch();
        if self.mode == MountMode::ReadWrite && self.deferred.drained_at.load(Ordering::Acquire) != epoch {
            // Recorded before the drain: a pin that goes during it moves the
            // epoch again, and the next hold drains again.
            self.deferred.drained_at.store(epoch, Ordering::Release);
            if self.drain_deferred_frees(&mut guard) > 0 {
                let _ = self.flush_meta(&mut guard);
            }
        }
        guard
    }

    /// Recover everything the dead thread `tid` held on this mount.
    ///
    /// The runtime calls this at the TERMINATED→FREE transition, where `tid` is
    /// known dead and its slot cannot yet be reissued. It performs the same
    /// CAS-guarded release a live holder's guard performs, so a sweep that
    /// races a legitimate release, or runs twice, is a no-op — and a lock a
    /// *live* thread holds is never touched. Returns whether anything was
    /// recovered.
    ///
    /// This replaces the three `unsafe { force_unlock_write() }` sites, whose
    /// contract ("no guard for this lock exists") was a whole-program property
    /// no crate could check.
    pub fn abandon_tid(&self, tid: usize) -> bool {
        self.state.abandon_tid(tid)
    }

    // ========================================================================
    // Block I/O
    // ========================================================================

    /// Run `f` over block `block_num`'s bytes **without copying them out**
    /// (design doc D-4). On a cache hit `f` sees the cached slot directly; only
    /// on a miss is a buffer allocated, and then only because the device read
    /// needs somewhere to land.
    ///
    /// Every read path that just copies bytes somewhere — `read_range`,
    /// `get_block_num`'s indirect walks, `read_inode_data`, `read_at_by_inode`
    /// — goes through this. Before D-4 each of those paid a `Vec` allocation
    /// plus a full block memcpy *per hit*, which is pure overhead once
    /// write-back means hits are the common case.
    ///
    /// **`f` must not re-enter the filesystem.** On the hit path it runs with
    /// the `block_cache` lock held, so anything that touches the cache
    /// (`read_block`, `write_block`, `free_block`, `invalidate_block`, or any
    /// `Filesystem` method) deadlocks on the same spinlock. Keep `f` to pure
    /// inspection/copying of the bytes. This is why the `truncate_inode` /
    /// `free_inode_blocks` indirect walks still take the owned
    /// [`Self::read_block`]: they call `free_block` inside the loop.
    ///
    /// Lock-hold time is unchanged from the old code, which also memcpy'd
    /// (`to_vec`) with the lock held — this just drops the allocation.
    fn with_block<R>(
        &self,
        state: &Ext2State,
        block_num: u32,
        f: impl FnOnce(&[u8]) -> R,
    ) -> Result<R, FsError> {
        #[cfg(test)]
        self.counters.block_accesses.fetch_add(1, Ordering::Relaxed);
        {
            {
                let cache = self.block_cache.lock();
                if let Some(data) = cache.get(block_num) {
                    CACHE_HITS.fetch_add(1, Ordering::Relaxed);
                    // The E2C coherence oracle needs a snapshot to compare
                    // against the device, and `verify_cached_block` re-locks
                    // the cache — so when it is armed (off by default) fall
                    // back to the old copy-then-verify shape rather than
                    // deadlocking. Zero-copy is the default path.
                    if E2_VERIFY_HITS.load(Ordering::Relaxed) {
                        let snapshot = data.to_vec();
                        drop(cache);
                        self.verify_cached_block(state, block_num, &snapshot);
                        return Ok(f(&snapshot));
                    }
                    return Ok(f(data));
                }
            }
            CACHE_MISSES.fetch_add(1, Ordering::Relaxed);

            let mut buf = vec![0u8; state.block_size];
            let offset = block_num as u64 * state.block_size as u64;
            self.dev.read_bytes(offset, &mut buf).map_err(|_| FsError::IoError)?;
            {
                let mut cache = self.block_cache.lock();
                let mut flush = self.dev_flush(state);
                cache.insert(block_num, &buf, &mut flush)?;
            }
            Ok(f(&buf))
        }
    }

    /// [`Self::with_block`] materialised into an owned `Vec`. For the callers
    /// that genuinely need ownership — they mutate the block and write it back,
    /// or park it in `bitmap_cache` — or that must call back into the fs while
    /// holding the contents. Read-only callers should use `with_block`.
    fn read_block(&self, state: &Ext2State, block_num: u32) -> Result<Vec<u8>, FsError> {
        self.with_block(state, block_num, <[u8]>::to_vec)
    }

    /// The device-write closure cache flushes use — borrows `self.dev`, which
    /// is field-disjoint from `self.block_cache`, so it coexists with a held
    /// cache-lock guard.
    fn dev_flush<'s>(&'s self, state: &'s Ext2State) -> impl FnMut(u32, &[u8]) -> Result<(), FsError> + 's {
        let bs = state.block_size as u64;
        move |bn: u32, bytes: &[u8]| {
            self.dev.write_bytes(bn as u64 * bs, bytes).map_err(|_| FsError::IoError)
        }
    }

    /// Diagnostic (2026-08-15 zero-page hunt): re-read a block straight from the
    /// device and compare against what the cache served. A mismatch means the
    /// cache is holding bytes the disk no longer has — stale-instrument class
    /// (see `docs/archive/SELFHOST_ZERO_PAGE_HUNT.md` §13): every earlier
    /// exoneration verified a *different* layer than the one serving these reads.
    /// Bypasses the cache entirely (`self.dev.read_bytes`), so it cannot be
    /// fooled by the entry it is checking. Rate-limited to the first 32 prints;
    /// the counter keeps counting.
    fn verify_cached_block(&self, state: &Ext2State, block_num: u32, cached: &[u8]) {
        if !E2_VERIFY_HITS.load(Ordering::Relaxed) {
            return;
        }
        // Write-back: a dirty resident block is legitimately ahead of the
        // disk — that is the cache's job now, not staleness.
        if self.block_cache.lock().is_dirty(block_num) {
            return;
        }
        let bs = state.block_size;
        let mut disk = alloc::vec![0u8; bs];
        let off = block_num as u64 * bs as u64;
        if self.dev.read_bytes(off, &mut disk).is_err() {
            return;
        }
        if disk != cached {
            let prev = E2_CACHE_VERIFY_MISMATCH.fetch_add(1, Ordering::Relaxed);
            if prev < 32 {
                let at = disk.iter().zip(cached.iter()).position(|(a, b)| a != b).unwrap_or(0);
                akuma_primitives::safe_print!(224,
                    "[E2C-BAD] block={:#x} first_diff={:#x} cached={:#x} disk={:#x} cached_zero={}\n",
                    block_num, at, cached[at], disk[at], u8::from(cached.iter().all(|b| *b == 0)));
            }
        }
    }

    /// Write a block: mark it dirty in the cache (device write deferred to
    /// `flush_meta`/`sync`/eviction — write-back).
    /// `pub(crate)` for `mod tests`, which corrupts a directory block on purpose.
    pub(crate) fn write_block(&self, state: &Ext2State, block_num: u32, data: &[u8]) -> Result<(), FsError> {
        if data.len() != state.block_size {
            return Err(FsError::Internal);
        }
        {
            let mut cache = self.block_cache.lock();
            let mut flush = self.dev_flush(state);
            cache.write(block_num, data, &mut flush)
        }
    }

    /// Drop any cached copy of `block_num` **without** flushing it — the
    /// invalidate-on-free rule (design doc D-3): a freed block's stale bytes
    /// must never be written back over a block the allocator may hand out again.
    fn invalidate_block(&self, block_num: u32) {
        self.block_cache.lock().remove(block_num);
    }

    fn write_superblock(&self, state: &Ext2State) -> Result<(), FsError> {
        let mut buf = [0u8; size_of::<Superblock>()];
        state.superblock.serialize(&mut buf);
        self.dev.write_bytes(SUPERBLOCK_OFFSET, &buf).map_err(|_| FsError::IoError)?;
        Ok(())
    }

    fn bgd_offset(state: &Ext2State, group: u32) -> u64 {
        let bgd_table_block = state.first_data_block + 1;
        bgd_table_block as u64 * state.block_size as u64
            + group as u64 * state.descriptor_size as u64
    }

    /// Read a sub-block byte range through the block cache (the cached copy
    /// is authoritative under write-back). Caller guarantees the range lies within a single block —
    /// true for inode-table and BGD-table entries (entry size divides the
    /// block size and the tables start block-aligned, so neither ever
    /// straddles a block boundary).
    fn read_range(&self, state: &Ext2State, offset: u64, buf: &mut [u8]) -> Result<(), FsError> {
        {
            let bs = state.block_size as u64;
            let block_num = (offset / bs) as u32;
            let off = (offset % bs) as usize;
            let len = buf.len();
            self.with_block(state, block_num, |block| {
                buf.copy_from_slice(&block[off..off + len]);
            })
        }
    }

    /// Write a sub-block byte range: patch the cached block in place when
    /// resident (no read-back, no allocation — design doc D-5); otherwise
    /// fill-then-patch through the cache. Same single-block invariant as [`Self::read_range`].
    fn write_range(&self, state: &Ext2State, offset: u64, data: &[u8]) -> Result<(), FsError> {
        {
            let bs = state.block_size as u64;
            let block_num = (offset / bs) as u32;
            let off = (offset % bs) as usize;
            if self.block_cache.lock().patch(block_num, off, data) {
                return Ok(());
            }
            let mut block = self.read_block(state, block_num)?;
            block[off..off + data.len()].copy_from_slice(data);
            self.write_block(state, block_num, &block)?;
            Ok(())
        }
    }

    fn read_bgd(&self, state: &Ext2State, group: u32) -> Result<BlockGroupDescriptor, FsError> {
        if group >= state.block_group_count { return Err(FsError::Corrupt); }
        let offset = Self::bgd_offset(state, group);
        let mut buf = [0u8; size_of::<BlockGroupDescriptor>()];
        self.read_range(state, offset, &mut buf)?;
        #[cfg(feature = "ext4")]
        if let Some(seed) = state.checksum_seed {
            let mut full = vec![0u8; state.descriptor_size];
            self.read_range(state, offset, &mut full)?;
            if checksum::group(seed, group, &full) != Some(true) { return Err(FsError::Corrupt); }
        }
        if state.descriptor_size == 64 {
            let mut high = [0u8; 12];
            self.read_range(state, offset + 32, &mut high)?;
            if high.iter().any(|&b| b != 0) { return Err(FsError::NotSupported); }
        }
        BlockGroupDescriptor::parse(&buf).ok_or(FsError::Corrupt)
    }

    fn write_bgd(&self, state: &Ext2State, group: u32, bgd: &BlockGroupDescriptor) -> Result<(), FsError> {
        let offset = Self::bgd_offset(state, group);
        let mut buf = [0u8; size_of::<BlockGroupDescriptor>()];
        bgd.serialize(&mut buf);
        self.write_range(state, offset, &buf)
    }

    // ========================================================================
    // Deferred metadata writeback
    // ========================================================================
    //
    // `read_bgd_staged` / `stage_bgd` / `stage_sb` are used *only* by the four
    // allocator functions (`allocate_block`, `free_block`, `allocate_inode`,
    // `free_inode`), which all hold `&mut Ext2State`. They keep the
    // authoritative BGD + superblock free counts in memory and defer the disk
    // write to `flush_meta`, called at the end of every mutating `Filesystem`
    // method and on `sync()`. Read-only callers keep using `read_bgd` and only
    // ever read `bgd.inode_table`, which no allocation changes — so a BGD that
    // is dirty-in-memory but stale-on-disk is invisible to them.

    /// BGD for `group`, from the in-memory cache if present, else read from disk
    /// and cached.
    fn read_bgd_staged(&self, state: &mut Ext2State, group: u32) -> Result<BlockGroupDescriptor, FsError> {
        let g = group as usize;
        if g >= state.bgd_cache.len() {
            return Err(FsError::Internal);
        }
        if let Some(bgd) = state.bgd_cache[g] {
            return Ok(bgd);
        }
        let bgd = self.read_bgd(state, group)?;
        state.bgd_cache[g] = Some(bgd);
        Ok(bgd)
    }

    /// Record an updated BGD in memory and mark it for the next `flush_meta`.
    fn stage_bgd(&self, state: &mut Ext2State, group: u32, bgd: &BlockGroupDescriptor) {
        let g = group as usize;
        if g < state.bgd_cache.len() {
            state.bgd_cache[g] = Some(*bgd);
            state.bgd_dirty[g] = true;
        }
    }

    /// Mark the (already updated in memory) superblock for the next `flush_meta`.
    fn stage_sb(state: &mut Ext2State) {
        state.sb_dirty = true;
    }

    /// A regular file reached `size`: past 2 GiB, `i_size_high` is part of its
    /// size, which a filesystem without `RO_COMPAT_LARGE_FILE` says nothing
    /// reads. Set the bit (as Linux's ext2 does) so `e2fsck` and a mount
    /// elsewhere read the size whole. Revision 0 has no feature words.
    fn note_large_file(state: &mut Ext2State, size: u64) {
        const RO_COMPAT_LARGE_FILE: u32 = 0x2;
        if size > 0x7FFF_FFFF
            && state.superblock.version_major >= 1
            && state.superblock.feature_ro_compat & RO_COMPAT_LARGE_FILE == 0
        {
            state.superblock.feature_ro_compat |= RO_COMPAT_LARGE_FILE;
            Self::stage_sb(state);
        }
    }

    /// Index of bitmap block `block_num` in `state.bitmap_cache`, loading it from
    /// disk on first touch. The allocators mutate `bitmap_cache[idx].1` in place
    /// and set `.2 = true`; `flush_meta` writes it back.
    fn bitmap_slot(&self, state: &mut Ext2State, block_num: u32) -> Result<usize, FsError> {
        if let Some(i) = state.bitmap_cache.iter().position(|(b, _, _)| *b == block_num) {
            return Ok(i);
        }
        let data = self.read_block(state, block_num)?;
        state.bitmap_cache.push((block_num, data, false));
        Ok(state.bitmap_cache.len() - 1)
    }

    /// Is `bn` an *allocation-metadata* block (a bitmap block, a BGD-table
    /// block, or the superblock's block)? Used by `flush_meta` to order
    /// write-back: file data + inode-table blocks reach the disk first, so a
    /// crash never leaves a bitmap/BGD claiming space whose data never landed
    /// (journal-less ordering, design doc D-2). The superblock's block is
    /// included defensively although nothing ever caches it (it is reserved,
    /// so no read/insert path names it).
    fn is_alloc_meta(state: &Ext2State, bn: u32) -> bool {
        if state.bitmap_cache.iter().any(|(b, _, _)| *b == bn) {
            return true;
        }
        let bgd_first = state.first_data_block + 1;
        let bgd_span = (state.block_group_count as usize * size_of::<BlockGroupDescriptor>()
            + state.block_size
            - 1)
            / state.block_size;
        if bn >= bgd_first && ((bn - bgd_first) as usize) < bgd_span {
            return true;
        }
        let sb_block = (SUPERBLOCK_OFFSET / state.block_size.max(1) as u64) as u32;
        bn == sb_block
    }

    /// Push every dirty cache block passing `keep` out to the device.
    fn flush_dirty_blocks(
        &self,
        state: &Ext2State,
        keep: &dyn Fn(u32) -> bool,
    ) -> Result<(), FsError> {
        let mut cache = self.block_cache.lock();
        let mut flush = self.dev_flush(state);
        cache.flush_dirty(keep, &mut flush)
    }

    /// Write every bitmap block, BGD, and the superblock that the allocators
    /// marked dirty, plus every dirty data/inode block in the cache. Cheap when
    /// nothing is dirty (a read, or a pure-rename op).
    ///
    /// Ordering (design doc D-2): dirty **data + inode-table + indirect**
    /// blocks are flushed to the device *first*, then bitmaps/BGDs/superblock
    /// are written and flushed. An unclean crash can then leak an allocated
    /// block (recoverable by e2fsck) but never publishes a bitmap claiming
    /// blocks whose contents never landed.
    fn flush_meta(&self, state: &mut Ext2State) -> Result<(), FsError> {
        // Phase 1 — everything dirty except allocation metadata.
        self.flush_dirty_blocks(state, &|bn| !Self::is_alloc_meta(state, bn))?;

        // Phase 2 — allocation metadata, staged by the allocators. Bitmap
        // blocks: move the cache out so `write_block(state, …)` can borrow
        // `state` while we iterate; put it back (with dirty flags cleared).
        if state.bitmap_cache.iter().any(|(_, _, d)| *d) {
            let mut bmaps = core::mem::take(&mut state.bitmap_cache);
            let mut err = Ok(());
            for (bn, data, dirty) in &mut bmaps {
                if *dirty {
                    if let e @ Err(_) = self.write_block(state, *bn, data) {
                        err = e;
                        break;
                    }
                    *dirty = false;
                }
            }
            state.bitmap_cache = bmaps;
            err?;
        }
        for group in 0..state.block_group_count {
            if !state.bgd_dirty[group as usize] {
                continue;
            }
            let bgd = state.bgd_cache[group as usize]
                .expect("bgd_dirty implies bgd_cache is populated");
            self.write_bgd(state, group, &bgd)?;
            state.bgd_dirty[group as usize] = false;
        }
        if state.sb_dirty {
            self.write_superblock(state)?;
            state.sb_dirty = false;
        }

        // Phase 3 — the metadata writes above went through the cache; push
        // them (and anything else left dirty) to the device.
        self.flush_dirty_blocks(state, &|_| true)?;

        Ok(())
    }

    /// `pub(crate)` for `mod tests`, which reads a record back the way `e2fsck`
    /// does — see [`Ext2Filesystem::remove_dir`]. Not reachable outside the crate.
    pub(crate) fn read_inode(&self, state: &Ext2State, inode_num: u32) -> Result<Inode, FsError> {
        if inode_num == 0 {
            return Err(FsError::NotFound);
        }
        let inode_idx = inode_num - 1;
        let group = inode_idx / state.inodes_per_group;
        let index_in_group = inode_idx % state.inodes_per_group;

        let bgd = self.read_bgd(state, group)?;
        let inode_table = bgd.inode_table;

        let inode_offset = inode_table as u64 * state.block_size as u64
            + index_in_group as u64 * state.inode_size as u64;

        let mut buf = vec![0u8; state.inode_size as usize];
        self.read_range(state, inode_offset, &mut buf)?;

        #[cfg(feature = "ext4")]
        if let Some(seed) = state.checksum_seed {
            if checksum::inode(seed, inode_num, &buf) != Some(true) { return Err(FsError::Corrupt); }
        }

        let mut inode = Inode::parse(&buf).ok_or(FsError::Corrupt)?;
        inode.number = inode_num;
        if self.journal_writes {
            // The existing ext2 mutators do not maintain indexed directory
            // trees, xattr ownership, compression, or immutable/append flags.
            // Refuse such inodes until those semantics are implemented.
            let unsupported_flags = 0x4 | 0x10 | 0x20 | 0x800 | 0x1000 | 0x1000_0000;
            if inode.flags & unsupported_flags != 0 || inode.file_acl != 0 { return Err(FsError::NotSupported); }
            if inode.flags & 0x80000 != 0 && state.superblock.feature_incompat & 0x40 == 0 { return Err(FsError::Corrupt); }
            if buf.len() >= 132 {
                let extra = le_u16(&buf, 128).ok_or(FsError::Corrupt)? as usize;
                let at = 128usize.checked_add(extra).ok_or(FsError::Corrupt)?;
                if at > buf.len() || extra % 4 != 0 { return Err(FsError::Corrupt); }
                if at <= buf.len().saturating_sub(4) && le_u32(&buf, at) == Some(0xea02_0000) {
                    return Err(FsError::NotSupported);
                }
            }
        }
        Ok(inode)
    }

    fn write_inode(&self, state: &Ext2State, inode_num: u32, inode: &Inode) -> Result<(), FsError> {
        if inode_num == 0 {
            return Err(FsError::NotFound);
        }
        let inode_idx = inode_num - 1;
        let group = inode_idx / state.inodes_per_group;
        let index_in_group = inode_idx % state.inodes_per_group;

        let bgd = self.read_bgd(state, group)?;
        let inode_table = bgd.inode_table;

        let inode_offset = inode_table as u64 * state.block_size as u64
            + index_in_group as u64 * state.inode_size as u64;

        let mut buf = [0u8; Inode::SIZE];
        inode.serialize(&mut buf);
        self.write_range(state, inode_offset, &buf)
    }

    // ========================================================================
    // Bitmap Operations
    // ========================================================================

    fn get_bit(bitmap: &[u8], bit: u32) -> bool {
        let byte = bit / 8;
        let bit_offset = bit % 8;
        if (byte as usize) < bitmap.len() {
            (bitmap[byte as usize] & (1 << bit_offset)) != 0
        } else {
            true // Out of range = allocated
        }
    }

    fn set_bit(bitmap: &mut [u8], bit: u32, value: bool) {
        let byte = bit / 8;
        let bit_offset = bit % 8;
        if (byte as usize) < bitmap.len() {
            if value {
                bitmap[byte as usize] |= 1 << bit_offset;
            } else {
                bitmap[byte as usize] &= !(1 << bit_offset);
            }
        }
    }

    // ========================================================================
    // Block Allocation
    // ========================================================================

    /// Allocate one block and zero it on disk. Callers that immediately overwrite
    /// the whole block use [`Self::allocate_block_inner`] with `zero_new = false`.
    fn allocate_block(&self, state: &mut Ext2State) -> Result<u32, FsError> {
        self.allocate_block_inner(state, true)
    }

    /// `zero_new = false` skips the post-allocation zero-fill write — one full
    /// block write per allocation that is pure waste when the caller is about to
    /// write the entire block anyway (`write_inode_data`, the full-block arm of
    /// `write_at`). Never pass `false` for a metadata block (indirect pointer
    /// block, new directory block) or a partially-written data block.
    fn allocate_block_inner(&self, state: &mut Ext2State, zero_new: bool) -> Result<u32, FsError> {
        let unalloc = state.superblock.unallocated_blocks;
        if unalloc == 0 {
            return Err(FsError::NoSpace);
        }

        for group in 0..state.block_group_count {
            let mut bgd = self.read_bgd_staged(state, group)?;
            let free_count = bgd.free_blocks_count;
            if free_count == 0 {
                continue;
            }

            let bi = self.bitmap_slot(state, bgd.block_bitmap)?;

            // Find first free bit, resuming from the group's cursor and
            // wrapping once (D-6). The group has `free_count > 0`, so a free
            // bit exists and one of the two ranges finds it.
            let start = state.block_hint[group as usize];
            let scan = (start..state.blocks_per_group).chain(0..start);
            for bit in scan {
                if !Self::get_bit(&state.bitmap_cache[bi].1, bit) {
                    // Found free block — set the bit in memory, defer the write.
                    Self::set_bit(&mut state.bitmap_cache[bi].1, bit, true);
                    state.bitmap_cache[bi].2 = true;
                    state.block_hint[group as usize] = bit + 1;

                    // Update BGD + superblock in memory; flushed by flush_meta.
                    bgd.free_blocks_count = free_count - 1;
                    self.stage_bgd(state, group, &bgd);
                    state.superblock.unallocated_blocks = unalloc - 1;
                    Self::stage_sb(state);

                    let block_num = state.first_data_block + group * state.blocks_per_group + bit;

                    if zero_new {
                        let zeros = vec![0u8; state.block_size];
                        self.write_block(state, block_num, &zeros)?;
                    }

                    return Ok(block_num);
                }
            }
        }

        Err(FsError::NoSpace)
    }

    fn free_block(&self, state: &mut Ext2State, block_num: u32) -> Result<(), FsError> {
        if block_num == 0 {
            return Ok(());
        }

        // Block numbering starts at first_data_block (1 for 1024-byte blocks)
        let adjusted = block_num - state.first_data_block;
        let group = adjusted / state.blocks_per_group;
        let bit = adjusted % state.blocks_per_group;

        let mut bgd = self.read_bgd_staged(state, group)?;
        let bi = self.bitmap_slot(state, bgd.block_bitmap)?;
        if !Self::get_bit(&state.bitmap_cache[bi].1, bit) {
            // Already free: a second free of the same block. Proceeding would
            // inflate the group/superblock free counts and, worse, pull the scan
            // hint onto a block that is about to be (or already is) someone
            // else's. Report and refuse — the signature the 2026-10-05
            // cross-file corruption hunt is looking for
            // (`docs/archive/AKUMA_AMD64_EXT2_CROSS_FILE_CORRUPTION.md` §12).
            let prev = E2_DOUBLE_FREE.fetch_add(1, Ordering::Relaxed);
            if prev < 32 {
                akuma_primitives::safe_print!(160,
                    "[E2-DFREE] block={} group={} bit={} already free — free ignored\n",
                    block_num, group, bit);
            }
            return Ok(());
        }
        Self::set_bit(&mut state.bitmap_cache[bi].1, bit, false);
        state.bitmap_cache[bi].2 = true;

        // Pull the scan cursor back so the freed block is the next candidate
        // (immediate reuse of deleted-file space).
        let hint = &mut state.block_hint[group as usize];
        if bit < *hint {
            *hint = bit;
        }

        // Invalidate-on-free (design doc D-3): drop any cached copy of the
        // freed block *without* flushing it. Flushing would push stale bytes
        // onto a block the allocator may hand out again before the flush
        // lands; dropping them is always safe (disk keeps the old contents
        // until reallocation, which always rewrites).
        self.invalidate_block(block_num);

        bgd.free_blocks_count += 1;
        self.stage_bgd(state, group, &bgd);
        state.superblock.unallocated_blocks += 1;
        Self::stage_sb(state);

        Ok(())
    }

    // ========================================================================
    // Inode Allocation
    // ========================================================================

    fn allocate_inode(&self, state: &mut Ext2State, is_dir: bool) -> Result<u32, FsError> {
        // Reclaim anything unlinked-while-mapped whose mappings have since gone.
        // Without this the filesystem could report itself full while holding
        // inodes nothing references any more, and — worse for a build workload —
        // an inode freed here is one the next `create` can reuse immediately.
        self.drain_deferred_frees(state);

        let unalloc = state.superblock.unallocated_inodes;
        if unalloc == 0 {
            return Err(FsError::NoSpace);
        }

        for group in 0..state.block_group_count {
            let mut bgd = self.read_bgd_staged(state, group)?;
            let free_count = bgd.free_inodes_count;
            if free_count == 0 {
                continue;
            }

            let bi = self.bitmap_slot(state, bgd.inode_bitmap)?;

            let start = state.inode_hint[group as usize];
            let scan = (start..state.inodes_per_group).chain(0..start);
            for bit in scan {
                if !Self::get_bit(&state.bitmap_cache[bi].1, bit) {
                    Self::set_bit(&mut state.bitmap_cache[bi].1, bit, true);
                    state.bitmap_cache[bi].2 = true;
                    state.inode_hint[group as usize] = bit + 1;

                    bgd.free_inodes_count = free_count - 1;
                    if is_dir {
                        bgd.used_dirs_count += 1;
                    }
                    self.stage_bgd(state, group, &bgd);
                    state.superblock.unallocated_inodes = unalloc - 1;
                    Self::stage_sb(state);

                    let inode_num = group * state.inodes_per_group + bit + 1;
                    return Ok(inode_num);
                }
            }
        }

        Err(FsError::NoSpace)
    }

    /// Inodes *this* filesystem has queued for a deferred free. The global
    /// [`deferred_free_pending`] counter aggregates every mount, so it cannot be
    /// asserted on by tests that run in parallel — this can.
    /// `(path walks, block-cache accesses)` this instance has done so far.
    ///
    /// The deterministic half of the read-path measurement: wall-clock on this
    /// host swings several-fold between runs (`README.md` § Performance), but
    /// "how many directory walks did these reads cost" does not move at all.
    #[cfg(test)]
    pub fn work_counters(&self) -> (u64, u64) {
        (
            self.counters.path_walks.load(Ordering::Relaxed),
            self.counters.block_accesses.load(Ordering::Relaxed),
        )
    }

    #[cfg(test)]
    pub fn deferred_free_len(&self) -> usize {
        self.deferred.slots.iter().filter(|s| s.load(Ordering::Relaxed) != 0).count()
    }

    /// Complete the frees deferred by [`Self::release_last_link`] for inodes
    /// whose last pin has since dropped.
    ///
    /// Called with the state write lock already held, from the two places that
    /// care: every unlink (which keeps the list short on a build workload) and
    /// every inode allocation (so a deferred free is reclaimed before the
    /// filesystem reports itself full).
    ///
    /// `is_pinned` is deliberately re-asked here rather than trusted from unlink
    /// time: a mapping created *after* the unlink still names this inode, and
    /// freeing it would reintroduce exactly the defect the deferral exists to
    /// prevent.
    fn drain_deferred_frees(&self, state: &mut Ext2State) -> usize {
        #[cfg(feature = "pmm-instr")]
        DEFERRED_DRAIN_CALLS.fetch_add(1, Ordering::Relaxed);
        let mut freed = 0;
        for slot in &self.deferred.slots {
            let inode_num = slot.load(Ordering::Acquire);
            if inode_num == 0 {
                continue;
            }
            if akuma_primitives::inode_pin::is_pinned(inode_num) {
                #[cfg(feature = "pmm-instr")]
                DEFERRED_DRAIN_SKIPPED.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            // Claim it before doing any work, so a concurrent drain cannot free
            // the same inode twice.
            if slot
                .compare_exchange(inode_num, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                continue;
            }
            DEFERRED_FREE_PENDING.fetch_sub(1, Ordering::Relaxed);
            #[cfg(feature = "pmm-instr")]
            DEFERRED_DRAIN_FREED.fetch_add(1, Ordering::Relaxed);
            // Best-effort from here: a failure leaves the inode allocated but
            // unreferenced, which `e2fsck` reconnects. Re-queueing it on error
            // could spin on a permanently failing inode.
            if let Ok(mut inode) = self.read_inode(state, inode_num) {
                let _ = self.truncate_inode(state, &mut inode);
                inode.deletion_time = self.current_time();
                let _ = self.write_inode(state, inode_num, &inode);
            }
            let _ = self.free_inode(state, inode_num, false);
            freed += 1;
        }
        freed
    }

    /// Whether a directory holds anything but `.` and `..`.
    fn dir_has_entries(&self, state: &Ext2State, inode: &Inode) -> Result<bool, FsError> {
        let dir_data = self.read_inode_data(state, inode)?;
        Ok(self
            .parse_directory(&dir_data)
            .iter()
            .any(|(_, n, _)| n != "." && n != ".."))
    }

    /// Unlink an empty directory `name` (inode `inode_num`) from `parent` and
    /// free it: the second half of `rmdir`, shared with `rename` replacing an
    /// empty directory. The caller has checked emptiness and holds the write
    /// lock; it also flushes.
    fn drop_empty_dir(
        &self,
        state: &mut Ext2State,
        parent_inode_num: u32,
        name: &str,
        inode_num: u32,
        inode: &mut Inode,
    ) -> Result<(), FsError> {
        // Remove directory entry from parent
        self.remove_dir_entry(state, parent_inode_num, name)?;

        // Update parent's hard link count
        let mut parent_inode = self.read_inode(state, parent_inode_num)?;
        parent_inode.hard_links = parent_inode.hard_links.saturating_sub(1);
        self.write_inode(state, parent_inode_num, &parent_inode)?;

        // Free blocks
        self.truncate_inode(state, inode)?;
        // A directory carries `hard_links = 2` while it exists (`.` plus the
        // parent's entry). Both are gone now, so the record must say so before
        // the number returns to the allocator: `e2fsck` reads a `links_count`
        // that survives a set `dtime` as corruption ("in use, but has dtime
        // set"), and every `rmdir` used to leave one behind — 15 of them in a
        // single `ext2probe-host` run, reproducible on the host after an
        // explicit `sync()`. `unlink` never had the bug because its caller
        // decrements to zero before `release_last_link` writes the inode
        // (see `Self::unlink`); this path only ever decremented the *parent's*
        // count. `docs/archive/BKL_VFS_CARVE_OUT.md` §12.4 attributed the same
        // signature to a dirty bitmap block lost to a `kill`; that reading is
        // superseded — see `docs/archive/AKUMA_EXT2_CLEANUP.md` §6.1.
        inode.hard_links = 0;
        inode.deletion_time = self.current_time();
        self.write_inode(state, inode_num, inode)?;

        // Free inode
        self.free_inode(state, inode_num, true)
    }

    /// Drop the last directory-entry reference to `inode_num`, whose link count
    /// the caller has already decremented to zero, and write the inode back.
    ///
    /// A live reader may still name this inode. Linux keeps an unlinked inode
    /// alive until its last reference goes; this kernel has no open-file object
    /// to hang that on, so an [`akuma_primitives::inode_pin::InodePin`] is the
    /// reference — held by every lazy mmap region and, since per-fd inode
    /// caching, by every open `File` descriptor.
    ///
    /// Freeing regardless is what produced root cause #2 of the self-host ICE:
    /// the truncate zeroes `i_size`, so the reader's next fill gets `Ok(0)` and
    /// installs a zero page, and once `free_inode` returns the number to the
    /// bitmap the next file created inherits it, handing that reader another
    /// file's bytes (`docs/archive/SELFHOST_ZERO_PAGE_HUNT.md` §14). So for a
    /// pinned inode: drop the name, keep the inode. Size and block pointers stay
    /// exactly as they are, which is what lets the reader go on reading correct
    /// data, and [`Self::drain_deferred_frees`] finishes the job once the last
    /// pin drops.
    ///
    /// **This is one function because it has two callers.** `remove_file` had
    /// the pin check; `rename` — which unlinks its destination's last name in
    /// exactly the same way — did not, and freed it outright. That is the
    /// atomic-replace pattern (`write foo.tmp`, `rename foo.tmp foo`) that
    /// `cargo`, `apk` and every editor use, so the one path most likely to pull
    /// an inode out from under a live reader was the path that never checked.
    /// The fast-symlink guard was asymmetric the same way: `truncate_inode`
    /// reads `direct_blocks` as block numbers, but a fast symlink stores its
    /// target *string* there, so truncating one frees whatever blocks those
    /// characters happen to spell — `remove_file` guarded, `rename` did not.
    ///
    /// `flush_meta` stays with the caller, which has more to stage than this.
    fn release_last_link(
        &self,
        state: &mut Ext2State,
        inode_num: u32,
        inode: &mut Inode,
    ) -> Result<(), FsError> {
        if akuma_primitives::inode_pin::is_pinned(inode_num) {
            if self.journal_writes {
                // Until on-disk orphan tracking exists, an unlinked pinned
                // inode could leak across a crash even after a clean commit.
                return Err(FsError::NotSupported);
            }
            // A live mapping still names this inode, so it cannot be freed now —
            // queue it. `push`'s result is load-bearing and was previously
            // discarded, which is what leaked ~148 MB per self-host build.
            if !self.deferred.push(inode_num) {
                // The list is full. Before giving up, free whatever in it is no
                // longer pinned — entries become drainable the moment their last
                // mapping goes, and nothing else on this path forces that sweep.
                // This turns "the list is full" into the much rarer "the list is
                // full of inodes that are ALL still pinned".
                self.drain_deferred_frees(state);
                if !self.deferred.push(inode_num) {
                    // Genuinely out of room. Leak it: the blocks stay allocated
                    // with no name, and only `e2fsck` reclaims them. Leaking is
                    // recoverable, handing a reader another file's bytes is not,
                    // so the overflow still falls this way deliberately — but it
                    // is now counted here (once) and printed every 30 s on the
                    // `[INODE]` line, so raising `DEFERRED_FREE_SLOTS` is a
                    // decision someone can actually see the need for.
                    DEFERRED_FREE_LEAKED.fetch_add(1, Ordering::Relaxed);
                }
            }
            inode.hard_links = 0;
            // Linux stamps `dtime` the moment the link count reaches zero; an
            // inode with no links and no dtime is what `e2fsck` calls "deleted
            // inode has zero dtime" if the machine dies before the deferred
            // free runs. The drain stamps it again when it really frees.
            inode.deletion_time = self.current_time();
            return self.write_inode(state, inode_num, inode);
        }

        let is_fast_symlink = (inode.type_perms & 0xF000) == S_IFLNK
            && inode.sectors_used == 0
            && (inode.size_lower as usize) <= FAST_SYMLINK_MAX;
        if !is_fast_symlink {
            self.truncate_inode(state, inode)?;
        }
        inode.deletion_time = self.current_time();
        self.write_inode(state, inode_num, inode)?;
        self.free_inode(state, inode_num, false)
    }

    fn free_inode(&self, state: &mut Ext2State, inode_num: u32, is_dir: bool) -> Result<(), FsError> {
        if inode_num == 0 {
            return Ok(());
        }

        // The single choke point where a number returns to the allocator, and so
        // the only correct place to drop anything keyed on it — see
        // [`InodeFreedHook`]. Safe from a publish-after-invalidate race precisely
        // because of the pin: a fill in flight holds a cloned `LazySource`, which
        // holds a pin, so an inode reaching here has no fill that could republish.
        on_inode_freed(inode_num);

        let inode_idx = inode_num - 1;
        let group = inode_idx / state.inodes_per_group;
        let bit = inode_idx % state.inodes_per_group;

        let mut bgd = self.read_bgd_staged(state, group)?;
        let bi = self.bitmap_slot(state, bgd.inode_bitmap)?;
        Self::set_bit(&mut state.bitmap_cache[bi].1, bit, false);
        state.bitmap_cache[bi].2 = true;

        let hint = &mut state.inode_hint[group as usize];
        if bit < *hint {
            *hint = bit;
        }

        bgd.free_inodes_count += 1;
        if is_dir && bgd.used_dirs_count > 0 {
            bgd.used_dirs_count -= 1;
        }
        self.stage_bgd(state, group, &bgd);
        state.superblock.unallocated_inodes += 1;
        Self::stage_sb(state);

        Ok(())
    }

    // ========================================================================
    // Block Mapping (logical -> physical)
    // ========================================================================

    /// `pub(crate)` for `mod tests`, which corrupts a directory block on purpose.
    pub(crate) fn get_block_num(&self, 
        state: &Ext2State,
        inode: &Inode,
        logical_block: u32,
    ) -> Result<Option<u32>, FsError> {
        if inode.flags & 0x80000 != 0 {
            if !cfg!(feature = "ext4") || state.superblock.feature_incompat & 0x40 == 0 {
                return Err(FsError::NotSupported);
            }
            return self.extent_block_num(state, inode, logical_block);
        }
        let ptrs_per_block = (state.block_size / 4) as u32;

        if logical_block < 12 {
            let block = inode.direct_blocks[logical_block as usize];
            return Ok(if block == 0 { None } else { Some(block) });
        }

        let logical_block = logical_block - 12;

        if logical_block < ptrs_per_block {
            if inode.indirect_block == 0 {
                return Ok(None);
            }
            let idx = logical_block as usize;
            let block =
                self.with_block(state, inode.indirect_block, |b| Self::read_block_ptr(b, idx))?;
            return Ok(if block == 0 { None } else { Some(block) });
        }

        let logical_block = logical_block - ptrs_per_block;

        if logical_block < ptrs_per_block * ptrs_per_block {
            if inode.double_indirect_block == 0 {
                return Ok(None);
            }
            let idx1 = (logical_block / ptrs_per_block) as usize;
            let idx2 = (logical_block % ptrs_per_block) as usize;

            let indirect_block = self
                .with_block(state, inode.double_indirect_block, |b| Self::read_block_ptr(b, idx1))?;
            if indirect_block == 0 {
                return Ok(None);
            }

            let block = self.with_block(state, indirect_block, |b| Self::read_block_ptr(b, idx2))?;
            return Ok(if block == 0 { None } else { Some(block) });
        }

        // Triply indirect: a 4 KiB-block file past 4 GiB.
        let (ppb, lb) = (u64::from(ptrs_per_block), u64::from(logical_block - ptrs_per_block * ptrs_per_block));
        if lb < ppb * ppb * ppb {
            let mut block = inode.triple_indirect_block;
            for idx in [lb / (ppb * ppb), (lb / ppb) % ppb, lb % ppb] {
                if block == 0 {
                    return Ok(None);
                }
                block = self.with_block(state, block, |b| Self::read_block_ptr(b, idx as usize))?;
            }
            return Ok(if block == 0 { None } else { Some(block) });
        }

        Err(FsError::NotSupported)
    }

    /// Walk the extent tree, checking each visited node before using its map.
    /// High physical block numbers are rejected while this driver uses u32 block IDs.
    fn extent_block_num(&self, state: &Ext2State, inode: &Inode, logical: u32) -> Result<Option<u32>, FsError> {
        let mut raw_inode = [0u8; 128];
        inode.serialize(&mut raw_inode);
        let mut node = raw_inode[40..100].to_vec();
        let mut expected_depth = None;
        loop {
            let magic = le_u16(&node, 0).ok_or(FsError::Corrupt)?;
            let count = le_u16(&node, 2).ok_or(FsError::Corrupt)? as usize;
            let max = le_u16(&node, 4).ok_or(FsError::Corrupt)? as usize;
            let depth = le_u16(&node, 6).ok_or(FsError::Corrupt)?;
            if magic != 0xf30a || depth > 5 || max == 0 || max > (node.len() - 12) / 12
                || count > max || expected_depth.is_some_and(|d| d != depth) {
                return Err(FsError::Corrupt);
            }
            let mut previous_end: u64 = 0;
            let mut selected = None;
            for i in 0..count {
                let at = 12 + i * 12;
                let start = le_u32(&node, at).ok_or(FsError::Corrupt)?;
                if i != 0 && u64::from(start) < previous_end { return Err(FsError::Corrupt); }
                if depth == 0 {
                    let raw_len = le_u16(&node, at + 4).ok_or(FsError::Corrupt)?;
                    let len = if raw_len > 0x8000 { raw_len - 0x8000 } else { raw_len };
                    if len == 0 { return Err(FsError::Corrupt); }
                    previous_end = u64::from(start) + u64::from(len);
                    if previous_end > u64::from(u32::MAX) + 1 { return Err(FsError::Corrupt); }
                    let high = le_u16(&node, at + 6).ok_or(FsError::Corrupt)?;
                    let base = le_u32(&node, at + 8).ok_or(FsError::Corrupt)?;
                    if high != 0 { return Err(FsError::NotSupported); }
                    if base == 0 || u64::from(base) + u64::from(len) > u64::from(state.superblock.total_blocks) {
                        return Err(FsError::Corrupt);
                    }
                    if logical >= start && u64::from(logical) < previous_end && raw_len <= 0x8000 {
                        selected = Some(base + (logical - start));
                    }
                } else {
                    previous_end = u64::from(start) + 1;
                    let child = le_u32(&node, at + 4).ok_or(FsError::Corrupt)?;
                    if le_u16(&node, at + 8).ok_or(FsError::Corrupt)? != 0 { return Err(FsError::NotSupported); }
                    if child == 0 || child >= state.superblock.total_blocks { return Err(FsError::Corrupt); }
                    if start <= logical { selected = Some(child); }
                }
            }
            if depth == 0 { return Ok(selected); }
            let Some(child) = selected else { return Ok(None); };
            expected_depth = Some(depth - 1);
            node = self.read_block(state, child)?;
            #[cfg(feature = "ext4")]
            if let Some(seed) = state.checksum_seed {
                let max = le_u16(&node, 4).ok_or(FsError::Corrupt)? as usize;
                let tail = 12usize.checked_add(max.checked_mul(12).ok_or(FsError::Corrupt)?).ok_or(FsError::Corrupt)?;
                let expected = le_u32(&node, tail).ok_or(FsError::Corrupt)?;
                let crc = checksum::inode_seed(seed, inode.number, inode.generation);
                if checksum::crc32c(crc, node.get(..tail).ok_or(FsError::Corrupt)?) != expected {
                    return Err(FsError::Corrupt);
                }
            }
        }
    }

    fn read_block_ptr(block: &[u8], index: usize) -> u32 {
        let offset = index * 4;
        u32::from_le_bytes([
            block[offset],
            block[offset + 1],
            block[offset + 2],
            block[offset + 3],
        ])
    }

    fn write_block_ptr(block: &mut [u8], index: usize, value: u32) {
        let offset = index * 4;
        let bytes = value.to_le_bytes();
        block[offset..offset + 4].copy_from_slice(&bytes);
    }

    /// Ensure a block exists at the given logical position, allocating if needed.
    ///
    /// `zero_leaf` controls only the **data** block: `false` skips its
    /// post-allocation zero-fill for callers that write the whole block
    /// immediately afterward (see [`Self::allocate_block_inner`]). Indirect and
    /// double-indirect pointer blocks are always zeroed regardless.
    fn ensure_block(&self,
        state: &mut Ext2State,
        inode: &mut Inode,
        logical_block: u32,
        zero_leaf: bool,
    ) -> Result<u32, FsError> {
        if inode.flags & 0x80000 != 0 {
            // Existing initialized extent blocks may be overwritten. Growing
            // an extent tree, converting unwritten extents and allocating
            // holes are intentionally not implemented yet.
            return self.get_block_num(state, inode, logical_block)?.ok_or(FsError::NotSupported);
        }
        let ptrs_per_block = (state.block_size / 4) as u32;

        if logical_block < 12 {
            if inode.direct_blocks[logical_block as usize] == 0 {
                let new_block = self.allocate_block_inner(state, zero_leaf)?;
                inode.direct_blocks[logical_block as usize] = new_block;
                inode.sectors_used += (state.block_size / 512) as u32;
            }
            return Ok(inode.direct_blocks[logical_block as usize]);
        }

        let lb = logical_block - 12;

        if lb < ptrs_per_block {
            // Singly indirect
            if inode.indirect_block == 0 {
                inode.indirect_block = self.allocate_block(state)?;
                inode.sectors_used += (state.block_size / 512) as u32;
            }

            let mut indirect = self.read_block(state, inode.indirect_block)?;
            let mut block = Self::read_block_ptr(&indirect, lb as usize);

            if block == 0 {
                block = self.allocate_block_inner(state, zero_leaf)?;
                Self::write_block_ptr(&mut indirect, lb as usize, block);
                self.write_block(state, inode.indirect_block, &indirect)?;
                inode.sectors_used += (state.block_size / 512) as u32;
            }

            return Ok(block);
        }

        let lb = lb - ptrs_per_block;

        if lb < ptrs_per_block * ptrs_per_block {
            // Doubly indirect
            if inode.double_indirect_block == 0 {
                inode.double_indirect_block = self.allocate_block(state)?;
                inode.sectors_used += (state.block_size / 512) as u32;
            }

            let idx1 = (lb / ptrs_per_block) as usize;
            let idx2 = (lb % ptrs_per_block) as usize;

            let mut double_indirect = self.read_block(state, inode.double_indirect_block)?;
            let mut indirect_block = Self::read_block_ptr(&double_indirect, idx1);

            if indirect_block == 0 {
                indirect_block = self.allocate_block(state)?;
                Self::write_block_ptr(&mut double_indirect, idx1, indirect_block);
                self.write_block(state, inode.double_indirect_block, &double_indirect)?;
                inode.sectors_used += (state.block_size / 512) as u32;
            }

            let mut indirect = self.read_block(state, indirect_block)?;
            let mut block = Self::read_block_ptr(&indirect, idx2);

            if block == 0 {
                block = self.allocate_block_inner(state, zero_leaf)?;
                Self::write_block_ptr(&mut indirect, idx2, block);
                self.write_block(state, indirect_block, &indirect)?;
                inode.sectors_used += (state.block_size / 512) as u32;
            }

            return Ok(block);
        }

        // Triply indirect: three pointer blocks deep, each allocated (zeroed)
        // the first time a block under it is.
        let (ppb, lb) = (u64::from(ptrs_per_block), u64::from(lb - ptrs_per_block * ptrs_per_block));
        if lb < ppb * ppb * ppb {
            if inode.triple_indirect_block == 0 {
                inode.triple_indirect_block = self.allocate_block(state)?;
                inode.sectors_used += (state.block_size / 512) as u32;
            }
            let mut parent = inode.triple_indirect_block;
            let idx = [lb / (ppb * ppb), (lb / ppb) % ppb, lb % ppb];
            for (level, &i) in idx.iter().enumerate() {
                let mut ptrs = self.read_block(state, parent)?;
                let mut child = Self::read_block_ptr(&ptrs, i as usize);
                if child == 0 {
                    child = if level == 2 { self.allocate_block_inner(state, zero_leaf)? } else { self.allocate_block(state)? };
                    Self::write_block_ptr(&mut ptrs, i as usize, child);
                    self.write_block(state, parent, &ptrs)?;
                    inode.sectors_used += (state.block_size / 512) as u32;
                }
                parent = child;
            }
            return Ok(parent);
        }

        Err(FsError::NotSupported)
    }

    // ========================================================================
    // Inode Data Operations
    // ========================================================================

    #[allow(clippy::unnecessary_wraps)] // only fallible with the `ext4` feature
    fn validate_directory_block(&self, state: &Ext2State, inode: &Inode, block: &[u8]) -> Result<(), FsError> {
        #[cfg(feature = "ext4")]
        if let Some(seed) = state.checksum_seed {
            let tail = block.len().checked_sub(12).ok_or(FsError::Corrupt)?;
            let crc = checksum::inode_seed(seed, inode.number, inode.generation);
            if le_u32(block, tail) == Some(0) && le_u16(block, tail + 4) == Some(12)
                && block.get(tail + 6..tail + 8) == Some(&[0, 0xde]) {
                let expected = le_u32(block, tail + 8).ok_or(FsError::Corrupt)?;
                if checksum::crc32c(crc, &block[..tail]) != expected { return Err(FsError::Corrupt); }
            } else if inode.flags & 0x1000 != 0 {
                // HTree index blocks hide in fake directory entries. The root
                // has dot entries; internal nodes start with a fake entry.
                let index = if block.get(8..10) == Some(&[b'.', 0]) && le_u16(block, 4) == Some(12) {
                    32usize
                } else if le_u32(block, 0) == Some(0) && le_u16(block, 4) == Some(block.len() as u16) {
                    8usize
                } else { return Err(FsError::Corrupt); };
                let limit = le_u16(block, index).ok_or(FsError::Corrupt)? as usize;
                let count = le_u16(block, index + 2).ok_or(FsError::Corrupt)? as usize;
                if count == 0 || count > limit { return Err(FsError::Corrupt); }
                let end = index.checked_add(count.checked_mul(8).ok_or(FsError::Corrupt)?).ok_or(FsError::Corrupt)?;
                let tail = index.checked_add(limit.checked_mul(8).ok_or(FsError::Corrupt)?).ok_or(FsError::Corrupt)?;
                if tail.checked_add(8) != Some(block.len()) { return Err(FsError::Corrupt); }
                let expected = le_u32(block, tail + 4).ok_or(FsError::Corrupt)?;
                let crc = checksum::crc32c(crc, block.get(..end).ok_or(FsError::Corrupt)?);
                let crc = checksum::crc32c(crc, &block[tail..tail + 4]);
                if checksum::crc32c(crc, &[0; 4]) != expected { return Err(FsError::Corrupt); }
            } else { return Err(FsError::Corrupt); }
        }
        let _ = (state, inode, block);
        Ok(())
    }

    /// `pub(crate)` for `mod tests`, which reads a directory's raw entries back.
    pub(crate) fn read_inode_data(&self, state: &Ext2State, inode: &Inode) -> Result<Vec<u8>, FsError> {
        let size = inode.file_size() as usize;

        // Safety: Limit maximum kernel-side file allocation to 16MB to prevent OOM/panic.
        // Large files should be accessed via read_at() instead of read_file().
        if size > 16 * 1024 * 1024 {
            return Err(FsError::Internal);
        }

        let mut data = Vec::with_capacity(size);
        let blocks_needed = (size + state.block_size - 1) / state.block_size;

        for logical_block in 0..blocks_needed as u32 {
            if let Some(phys_block) = self.get_block_num(state, inode, logical_block)? {
                let remaining = size - data.len();
                let to_copy = core::cmp::min(remaining, state.block_size);
                if inode.type_perms & 0xf000 == S_IFDIR {
                    self.with_block(state, phys_block, |b| self.validate_directory_block(state, inode, b))??;
                }
                self.with_block(state, phys_block, |b| data.extend_from_slice(&b[..to_copy]))?;
            } else {
                let remaining = size - data.len();
                let to_copy = core::cmp::min(remaining, state.block_size);
                data.extend(core::iter::repeat(0).take(to_copy));
            }
        }

        Ok(data)
    }

    fn write_inode_data(&self,
        state: &mut Ext2State,
        inode_num: u32,
        inode: &mut Inode,
        data: &[u8],
    ) -> Result<(), FsError> {
        let blocks_needed = (data.len() + state.block_size - 1) / state.block_size;

        for logical_block in 0..blocks_needed as u32 {
            // `zero_leaf = false`: every iteration writes a full block below
            // (zero-padded past `data`), so the allocator's zero-fill is redundant.
            let phys_block = match self.ensure_block(state, inode, logical_block, false) {
                Ok(b) => b,
                Err(e) => {
                    return Err(e);
                }
            };

            let start = logical_block as usize * state.block_size;
            let end = core::cmp::min(start + state.block_size, data.len());

            let mut block_data = vec![0u8; state.block_size];
            block_data[..end - start].copy_from_slice(&data[start..end]);

            if let Err(e) = self.write_block(state, phys_block, &block_data) {
                return Err(e);
            }
        }

        inode.set_file_size(data.len() as u64);
        let now = self.current_time();
        inode.modification_time = now;
        self.write_inode(state, inode_num, inode)?;

        Ok(())
    }

    /// Free every data block at logical index `>= first`, and every pointer
    /// block that is left holding nothing, zeroing the pointers that named them.
    ///
    /// The shrink half of `ftruncate`. `truncate_inode` is this with
    /// `first == 0` plus a size reset, kept separate because it also serves
    /// unlink and `O_TRUNC`. `sectors_used` follows each free, so the inode
    /// stays self-consistent for `e2fsck` at every point an error can leave it.
    fn free_blocks_from(&self, state: &mut Ext2State, inode: &mut Inode, first: u32) -> Result<(), FsError> {
        if inode.flags & 0x80000 != 0 { return Err(FsError::NotSupported); }
        let sect = (state.block_size / 512) as u32;
        let ppb = (state.block_size / 4) as u32;

        for i in (first.min(12) as usize)..12 {
            let b = inode.direct_blocks[i];
            if b != 0 {
                self.free_block(state, b)?;
                inode.direct_blocks[i] = 0;
                inode.sectors_used = inode.sectors_used.saturating_sub(sect);
            }
        }

        if inode.indirect_block != 0 {
            let start = first.saturating_sub(12).min(ppb);
            let mut ind = self.read_block(state, inode.indirect_block)?;
            let mut changed = false;
            for j in start..ppb {
                let b = Self::read_block_ptr(&ind, j as usize);
                if b != 0 {
                    self.free_block(state, b)?;
                    Self::write_block_ptr(&mut ind, j as usize, 0);
                    inode.sectors_used = inode.sectors_used.saturating_sub(sect);
                    changed = true;
                }
            }
            if start == 0 {
                self.free_block(state, inode.indirect_block)?;
                inode.indirect_block = 0;
                inode.sectors_used = inode.sectors_used.saturating_sub(sect);
            } else if changed {
                self.write_block(state, inode.indirect_block, &ind)?;
            }
        }

        if inode.double_indirect_block != 0 {
            let rel = first.saturating_sub(12 + ppb);
            let first_i = ((rel / ppb) as usize).min(ppb as usize);
            let mut dbl = self.read_block(state, inode.double_indirect_block)?;
            let mut dbl_changed = false;
            for i in first_i..ppb as usize {
                let ib = Self::read_block_ptr(&dbl, i);
                if ib == 0 {
                    continue;
                }
                let start = if i == first_i { rel % ppb } else { 0 };
                let mut ind = self.read_block(state, ib)?;
                let mut changed = false;
                for j in start..ppb {
                    let b = Self::read_block_ptr(&ind, j as usize);
                    if b != 0 {
                        self.free_block(state, b)?;
                        Self::write_block_ptr(&mut ind, j as usize, 0);
                        inode.sectors_used = inode.sectors_used.saturating_sub(sect);
                        changed = true;
                    }
                }
                if start == 0 {
                    self.free_block(state, ib)?;
                    Self::write_block_ptr(&mut dbl, i, 0);
                    inode.sectors_used = inode.sectors_used.saturating_sub(sect);
                    dbl_changed = true;
                } else if changed {
                    self.write_block(state, ib, &ind)?;
                }
            }
            if rel == 0 {
                self.free_block(state, inode.double_indirect_block)?;
                inode.double_indirect_block = 0;
                inode.sectors_used = inode.sectors_used.saturating_sub(sect);
            } else if dbl_changed {
                self.write_block(state, inode.double_indirect_block, &dbl)?;
            }
        }

        if inode.triple_indirect_block != 0 {
            let ppb = u64::from(ppb);
            let rel = u64::from(first).saturating_sub(12 + ppb + ppb * ppb);
            let triple = inode.triple_indirect_block;
            if self.free_tree_from(state, inode, triple, 3, rel)? {
                inode.triple_indirect_block = 0;
            }
        }
        Ok(())
    }

    /// Free every data block at relative index `>= first` under the pointer
    /// block `block`, which sits `level` levels above the data (1: it points at
    /// data blocks), zeroing the pointers that named them; `sectors_used`
    /// follows each free. `true` when `block` itself went too (`first == 0`),
    /// and the caller must zero the pointer to it.
    fn free_tree_from(&self, state: &mut Ext2State, inode: &mut Inode, block: u32, level: u32, first: u64) -> Result<bool, FsError> {
        let sect = (state.block_size / 512) as u32;
        let ppb = (state.block_size / 4) as u64;
        // Data blocks under each pointer of this block.
        let span = ppb.pow(level - 1);
        let first_i = (first / span).min(ppb) as usize;
        let mut ptrs = self.read_block(state, block)?;
        let mut changed = false;
        for i in first_i..ppb as usize {
            let child = Self::read_block_ptr(&ptrs, i);
            if child == 0 {
                continue;
            }
            let freed = if level == 1 {
                self.free_block(state, child)?;
                inode.sectors_used = inode.sectors_used.saturating_sub(sect);
                true
            } else {
                let child_first = if i == first_i { first % span } else { 0 };
                self.free_tree_from(state, inode, child, level - 1, child_first)?
            };
            if freed {
                Self::write_block_ptr(&mut ptrs, i, 0);
                changed = true;
            }
        }
        if first == 0 {
            self.free_block(state, block)?;
            inode.sectors_used = inode.sectors_used.saturating_sub(sect);
            return Ok(true);
        }
        if changed {
            self.write_block(state, block, &ptrs)?;
        }
        Ok(false)
    }

    fn truncate_inode(&self, state: &mut Ext2State, inode: &mut Inode) -> Result<(), FsError> {
        if inode.flags & 0x80000 != 0 { return Err(FsError::NotSupported); }
        // Free all direct blocks
        // Indexed, not iterated, and clippy's `needless_range_loop` cannot be
        // honoured here: `Inode` is packed, so `&mut inode.direct_blocks[..]`
        // is a reference to a field of a packed struct — rejected as unaligned
        // (E0793), and UB even if never dereferenced. Copy-in/copy-out through
        // the index is the only sound form.
        #[allow(clippy::needless_range_loop)]
        for i in 0..12 {
            if inode.direct_blocks[i] != 0 {
                self.free_block(state, inode.direct_blocks[i])?;
                inode.direct_blocks[i] = 0;
            }
        }

        // Free indirect block and its contents
        if inode.indirect_block != 0 {
            let ptrs_per_block = state.block_size / 4;
            let indirect = self.read_block(state, inode.indirect_block)?;
            for i in 0..ptrs_per_block {
                let block = Self::read_block_ptr(&indirect, i);
                if block != 0 {
                    self.free_block(state, block)?;
                }
            }
            self.free_block(state, inode.indirect_block)?;
            inode.indirect_block = 0;
        }

        // Free double indirect (simplified - just free the pointer block)
        if inode.double_indirect_block != 0 {
            let ptrs_per_block = state.block_size / 4;
            let double_indirect = self.read_block(state, inode.double_indirect_block)?;
            for i in 0..ptrs_per_block {
                let indirect_block = Self::read_block_ptr(&double_indirect, i);
                if indirect_block != 0 {
                    let indirect = self.read_block(state, indirect_block)?;
                    for j in 0..ptrs_per_block {
                        let block = Self::read_block_ptr(&indirect, j);
                        if block != 0 {
                            self.free_block(state, block)?;
                        }
                    }
                    self.free_block(state, indirect_block)?;
                }
            }
            self.free_block(state, inode.double_indirect_block)?;
            inode.double_indirect_block = 0;
        }

        if inode.triple_indirect_block != 0 {
            let triple = inode.triple_indirect_block;
            self.free_tree_from(state, inode, triple, 3, 0)?;
            inode.triple_indirect_block = 0;
        }

        inode.set_file_size(0);
        inode.sectors_used = 0;

        Ok(())
    }

    // ========================================================================
    // Directory Operations
    // ========================================================================

    /// `pub(crate)` for `mod tests`, which checks the stored type bytes.
    pub(crate) fn parse_directory(&self, data: &[u8]) -> Vec<(u32, String, u8)> {
        let mut entries = Vec::new();
        let mut offset = 0;

        while offset + DIR_ENTRY_HEADER_SIZE <= data.len() {
            let entry: DirEntryRaw = DirEntryRaw::parse(&data[offset..])
                .expect("loop guard promises DIR_ENTRY_HEADER_SIZE bytes");

            if entry.rec_len == 0 {
                break;
            }

            if entry.inode != 0 {
                let name_start = offset + DIR_ENTRY_HEADER_SIZE;
                let name_end = name_start + entry.name_len as usize;

                if name_end <= data.len() {
                    if let Ok(name) = core::str::from_utf8(&data[name_start..name_end]) {
                        entries.push((entry.inode, name.to_string(), entry.file_type));
                    }
                }
            }

            offset += entry.rec_len as usize;
        }

        entries
    }

    /// Write back only the directory blocks overlapping bytes `[start, end)` of
    /// `dir_data`, instead of every block (`write_inode_data`). A dirent edit
    /// touches one block; rewriting the whole directory made `add_dir_entry` /
    /// `remove_dir_entry` O(directory size) per call — O(N²) to fill or empty a
    /// directory. `dir_data` must otherwise match what is on disk (it came from
    /// `read_inode_data`). Grows the directory (allocating the block) when
    /// `dir_data` is longer than `i_size` — the append case.
    fn write_dir_range(
        &self,
        state: &mut Ext2State,
        dir_inode_num: u32,
        dir_inode: &mut Inode,
        dir_data: &[u8],
        start: usize,
        end: usize,
    ) -> Result<(), FsError> {
        let bs = state.block_size;
        debug_assert!(start < end && end <= dir_data.len());
        for lb in (start / bs)..=((end - 1) / bs) {
            // zero_leaf = false: the whole block is written just below.
            let phys = self.ensure_block(state, dir_inode, lb as u32, false)?;
            let s = lb * bs;
            let e = core::cmp::min(s + bs, dir_data.len());
            let mut block = vec![0u8; bs];
            block[..e - s].copy_from_slice(&dir_data[s..e]);
            self.write_block(state, phys, &block)?;
        }
        if dir_data.len() as u32 > dir_inode.size_lower {
            dir_inode.size_lower = dir_data.len() as u32;
        }
        // Directories are kept linear here. An htree root's index lives in the slack of block 0's `..` entry and
        // an inner index block is one empty entry, so the edit just written may sit on top of an index. A
        // directory this driver edits therefore stops claiming one: its old index blocks read as empty entries
        // and it stays valid as a linear directory (`docs/archive/EXT2_HTREE_INDEX_FLAG.md`).
        dir_inode.flags &= !EXT2_INDEX_FL;
        dir_inode.modification_time = self.current_time();
        self.write_inode(state, dir_inode_num, dir_inode)
    }

    /// `pub(crate)` for `mod tests`.
    pub(crate) fn add_dir_entry(&self,
        state: &mut Ext2State,
        dir_inode_num: u32,
        name: &str,
        inode_num: u32,
        file_type: u8,
    ) -> Result<(), FsError> {
        let file_type = stored_dirent_type(state, file_type);
        let mut dir_inode = self.read_inode(state, dir_inode_num)?;
        let mut dir_data = self.read_inode_data(state, &dir_inode)?;

        let name_bytes = name.as_bytes();
        let needed_len = DIR_ENTRY_HEADER_SIZE + name_bytes.len();
        let aligned_len = (needed_len + 3) & !3; // Align to 4 bytes

        // A directory never holds a name twice. Every caller checks under the same write
        // hold first; this is the backstop, because a check made before taking the lock
        // let two creators of one name both add it (`e2fsck`: "Duplicate entry",
        // docs/archive/EXT2_DIRENT_OVERRUN_PANIC.md).
        let mut offset = 0;
        while offset + DIR_ENTRY_HEADER_SIZE <= dir_data.len() {
            let entry = DirEntryRaw::parse_checked(&dir_data, offset, state.block_size)?;
            if entry.rec_len == 0 {
                break;
            }
            let start = offset + DIR_ENTRY_HEADER_SIZE;
            if entry.inode != 0 && dir_data[start..start + entry.name_len as usize] == *name_bytes {
                return Err(FsError::AlreadyExists);
            }
            offset += entry.rec_len as usize;
        }

        // Try to find space in existing entries
        let mut offset = 0;
        while offset + DIR_ENTRY_HEADER_SIZE <= dir_data.len() {
            let entry = DirEntryRaw::parse_checked(&dir_data, offset, state.block_size)?;

            if entry.rec_len == 0 {
                break;
            }

            let actual_len = if entry.inode == 0 {
                0
            } else {
                (DIR_ENTRY_HEADER_SIZE + entry.name_len as usize + 3) & !3
            };

            let free_space = entry.rec_len as usize - actual_len;

            if free_space >= aligned_len {
                // Split this entry. Everything changed lies inside this one
                // directory block (an entry never crosses a block boundary).
                let edit_start = offset;
                if entry.inode != 0 {
                    // Shrink existing entry
                    let new_rec_len = actual_len as u16;
                    dir_data[offset + 4] = new_rec_len as u8;
                    dir_data[offset + 5] = (new_rec_len >> 8) as u8;

                    offset += actual_len;
                }

                // Write new entry
                let new_entry = DirEntryRaw {
                    inode: inode_num,
                    rec_len: (entry.rec_len as usize - actual_len) as u16,
                    name_len: name_bytes.len() as u8,
                    file_type,
                };

                new_entry.serialize(&mut dir_data[offset..offset + DIR_ENTRY_HEADER_SIZE]);
                dir_data[offset + DIR_ENTRY_HEADER_SIZE
                    ..offset + DIR_ENTRY_HEADER_SIZE + name_bytes.len()]
                    .copy_from_slice(name_bytes);

                let edit_end = offset + DIR_ENTRY_HEADER_SIZE + name_bytes.len();
                self.write_dir_range(
                    state, dir_inode_num, &mut dir_inode, &dir_data, edit_start, edit_end,
                )?;
                return Ok(());
            }

            offset += entry.rec_len as usize;
        }

        // Need to allocate a new block for the directory
        let new_size = dir_data.len() + state.block_size;
        dir_data.resize(new_size, 0);

        // Write new entry at the start of the new block
        let new_block_offset = new_size - state.block_size;
        let new_entry = DirEntryRaw {
            inode: inode_num,
            rec_len: state.block_size as u16,
            name_len: name_bytes.len() as u8,
            file_type,
        };

        new_entry.serialize(&mut dir_data[new_block_offset..new_block_offset + DIR_ENTRY_HEADER_SIZE]);
        dir_data[new_block_offset + DIR_ENTRY_HEADER_SIZE
            ..new_block_offset + DIR_ENTRY_HEADER_SIZE + name_bytes.len()]
            .copy_from_slice(name_bytes);

        // Only the newly appended block changed.
        self.write_dir_range(
            state, dir_inode_num, &mut dir_inode, &dir_data, new_block_offset, new_size,
        )?;
        Ok(())
    }

    fn remove_dir_entry(&self,
        state: &mut Ext2State,
        dir_inode_num: u32,
        name: &str,
    ) -> Result<u32, FsError> {
        let mut dir_inode = self.read_inode(state, dir_inode_num)?;
        let mut dir_data = self.read_inode_data(state, &dir_inode)?;

        let mut offset = 0;
        let mut prev_offset: Option<usize> = None;

        while offset + DIR_ENTRY_HEADER_SIZE <= dir_data.len() {
            let entry = DirEntryRaw::parse_checked(&dir_data, offset, state.block_size)?;

            if entry.rec_len == 0 {
                break;
            }

            if entry.inode != 0 {
                let name_start = offset + DIR_ENTRY_HEADER_SIZE;
                let name_end = name_start + entry.name_len as usize;

                if name_end <= dir_data.len() {
                    if let Ok(entry_name) = core::str::from_utf8(&dir_data[name_start..name_end]) {
                        if entry_name == name {
                            let removed_inode = entry.inode;
                            let bs = state.block_size;

                            // Merge into the previous entry only when it is in
                            // the *same* directory block — a dirent's rec_len
                            // must never cross a block boundary. Otherwise (the
                            // removed entry is first in its block) just clear
                            // the inode field, leaving a gap `add_dir_entry`
                            // can reuse.
                            let (edit_start, edit_end) = match prev_offset {
                                Some(prev) if prev / bs == offset / bs => {
                                    let prev_entry: DirEntryRaw = DirEntryRaw::parse(&dir_data[prev..])
                                        .expect("prev points at a header the scan already read");
                                    let new_rec_len = prev_entry.rec_len + entry.rec_len;
                                    dir_data[prev + 4] = new_rec_len as u8;
                                    dir_data[prev + 5] = (new_rec_len >> 8) as u8;
                                    (prev, prev + DIR_ENTRY_HEADER_SIZE)
                                }
                                _ => {
                                    dir_data[offset] = 0;
                                    dir_data[offset + 1] = 0;
                                    dir_data[offset + 2] = 0;
                                    dir_data[offset + 3] = 0;
                                    (offset, offset + 4)
                                }
                            };

                            self.write_dir_range(
                                state, dir_inode_num, &mut dir_inode, &dir_data, edit_start, edit_end,
                            )?;
                            return Ok(removed_inode);
                        }
                    }
                }
            }

            if entry.inode != 0 {
                prev_offset = Some(offset);
            }
            offset += entry.rec_len as usize;
        }

        Err(FsError::NotFound)
    }

    // ========================================================================
    // Symlink Operations
    // ========================================================================

    fn create_symlink_internal(&self, state: &mut Ext2State, parent_inode: u32, name: &str, target: &str) -> Result<(), FsError> {
        let target_bytes = target.as_bytes();
        let inode_num = self.allocate_inode(state, false)?;

        let now = self.current_time();
        let mut inode = Inode {
            type_perms: DEFAULT_SYMLINK_PERMS,
            uid: 0,
            size_lower: target_bytes.len() as u32,
            access_time: now,
            creation_time: now,
            modification_time: now,
            hard_links: 1,
            sectors_used: 0,
            ..Default::default()
        };

        if target_bytes.len() < FAST_SYMLINK_MAX {
            // Fast symlink: store the target across the 15 pointer words —
            // bytes 40..100 of the serialized inode, Linux's exact convention
            // (docs/archive/AKUMA_EXT2_CLEANUP.md §3).
            inode.set_fast_symlink_target(target_bytes);
        } else {
            // Slow symlink: allocate data block(s)
            self.write_inode_data(state, inode_num, &mut inode, target_bytes)?;
        }

        self.write_inode(state, inode_num, &inode)?;
        self.add_dir_entry(state, parent_inode, name, inode_num, FT_SYMLINK)?;
        Ok(())
    }

    // ========================================================================
    // Socket node operations
    // ========================================================================

    /// Allocate and link the inode for an AF_UNIX pathname bind.
    fn create_socket_node_internal(
        &self,
        state: &mut Ext2State,
        parent_inode: u32,
        name: &str,
    ) -> Result<u32, FsError> {
        self.create_special_node_internal(state, parent_inode, name, DEFAULT_SOCKET_PERMS)
    }

    /// Allocate and link a data-less inode of the type in `type_perms` (a socket
    /// node or a FIFO).
    fn create_special_node_internal(
        &self,
        state: &mut Ext2State,
        parent_inode: u32,
        name: &str,
        type_perms: u16,
    ) -> Result<u32, FsError> {
        let inode_num = self.allocate_inode(state, false)?;
        let now = self.current_time();
        let inode = Inode {
            type_perms,
            uid: 0,
            size_lower: 0,
            access_time: now,
            creation_time: now,
            modification_time: now,
            hard_links: 1,
            sectors_used: 0,
            ..Default::default()
        };
        self.write_inode(state, inode_num, &inode)?;
        self.add_dir_entry(state, parent_inode, name, inode_num, dirent_type(type_perms))?;
        Ok(inode_num)
    }

    fn read_symlink_inode(&self, state: &Ext2State, inode_num: u32) -> Result<String, FsError> {
        let inode = self.read_inode(state, inode_num)?;
        if (inode.type_perms & 0xF000) != S_IFLNK {
            return Err(FsError::NotAFile);
        }
        let len = inode.size_lower as usize;
        if inode.sectors_used == 0 && len <= FAST_SYMLINK_MAX {
            // Fast symlink: the target is in the 15 pointer words — bytes
            // 40..100 of the serialized inode, not just `direct_blocks`.
            let buf = inode.fast_symlink_target(len);
            let s = core::str::from_utf8(&buf[..len]).map_err(|_| FsError::IoError)?;
            Ok(String::from(s))
        } else {
            // Slow symlink
            let data = self.read_inode_data(state, &inode)?;
            let s = core::str::from_utf8(&data[..len]).map_err(|_| FsError::IoError)?;
            Ok(String::from(s))
        }
    }

    // ========================================================================
    // Path Resolution
    // ========================================================================

    /// `pub(crate)` for `mod tests`; not reachable outside the crate.
    pub(crate) fn lookup_path(&self, path: &str) -> Result<u32, FsError> {
        // Block for read lock. try_lock + IoError under concurrent writers caused
        // spurious EIO on /tmp (forktest combined_stress): readers starved while
        // another thread held write_state. Orphaned write locks are recovered in
        // read_state / write_state loops.
        let state = self.read_state();
        self.lookup_path_internal(&state, path)
    }

    /// Find one name in a directory without reading the whole directory.
    ///
    /// Scans block by block and stops at the first match. The shape this
    /// replaces read every byte of the directory (`read_inode_data` +
    /// `parse_directory`) per lookup — on the trashcan's `/root` (5.5 MiB of
    /// dirent data, ~145 k entries) that made every `stat`/`open`/`exec` path
    /// resolution pay a full-directory read: 238 ms per `stat`, and a plain
    /// `ls` (which stats entries) could not finish in five minutes.
    ///
    /// Chain-walk parity with [`Self::parse_directory`]: a `rec_len` of 0 ends
    /// the whole scan (the chain is broken), and entries whose inode is 0 are
    /// skipped. Deliberate divergences on corrupt directories: a record whose
    /// `rec_len` overruns its block ends that block's scan here (ext2 dirents
    /// never cross block boundaries, so this only differs on corruption), and
    /// names are compared as bytes rather than after a UTF-8 round-trip, so a
    /// non-UTF-8 on-disk name is now findable — which is what Linux does.
    fn find_in_dir(
        &self,
        state: &Ext2State,
        dir_inode: &Inode,
        component: &str,
    ) -> Result<Option<u32>, FsError> {
        let want = component.as_bytes();
        let size = dir_inode.size_lower as usize;
        let blocks_needed = size.div_ceil(state.block_size);
        for logical in 0..blocks_needed as u32 {
            let Some(phys) = self.get_block_num(state, dir_inode, logical)? else {
                // A hole reads as zeroes: the chain ends (rec_len 0), like
                // `parse_directory` breaking on it.
                return Ok(None);
            };
            self.with_block(state, phys, |b| self.validate_directory_block(state, dir_inode, b))??;
            let found = self.with_block(state, phys, |b| {
                let mut offset = 0usize;
                while offset + DIR_ENTRY_HEADER_SIZE <= b.len() {
                    let inode_num = u32::from_le_bytes([
                        b[offset],
                        b[offset + 1],
                        b[offset + 2],
                        b[offset + 3],
                    ]);
                    let rec_len = u16::from_le_bytes([b[offset + 4], b[offset + 5]]) as usize;
                    if rec_len == 0 {
                        return Scan::Broken;
                    }
                    let name_len = b[offset + 6] as usize;
                    if inode_num != 0
                        && offset + DIR_ENTRY_HEADER_SIZE + name_len <= b.len()
                        && &b[offset + DIR_ENTRY_HEADER_SIZE
                            ..offset + DIR_ENTRY_HEADER_SIZE + name_len]
                            == want
                    {
                        return Scan::Found(inode_num);
                    }
                    offset += rec_len;
                }
                Scan::KeepGoing
            })?;
            match found {
                Scan::Found(inode_num) => return Ok(Some(inode_num)),
                Scan::Broken => return Ok(None),
                Scan::KeepGoing => {}
            }
        }
        Ok(None)
    }

    /// `pub(crate)` for `mod tests`.
    pub(crate) fn lookup_path_internal(&self, state: &Ext2State, path: &str) -> Result<u32, FsError> {
        #[cfg(test)]
        self.counters.path_walks.fetch_add(1, Ordering::Relaxed);
        // `path_components` is an iterator, so this walk allocates nothing —
        // it runs on every path resolution. The empty-path case needs no
        // special handling: zero components means the loop never runs and
        // `ROOT_INODE` falls through, which is what the old explicit
        // `is_empty()` early-return did.
        let mut current_inode = ROOT_INODE;

        for component in path_components(path) {
            let inode = self.read_inode(state, current_inode)?;

            if (inode.type_perms & 0xF000) != S_IFDIR {
                return Err(FsError::NotADirectory);
            }

            match self.find_in_dir(state, &inode, component)? {
                Some(inode_num) => current_inode = inode_num,
                None => return Err(FsError::NotFound),
            }
        }

        Ok(current_inode)
    }

    fn lookup_parent_internal(&self, state: &Ext2State, path: &str) -> Result<(u32, String), FsError> {
        let (parent_path, name) = split_path(path);
        if name.is_empty() {
            return Err(FsError::InvalidPath);
        }
        let parent_path = if parent_path.is_empty() {
            "/"
        } else {
            parent_path
        };
        let parent_inode = self.lookup_path_internal(state, parent_path)?;
        // `lookup_path_internal` proves every component it walks *through* is a
        // directory, but never the last one: for `f/x` with `f` a regular file it
        // returns `f` happily. Every caller then writes a directory entry into the
        // parent, so a file parent was silently turned into a (corrupt) directory
        // (`docs/archive/MKDIR_UNDER_REGULAR_FILE.md`). Linux answers ENOTDIR.
        let parent = self.read_inode(state, parent_inode)?;
        if (parent.type_perms & 0xF000) != S_IFDIR {
            return Err(FsError::NotADirectory);
        }
        Ok((parent_inode, name.to_string()))
    }

    pub fn resolve_inode(&self, path: &str) -> Result<u32, FsError> {
        self.ensure_device_healthy()?;
        self.lookup_path(path)
    }

    /// The `Metadata` view of one inode. Shared by `metadata` (which looks the
    /// number up by path first) and `metadata_by_inode` (which is handed it), so
    /// an fd's `fstat` and a path's `stat` can never disagree about the same file.
    fn metadata_of(&self, state: &Ext2State, inode_num: u32) -> Result<Metadata, FsError> {
        let inode = self.read_inode(state, inode_num)?;
        Ok(Metadata {
            is_dir: (inode.type_perms & 0xF000) == S_IFDIR,
            size: inode.file_size(),
            inode: inode_num as u64,
            mode: inode.type_perms as u32,
            created: Some(inode.creation_time as u64),
            modified: Some(inode.modification_time as u64),
            accessed: Some(inode.access_time as u64),
            // The on-disk count, maintained by link/unlink/mkdir/rmdir. Was
            // `None` (reported as the conventional 1 or 2) until hard links
            // became real — which also made a directory with subdirectories
            // claim to have none, the one value GNU `find`'s leaf optimisation
            // reads.
            links: Some(u32::from(inode.hard_links)),
            uid: inode.owner_uid(),
            gid: inode.owner_gid(),
        })
    }

    pub fn read_at_by_inode(&self, inode_num: u32, offset: usize, buf: &mut [u8]) -> Result<usize, FsError> {
        self.ensure_device_healthy()?;
        if buf.is_empty() {
            return Ok(0);
        }

        let state = self.read_state();
        let inode = self.read_inode(&state, inode_num)?;

        // Same refusal `read_at` makes for a path naming a directory. Until
        // `read(2)` grew a per-fd inode (`KernelFile::inode`) the only callers
        // here were the mmap/exec fill paths, which never name a directory, so
        // the check was merely absent rather than wrong. Now a `read(2)` on a
        // directory fd reaches this function, and without it the caller would
        // get raw dirent bytes instead of `EISDIR`.
        if (inode.type_perms & 0xF000) == S_IFDIR {
            return Err(FsError::NotAFile);
        }

        let file_size = inode.file_size() as usize;
        if offset >= file_size {
            // Diagnostic (2026-08-15 hunt): a demand-fill clamps to `filesz`
            // resolved at mmap time, so `offset > file_size` here means this
            // inode's size is smaller NOW than the caller believed then — an
            // i_size incoherence (file truncated or inode freed+reused under a
            // live mapping), not a normal EOF. The `offset == file_size` case
            // is every ordinary read-at-end and stays silent and uncounted, or
            // this counter would be noise.
            if offset > file_size {
                let prev = E2_READ_AT_EOF.fetch_add(1, Ordering::Relaxed);
                if prev < 32 {
                    akuma_primitives::safe_print!(224,
                        "[E2-EOF] inode={} off={:#x} size_now={:#x} — caller believed the file extended past off\n",
                        inode_num, offset, file_size);
                }
            }
            return Ok(0);
        }

        let block_size = state.block_size;
        let end = core::cmp::min(offset + buf.len(), file_size);
        let first_logical = (offset / block_size) as u32;
        let last_logical = ((end - 1) / block_size) as u32;
        let num_blocks = (last_logical - first_logical + 1) as usize;

        // Resolve all logical->physical block mappings upfront
        let mut phys_blocks = Vec::with_capacity(num_blocks);
        for i in 0..num_blocks {
            phys_blocks.push(self.get_block_num(&state, &inode, first_logical + i as u32)?);
        }

        let mut total_read = 0usize;
        let mut pos = offset;
        let mut block_idx = 0usize;

        while block_idx < num_blocks {
            let offset_in_block = pos % block_size;

            if phys_blocks[block_idx].is_none() {
                let chunk = core::cmp::min(block_size - offset_in_block, end - pos);
                buf[total_read..total_read + chunk].fill(0);
                pos += chunk;
                total_read += chunk;
                block_idx += 1;
                continue;
            }

            let run_start_phys = phys_blocks[block_idx].unwrap();

            // Cache hit: copy this block straight from the cache (the warm self-host
            // path — the toolchain stays resident, so this is a memcpy, no disk I/O).
            {
                let cache = self.block_cache.lock();
                if let Some(data) = cache.get(run_start_phys) {
                    let chunk = core::cmp::min(block_size - offset_in_block, end - pos);
                    buf[total_read..total_read + chunk]
                        .copy_from_slice(&data[offset_in_block..offset_in_block + chunk]);
                    // The snapshot exists only for `[E2C-BAD]` verification (off
                    // by default — see E2_VERIFY_HITS); without it this path
                    // allocates nothing the original did not.
                    let hit_snapshot = if E2_VERIFY_HITS.load(Ordering::Relaxed) {
                        Some(data.to_vec())
                    } else {
                        None
                    };
                    drop(cache);
                    if let Some(snap) = &hit_snapshot {
                        self.verify_cached_block(&state, run_start_phys, snap);
                    }
                    CACHE_HITS.fetch_add(1, Ordering::Relaxed);
                    pos += chunk;
                    total_read += chunk;
                    block_idx += 1;
                    continue;
                }
            }

            // Cache miss: extend a run of physically-contiguous blocks that are ALSO
            // uncached, so one disk read batches only the bytes we actually need.
            // (With no cache compiled in, the cache check is gone and this is the
            // original whole-contiguous-run read.)
            let mut run_len = 1usize;
            while block_idx + run_len < num_blocks {
                match phys_blocks[block_idx + run_len] {
                    Some(next_phys) if next_phys == run_start_phys + run_len as u32 => {
                        {
                            if self.block_cache.lock().get(next_phys).is_some() {
                                break;
                            }
                        }
                        run_len += 1;
                    }
                    _ => break,
                }
            }

            // Single disk read for the entire contiguous run
            let disk_offset = run_start_phys as u64 * block_size as u64;
            let run_bytes = run_len * block_size;
            let mut run_buf = alloc::vec![0u8; run_bytes];
            self.dev.read_bytes(disk_offset, &mut run_buf).map_err(|_| FsError::IoError)?;
            CACHE_MISSES.fetch_add(run_len as u64, Ordering::Relaxed);

            // Copy relevant data from the run into output and populate the cache.
            let mut run_pos = 0usize;
            for _ in 0..run_len {
                let off = if run_pos == 0 { offset_in_block } else { 0 };
                let chunk = core::cmp::min(block_size - off, end - pos);
                buf[total_read..total_read + chunk]
                    .copy_from_slice(&run_buf[run_pos + off..run_pos + off + chunk]);
                {
                    let bn = run_start_phys + (run_pos / block_size) as u32;
                    let mut cache = self.block_cache.lock();
                    let mut flush = self.dev_flush(&state);
                    cache.insert(bn, &run_buf[run_pos..run_pos + block_size], &mut flush)?;
                }
                pos += chunk;
                total_read += chunk;
                run_pos += block_size;
            }

            block_idx += run_len;
        }

        Ok(total_read)
    }

    /// The whole of `write_at` and `append`: resolve (creating if missing),
    /// pick the offset, write, extend the size — under **one** state write
    /// lock. `offset: None` appends at the size read inside that hold, which is
    /// what makes `O_APPEND` atomic against a concurrent appender
    /// (`docs/archive/AKUMA_AMD64_EXT2_CROSS_FILE_CORRUPTION.md` §5).
    /// Returns `(offset written at, bytes written)`.
    fn write_locked(&self, path: &str, offset: Option<usize>, data: &[u8]) -> Result<(usize, usize), FsError> {
        if data.is_empty() {
            return Ok((offset.unwrap_or(0), 0));
        }

        // One write lock for resolve + optional create + data write. Avoids
        // lookup_path (read) failing with IoError while another thread holds write_state.
        let mut state = self.write_state();

        let inode_num = match self.lookup_path_internal(&state, path) {
            Ok(n) => n,
            Err(FsError::NotFound) => {
                let (parent_inode, name) = self.lookup_parent_internal(&state, path)?;
                let inode_num = self.allocate_inode(&mut state, false)?;
                let now = self.current_time();
                let mut inode = Inode {
                    type_perms: DEFAULT_FILE_PERMS,
                    uid: 0,
                    size_lower: 0,
                    access_time: now,
                    creation_time: now,
                    modification_time: now,
                    hard_links: 1,
                    ..Default::default()
                };
                self.write_inode_data(&mut state, inode_num, &mut inode, &[])?;
                self.add_dir_entry(&mut state, parent_inode, &name, inode_num, FT_REG_FILE)?;
                inode_num
            }
            Err(e) => return Err(e),
        };
        self.write_inode_locked(&mut state, inode_num, offset, data)
    }

    /// Write `data` into the file `inode_num` names, by number, under the
    /// state write lock — [`Filesystem::write_at_by_inode`]. Never creates;
    /// works on an unlinked inode whose free is still deferred by a pin, which
    /// is the case it exists for (a shared mapping's write-back after the
    /// name is gone). A free inode is `NotFound`, not a resurrection.
    /// Does a file write on this mount leave its blocks for the flusher ([`DEFERRED_FLUSH`])?
    fn defers_flush(&self) -> bool {
        let on = match self.defer_flush_local.load(Ordering::Relaxed) {
            1 => false,
            2 => true,
            _ => DEFERRED_FLUSH.load(Ordering::Acquire),
        };
        on && !self.journal_writes
    }

    /// Override deferred flushing for this mount only (`None` follows the global knob).
    pub fn set_deferred_flush_local(&self, on: Option<bool>) {
        let v = match on { None => 0, Some(false) => 1, Some(true) => 2 };
        self.defer_flush_local.store(v, Ordering::Relaxed);
    }

    pub fn write_at_by_inode(&self, inode_num: u32, offset: usize, data: &[u8]) -> Result<usize, FsError> {
        self.write_by_inode(inode_num, Some(offset), data).map(|(_, n)| n)
    }

    /// `offset` `None` is `O_APPEND`: the end as of the lock hold the write runs under.
    fn write_by_inode(&self, inode_num: u32, offset: Option<usize>, data: &[u8]) -> Result<(usize, usize), FsError> {
        self.ensure_device_healthy()?;
        self.require_writable()?;
        if data.is_empty() {
            return Ok((offset.unwrap_or(0), 0));
        }
        let mut state = self.write_state();
        let inode = self.read_inode(&state, inode_num)?;
        if inode.type_perms == 0 {
            return Err(FsError::NotFound);
        }
        self.write_inode_locked(&mut state, inode_num, offset, data)
    }

    /// `ftruncate(2)` by inode, for a file that may have no name: Chromium
    /// creates its shared-memory file, unlinks it, and only then sizes it.
    /// Never creates; a free inode is `NotFound`.
    pub fn truncate_by_inode(&self, inode_num: u32, length: u64) -> Result<(), FsError> {
        self.ensure_device_healthy()?;
        self.require_writable()?;
        let mut state = self.write_state();
        if self.read_inode(&state, inode_num)?.type_perms == 0 {
            return Err(FsError::NotFound);
        }
        self.truncate_inode_locked(&mut state, inode_num, length)
    }

    /// `fallocate(2)` by inode — see [`Self::truncate_by_inode`].
    pub fn fallocate_by_inode(&self, inode_num: u32, mode: i32, offset: u64, len: u64) -> Result<(), FsError> {
        self.ensure_device_healthy()?;
        self.require_writable()?;
        if mode != 0 {
            return Err(FsError::NotSupported);
        }
        if len == 0 {
            return Ok(());
        }
        let mut state = self.write_state();
        if self.read_inode(&state, inode_num)?.type_perms == 0 {
            return Err(FsError::NotFound);
        }
        self.fallocate_inode_locked(&mut state, inode_num, offset, len)
    }

    /// The body of `Filesystem::truncate` once the inode is resolved and the
    /// state write lock is held; shared with [`Self::truncate_by_inode`].
    fn truncate_inode_locked(&self, state: &mut Ext2State, inode_num: u32, length: u64) -> Result<(), FsError> {
        let mut inode = self.read_inode(state, inode_num)?;

        // Only allow truncate on regular files
        if inode.type_perms & 0x8000 == 0 {
            return Err(FsError::NotAFile);
        }
        deny_if_text_busy(self.id, inode_num)?;

        let current_size = inode.file_size();
        let block_size = state.block_size as u64;

        // A failure partway leaves the inode describing exactly the blocks the
        // bitmap says it owns: the error path writes the inode back before it
        // returns. Returning with `?` instead — as this did — left blocks the
        // bitmap marked allocated that no inode referenced (an extend) or
        // blocks the bitmap had freed that the inode still pointed at (a
        // shrink): a leak in the first case, and in the second two files
        // sharing a block the moment the allocator reused it.
        let kept_blocks = u32::try_from(current_size.div_ceil(block_size)).unwrap_or(u32::MAX);
        let result: Result<(), FsError> = (|| {
            if length > current_size {
                // **Extend** leaves a hole, as on Linux: a block that does not
                // exist reads as zeros (`read_at`), and a write into it
                // allocates it then. Only a partial last block that *exists*
                // needs work — its bytes past the old EOF must read zero, so
                // they are zeroed in place rather than left as whatever a
                // previous life of the file left there. Allocating and
                // zero-writing every new block cost ~455 ms per MiB on virtio
                // and made each glycin `memfd_create` + `ftruncate` a visible
                // stall (`docs/archive/MEMFD_FTRUNCATE_SPARSE.md`).
                if current_size % block_size != 0 {
                    let block_off = (current_size % block_size) as usize;
                    let logical = (current_size / block_size) as u32;
                    if let Some(blk) = self.get_block_num(state, &inode, logical)? {
                        let mut data = self.read_block(state, blk)?;
                        data[block_off..].fill(0);
                        self.write_block(state, blk, &data)?;
                    }
                }
            } else if length < current_size {
                // **Shrink.** Free what lies wholly past the new EOF, then
                // zero the tail of the block that holds it: the file may grow
                // back over those bytes, and they must read as zeros then.
                let keep = u32::try_from(length.div_ceil(block_size)).unwrap_or(u32::MAX);
                self.free_blocks_from(state, &mut inode, keep)?;
                if length % block_size != 0 {
                    if let Some(blk) = self.get_block_num(state, &inode, keep - 1)? {
                        let off = (length % block_size) as usize;
                        let mut data = self.read_block(state, blk)?;
                        data[off..].fill(0);
                        self.write_block(state, blk, &data)?;
                    }
                }
            }
            Ok(())
        })();

        if let Err(e) = result {
            // Undo an extend's allocations (no-op after a shrink's failure),
            // then publish whatever the inode now holds.
            if length > current_size {
                let _ = self.free_blocks_from(state, &mut inode, kept_blocks);
            }
            let _ = self.write_inode(state, inode_num, &inode);
            let _ = self.flush_meta(state);
            return Err(e);
        }

        inode.set_file_size(length);
        Self::note_large_file(state, length);
        inode.modification_time = self.current_time();
        self.write_inode(state, inode_num, &inode)?;
        // A shrink stages bitmap, group-descriptor and superblock edits that
        // nothing else would push to disk until the next `sync`.
        self.flush_meta(state)?;
        Ok(())
    }

    /// The body of `Filesystem::fallocate` once the inode is resolved and the
    /// state write lock is held; shared with [`Self::fallocate_by_inode`].
    fn fallocate_inode_locked(&self, state: &mut Ext2State, inode_num: u32, offset: u64, len: u64) -> Result<(), FsError> {
        let mut inode = self.read_inode(state, inode_num)?;

        if (inode.type_perms & 0xF000) != S_IFREG {
            return Err(FsError::NotAFile);
        }
        deny_if_text_busy(self.id, inode_num)?;

        let block_size = state.block_size as u64;
        let first_block = offset / block_size;
        let last_block = (offset + len - 1) / block_size;

        for lb in first_block..=last_block {
            // fallocate writes no data — the preallocated blocks must read as zero.
            self.ensure_block(state, &mut inode, lb as u32, true)?;
        }

        let end = offset + len;
        if end > inode.file_size() {
            inode.set_file_size(end);
            Self::note_large_file(state, end);
        }
        inode.modification_time = self.current_time();
        self.write_inode(state, inode_num, &inode)?;
        self.flush_meta(state)?;
        Ok(())
    }

    /// The data half of [`Self::write_locked`], shared with
    /// [`Self::write_at_by_inode`]: the inode is already resolved and the
    /// state write lock is held.
    fn write_inode_locked(
        &self,
        state: &mut Ext2State,
        inode_num: u32,
        offset: Option<usize>,
        data: &[u8],
    ) -> Result<(usize, usize), FsError> {
        let mut inode = self.read_inode(state, inode_num)?;

        if (inode.type_perms & 0xF000) == S_IFDIR {
            return Err(FsError::NotAFile);
        }
        deny_if_text_busy(self.id, inode_num)?;

        // `None` is `O_APPEND`: the offset is the size *as of this lock hold*.
        let offset = offset.unwrap_or_else(|| inode.file_size() as usize);

        let block_size = state.block_size;
        let end = offset + data.len();
        let mut written = 0usize;
        let mut pos = offset;

        while pos < end {
            let logical_block = (pos / block_size) as u32;
            let offset_in_block = pos % block_size;
            let chunk = core::cmp::min(block_size - offset_in_block, end - pos);
            let full_block = offset_in_block == 0 && chunk == block_size;

            // A partial write reads the block back before patching it, so a
            // freshly allocated block there MUST be zeroed first; a full-block
            // write overwrites every byte, so it need not be.
            let phys_block =
                self.ensure_block(state, &mut inode, logical_block, !full_block)?;

            if full_block {
                // Full block write — no need to read first
                let mut block_data = vec![0u8; block_size];
                block_data.copy_from_slice(&data[written..written + chunk]);
                self.write_block(state, phys_block, &block_data)?;
            } else {
                // Partial block — read-modify-write just this one block
                let mut block_data = self.read_block(state, phys_block)?;
                block_data[offset_in_block..offset_in_block + chunk]
                    .copy_from_slice(&data[written..written + chunk]);
                self.write_block(state, phys_block, &block_data)?;
            }

            pos += chunk;
            written += chunk;
        }

        // Update size if we extended the file
        if end as u64 > inode.file_size() {
            inode.set_file_size(end as u64);
            Self::note_large_file(state, end as u64);
        }
        inode.modification_time = self.current_time();
        self.write_inode(state, inode_num, &inode)?;
        // Under the state write lock, after every block above is in the cache: a flusher
        // that took the flag before this store syncs under the same lock and sees them.
        if self.defers_flush() {
            FLUSH_PENDING.store(true, Ordering::Release);
        } else {
            self.flush_meta(state)?;
        }

        Ok((offset, written))
    }
}


// ============================================================================
// Filesystem Trait Implementation
// ============================================================================

impl<B: BlockDevice> Filesystem for Ext2Filesystem<B> {
    fn is_read_only(&self) -> bool {
        self.mode == MountMode::ReadOnly
    }
    fn identity(&self) -> u32 {
        self.id
    }

    fn name(&self) -> &str {
        "ext2"
    }

    /// The inherent [`Ext2Filesystem::abandon_tid`], reachable through
    /// `dyn Filesystem`.
    ///
    /// The forwarding is the point: it is what lets one registry of
    /// `Weak<dyn Filesystem>` sweep every ext2 mount in the system regardless of
    /// which `B` it was built over, which the two kernels do not agree on.
    fn abandon_tid(&self, tid: usize) -> bool {
        Self::abandon_tid(self, tid)
    }

    /// Yes: `Ext2State` is behind a `RecoverableRwLock`, whose whole design is
    /// that release **is** abandon (`docs/archive/AKUMA_EXT2_CLEANUP.md` §4).
    fn needs_tid_reap(&self) -> bool {
        true
    }

    fn read_dir(&self, path: &str) -> Result<Vec<DirEntry>, FsError> {
        self.ensure_device_healthy()?;
        let state = self.read_state();
        let inode_num = self.lookup_path_internal(&state, path)?;
        let inode = self.read_inode(&state, inode_num)?;

        if (inode.type_perms & 0xF000) != S_IFDIR {
            return Err(FsError::NotADirectory);
        }

        let dir_data = self.read_inode_data(&state, &inode)?;
        let raw_entries = self.parse_directory(&dir_data);
        let typed = state.superblock.feature_incompat & INCOMPAT_FILETYPE != 0;

        let entries = raw_entries
            .into_iter()
            .filter(|(inode, name, _)| *inode != 0 && name != "." && name != "..")
            .map(|(inode_num, name, file_type)| {
                // The type byte is a type only on a filesystem with INCOMPAT_FILETYPE, and
                // 0 there is "unknown": either way the inode decides. `DirEntry` has no
                // unknown, so reading 0 as "not a directory" made getdents64 report
                // `.git/refs/heads` as a regular file and git saw no refs at all.
                let ft = if typed { file_type } else { 0 };
                let node = if ft == FT_DIR { None } else { Some(self.read_inode(&state, inode_num)?) };
                let kind = node.as_ref().map(|i| i.type_perms & 0xF000);
                let (is_dir, is_symlink) = match ft {
                    0 => (kind == Some(S_IFDIR), kind == Some(S_IFLNK)),
                    ft => (ft == FT_DIR, ft == FT_SYMLINK),
                };
                let size = if is_dir { 0 } else { node.map_or(0, |i| i.file_size()) };
                Ok(DirEntry { name, is_dir, is_symlink, size })
            })
            .collect::<Result<Vec<_>, FsError>>()?;

        Ok(entries)
    }

    fn read_file(&self, path: &str) -> Result<Vec<u8>, FsError> {
        self.ensure_device_healthy()?;
        let state = self.read_state();
        let inode_num = self.lookup_path_internal(&state, path)?;
        let inode = self.read_inode(&state, inode_num)?;

        if (inode.type_perms & 0xF000) == S_IFDIR {
            return Err(FsError::NotAFile);
        }

        self.read_inode_data(&state, &inode)
    }

    fn write_file(&self, path: &str, data: &[u8]) -> Result<(), FsError> {
        self.ensure_device_healthy()?;
        self.require_writable()?;
        // Resolve and create under one write hold: a lookup made before taking it let two
        // creators of one name both add it.
        let mut state = self.write_state();
        match self.lookup_path_internal(&state, path) {
            Ok(inode_num) => {
                // File exists - truncate and write
                let mut inode = self.read_inode(&state, inode_num)?;

                if (inode.type_perms & 0xF000) == S_IFDIR {
                    return Err(FsError::NotAFile);
                }
                deny_if_text_busy(self.id, inode_num)?;

                self.truncate_inode(&mut state, &mut inode)?;
                self.write_inode_data(&mut state, inode_num, &mut inode, data)?;
                self.flush_meta(&mut state)?;
                Ok(())
            }
            Err(FsError::NotFound) => {
                // Create new file
                let (parent_inode, name) = self.lookup_parent_internal(&state, path)?;

                // Allocate inode
                let inode_num = self.allocate_inode(&mut state, false)?;

                // Initialize inode
                let now = self.current_time();
                let mut inode = Inode {
                    type_perms: DEFAULT_FILE_PERMS,
                    uid: 0,
                    size_lower: 0,
                    access_time: now,
                    creation_time: now,
                    modification_time: now,
                    hard_links: 1,
                    ..Default::default()
                };

                // Write data
                self.write_inode_data(&mut state, inode_num, &mut inode, data)?;

                // Add directory entry
                self.add_dir_entry(&mut state, parent_inode, &name, inode_num, FT_REG_FILE)?;
                self.flush_meta(&mut state)?;

                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    fn read_at(&self, path: &str, offset: usize, buf: &mut [u8]) -> Result<usize, FsError> {
        self.ensure_device_healthy()?;
        if buf.is_empty() {
            return Ok(0);
        }

        let state = self.read_state();
        let inode_num = self.lookup_path_internal(&state, path)?;
        let inode = self.read_inode(&state, inode_num)?;

        if (inode.type_perms & 0xF000) == S_IFDIR {
            return Err(FsError::NotAFile);
        }

        let file_size = inode.file_size() as usize;
        if offset >= file_size {
            return Ok(0);
        }

        let block_size = state.block_size;
        let end = core::cmp::min(offset + buf.len(), file_size);
        let mut total_read = 0usize;
        let mut pos = offset;

        while pos < end {
            let logical_block = (pos / block_size) as u32;
            let offset_in_block = pos % block_size;
            let chunk = core::cmp::min(block_size - offset_in_block, end - pos);

            if let Some(phys_block) = self.get_block_num(&state, &inode, logical_block)? {
                self.with_block(&state, phys_block, |b| {
                    buf[total_read..total_read + chunk]
                        .copy_from_slice(&b[offset_in_block..offset_in_block + chunk]);
                })?;
            } else {
                // Sparse block — fill with zeros
                buf[total_read..total_read + chunk].fill(0);
            }

            pos += chunk;
            total_read += chunk;
        }

        Ok(total_read)
    }

    fn write_at(&self, path: &str, offset: usize, data: &[u8]) -> Result<usize, FsError> {
        self.ensure_device_healthy()?;
        self.require_writable()?;
        self.write_locked(path, Some(offset), data).map(|(_, n)| n)
    }

    /// `O_APPEND`, atomically: the end of file is read under the same state
    /// write lock that the write itself runs under, so two appenders cannot
    /// both pick the same offset. See [`Filesystem::append`].
    fn append(&self, path: &str, data: &[u8]) -> Result<(usize, usize), FsError> {
        self.ensure_device_healthy()?;
        self.require_writable()?;
        self.write_locked(path, None, data)
    }


    fn create_dir(&self, path: &str) -> Result<(), FsError> {
        self.ensure_device_healthy()?;
        self.require_writable()?;
        // The existence check and the add under one write hold (see `link`).
        let mut state = self.write_state();
        if self.lookup_path_internal(&state, path).is_ok() {
            return Err(FsError::AlreadyExists);
        }
        let (parent_inode_num, name) = self.lookup_parent_internal(&state, path)?;

        // Allocate inode
        let inode_num = self.allocate_inode(&mut state, true)?;

        // Initialize directory inode
        let now = self.current_time();
        let mut inode = Inode {
            type_perms: DEFAULT_DIR_PERMS,
            uid: 0,
            size_lower: 0,
            access_time: now,
            creation_time: now,
            modification_time: now,
            hard_links: 2, // . and parent's link
            ..Default::default()
        };

        // Allocate initial block for directory entries
        let block = self.allocate_block(&mut state)?;
        inode.direct_blocks[0] = block;
        inode.size_lower = state.block_size as u32;
        inode.sectors_used = (state.block_size / 512) as u32;

        // Create . and .. entries
        let mut dir_data = vec![0u8; state.block_size];

        // . entry
        let dot_entry = DirEntryRaw {
            inode: inode_num,
            rec_len: 12,
            name_len: 1,
            file_type: stored_dirent_type(&state, FT_DIR),
        };
        dot_entry.serialize(&mut dir_data[0..DIR_ENTRY_HEADER_SIZE]);
        dir_data[DIR_ENTRY_HEADER_SIZE] = b'.';

        // .. entry
        let dotdot_entry = DirEntryRaw {
            inode: parent_inode_num,
            rec_len: (state.block_size - 12) as u16,
            name_len: 2,
            file_type: stored_dirent_type(&state, FT_DIR),
        };
        dotdot_entry.serialize(&mut dir_data[12..12 + DIR_ENTRY_HEADER_SIZE]);
        dir_data[12 + DIR_ENTRY_HEADER_SIZE] = b'.';
        dir_data[12 + DIR_ENTRY_HEADER_SIZE + 1] = b'.';

        self.write_block(&state, block, &dir_data)?;
        self.write_inode(&state, inode_num, &inode)?;

        // Update parent's hard link count
        let mut parent_inode = self.read_inode(&state, parent_inode_num)?;
        parent_inode.hard_links += 1;
        self.write_inode(&state, parent_inode_num, &parent_inode)?;

        // Add entry to parent
        self.add_dir_entry(&mut state, parent_inode_num, &name, inode_num, FT_DIR)?;
        self.flush_meta(&mut state)?;

        Ok(())
    }

    fn remove_file(&self, path: &str) -> Result<(), FsError> {
        self.ensure_device_healthy()?;
        self.require_writable()?;
        // Resolved under the write hold: resolved before it, a rename onto `path` in between
        // made this remove the new entry and drop a link of the old, already freed inode.
        let mut state = self.write_state();
        let inode_num = self.lookup_path_internal(&state, path)?;
        let (parent_inode, name) = self.lookup_parent_internal(&state, path)?;
        let mut inode = self.read_inode(&state, inode_num)?;

        if (inode.type_perms & 0xF000) == S_IFDIR {
            return Err(FsError::NotAFile);
        }

        // Retire anything whose mappings have since gone away. Doing this on the
        // unlink path is what keeps `DEFERRED_FREES` short: a build unlinks
        // constantly, so a deferred inode is normally reclaimed within
        // milliseconds of its last mapping closing.
        self.drain_deferred_frees(&mut state);

        // Remove directory entry
        self.remove_dir_entry(&mut state, parent_inode, &name)?;

        // Decrement hard link count
        inode.hard_links = inode.hard_links.saturating_sub(1);

        if inode.hard_links == 0 {
            self.release_last_link(&mut state, inode_num, &mut inode)?;
        } else {
            self.write_inode(&state, inode_num, &inode)?;
        }

        self.flush_meta(&mut state)?;
        Ok(())
    }

    fn remove_dir(&self, path: &str) -> Result<(), FsError> {
        self.ensure_device_healthy()?;
        self.require_writable()?;
        // Resolved under the write hold, as in `remove_file`.
        let mut state = self.write_state();
        let inode_num = self.lookup_path_internal(&state, path)?;

        if inode_num == ROOT_INODE {
            return Err(FsError::PermissionDenied);
        }

        let (parent_inode_num, name) = self.lookup_parent_internal(&state, path)?;
        let mut inode = self.read_inode(&state, inode_num)?;

        if (inode.type_perms & 0xF000) != S_IFDIR {
            return Err(FsError::NotADirectory);
        }

        // Check if directory is empty (only . and ..)
        let dir_data = self.read_inode_data(&state, &inode)?;
        let entries = self.parse_directory(&dir_data);
        let non_dot_entries: Vec<_> = entries
            .iter()
            .filter(|(_, n, _)| n != "." && n != "..")
            .collect();

        if !non_dot_entries.is_empty() {
            return Err(FsError::DirectoryNotEmpty);
        }

        self.drop_empty_dir(&mut state, parent_inode_num, &name, inode_num, &mut inode)?;
        self.flush_meta(&mut state)?;
        Ok(())
    }

    fn create_symlink(&self, link_path: &str, target: &str) -> Result<(), FsError> {
        self.ensure_device_healthy()?;
        self.require_writable()?;
        let mut state = self.write_state();
        if self.lookup_path_internal(&state, link_path).is_ok() {
            return Err(FsError::AlreadyExists);
        }
        let (parent_inode, name) = self.lookup_parent_internal(&state, link_path)?;
        self.create_symlink_internal(&mut state, parent_inode, &name, target)?;
        self.flush_meta(&mut state)?;
        Ok(())
    }

    fn create_socket_node(&self, path: &str) -> Result<akuma_primitives::InodePin, FsError> {
        self.ensure_device_healthy()?;
        self.require_writable()?;
        let mut state = self.write_state();
        match self.lookup_path_internal(&state, path) {
            Ok(_) => return Err(FsError::AlreadyExists),
            Err(FsError::NotFound) => {}
            Err(e) => return Err(e),
        }
        let (parent_inode, name) = self.lookup_parent_internal(&state, path)?;
        let inode = self.create_socket_node_internal(&mut state, parent_inode, &name)?;
        self.flush_meta(&mut state)?;
        Ok(akuma_primitives::InodePin::new(inode))
    }

    fn lookup_socket_node(&self, path: &str) -> Result<akuma_primitives::InodePin, FsError> {
        self.ensure_device_healthy()?;
        let state = self.read_state();
        let inode = self.lookup_path_internal(&state, path)?;
        if self.read_inode(&state, inode)?.type_perms & 0xF000 != S_IFSOCK {
            return Err(FsError::NotAFile);
        }
        Ok(akuma_primitives::InodePin::new(inode))
    }

    fn create_fifo_node(&self, path: &str) -> Result<(), FsError> {
        self.ensure_device_healthy()?;
        self.require_writable()?;
        let mut state = self.write_state();
        match self.lookup_path_internal(&state, path) {
            Ok(_) => return Err(FsError::AlreadyExists),
            Err(FsError::NotFound) => {}
            Err(e) => return Err(e),
        }
        let (parent_inode, name) = self.lookup_parent_internal(&state, path)?;
        self.create_special_node_internal(&mut state, parent_inode, &name, DEFAULT_FIFO_PERMS)?;
        self.flush_meta(&mut state)
    }

    fn lookup_fifo_node(&self, path: &str) -> Result<akuma_primitives::InodePin, FsError> {
        self.ensure_device_healthy()?;
        let state = self.read_state();
        let inode = self.lookup_path_internal(&state, path)?;
        if self.read_inode(&state, inode)?.type_perms & 0xF000 != S_IFIFO {
            return Err(FsError::NotAFile);
        }
        Ok(akuma_primitives::InodePin::new(inode))
    }

    fn read_symlink(&self, path: &str) -> Result<String, FsError> {
        self.ensure_device_healthy()?;
        let state = self.read_state();
        let inode_num = self.lookup_path_internal(&state, path)?;
        self.read_symlink_inode(&state, inode_num)
    }

    fn is_symlink(&self, path: &str) -> bool {
        if self.dev.is_failed() { return false; }
        let state = self.read_state();
        if let Ok(inode_num) = self.lookup_path_internal(&state, path) {
            if let Ok(inode) = self.read_inode(&state, inode_num) {
                return (inode.type_perms & 0xF000) == S_IFLNK;
            }
        }
        false
    }

    /// `rename(2)`.
    ///
    /// Directories follow Linux's rules since 2026-10-14. Before that a
    /// directory moved to another parent kept its `..` pointing at the old one
    /// and both parents' link counts went stale, and a rename onto a non-empty
    /// directory "succeeded" by dropping the destination's entry — orphaning
    /// everything under it. Now: directory over non-directory is `ENOTDIR`,
    /// the reverse `EISDIR`, over a non-empty directory `ENOTEMPTY`, into its
    /// own subtree `EINVAL`; an empty destination directory is replaced.
    fn rename(&self, old_path: &str, new_path: &str) -> Result<(), FsError> {
        self.ensure_device_healthy()?;
        self.require_writable()?;
        // Both names resolved under the write hold: resolved before it, a concurrent rename
        // of the same source added a second name for an inode the first had already moved.
        let mut state = self.write_state();
        let src_inode_num = self.lookup_path_internal(&state, old_path)?;
        let (src_parent, src_name) = self.lookup_parent_internal(&state, old_path)?;
        let (dst_parent, dst_name) = self.lookup_parent_internal(&state, new_path)?;
        let src_inode = self.read_inode(&state, src_inode_num)?;
        let src_is_dir = (src_inode.type_perms & 0xF000) == S_IFDIR;
        // The entry's type travels with the inode. This was "directory, else
        // regular file", so a renamed symlink or socket came back from
        // `getdents64` as `DT_REG`.
        let ft = dirent_type(src_inode.type_perms);

        if src_is_dir {
            let old = old_path.trim_end_matches('/');
            if new_path.len() > old.len() && new_path.starts_with(old) && new_path.as_bytes()[old.len()] == b'/' {
                return Err(FsError::InvalidPath);
            }
        }

        // Retire anything whose readers have since gone away, for the reason
        // `remove_file` does it: renaming over a destination is an unlink, and a
        // build renames constantly, so this is where the deferral list drains.
        self.drain_deferred_frees(&mut state);

        // If destination exists, remove it first
        if let Ok(dst_inode_num) = self.lookup_path_internal(&state, new_path) {
            // POSIX: if the two names already resolve to the same inode — the
            // same path twice, or two hard links to one file — `rename` does
            // nothing and succeeds. Without this the code below unlinks that
            // single shared inode, drops its last link, frees it, and then
            // re-adds a directory entry pointing at the freed number: `mv a a`
            // destroyed the file and left a dangling entry behind.
            if dst_inode_num == src_inode_num {
                return Ok(());
            }
            let mut dst_inode = self.read_inode(&state, dst_inode_num)?;
            let dst_is_dir = (dst_inode.type_perms & 0xF000) == S_IFDIR;
            match (src_is_dir, dst_is_dir) {
                (true, false) => return Err(FsError::NotADirectory),
                (false, true) => return Err(FsError::NotAFile),
                (true, true) => {
                    if self.dir_has_entries(&state, &dst_inode)? {
                        return Err(FsError::DirectoryNotEmpty);
                    }
                    self.drop_empty_dir(&mut state, dst_parent, &dst_name, dst_inode_num, &mut dst_inode)?;
                }
                (false, false) => {
                    self.remove_dir_entry(&mut state, dst_parent, &dst_name)?;
                    dst_inode.hard_links = dst_inode.hard_links.saturating_sub(1);
                    if dst_inode.hard_links == 0 {
                        self.release_last_link(&mut state, dst_inode_num, &mut dst_inode)?;
                    } else {
                        self.write_inode(&state, dst_inode_num, &dst_inode)?;
                    }
                }
            }
        }

        self.add_dir_entry(&mut state, dst_parent, &dst_name, src_inode_num, ft)?;
        self.remove_dir_entry(&mut state, src_parent, &src_name)?;

        // A directory that changed parent: its `..` names the new parent, and
        // the link each parent's count holds for it moves with it.
        if src_is_dir && src_parent != dst_parent {
            self.remove_dir_entry(&mut state, src_inode_num, "..")?;
            self.add_dir_entry(&mut state, src_inode_num, "..", dst_parent, FT_DIR)?;
            let mut old_parent = self.read_inode(&state, src_parent)?;
            old_parent.hard_links = old_parent.hard_links.saturating_sub(1);
            self.write_inode(&state, src_parent, &old_parent)?;
            let mut new_parent = self.read_inode(&state, dst_parent)?;
            new_parent.hard_links += 1;
            self.write_inode(&state, dst_parent, &new_parent)?;
        }
        self.flush_meta(&mut state)?;

        Ok(())
    }

    /// `link(2)`: another directory entry for `old_path`'s inode.
    ///
    /// Everything under one write hold — the existence check on `new_path`
    /// included. A check made before taking the lock is the race that breaks
    /// `link()` as an exclusive-create primitive (maildir, lock files): two
    /// callers both see "absent", both add an entry, both "win".
    ///
    /// The inode's blocks, its page-cache frames and any deferred free are
    /// keyed by inode number, so the new name shares all of them with no
    /// further bookkeeping; `remove_file` already decrements and frees only at
    /// zero.
    fn link(&self, old_path: &str, new_path: &str) -> Result<(), FsError> {
        self.ensure_device_healthy()?;
        self.require_writable()?;
        let mut state = self.write_state();
        let src = self.lookup_path_internal(&state, old_path)?;
        let mut inode = self.read_inode(&state, src)?;
        if (inode.type_perms & 0xF000) == S_IFDIR {
            return Err(FsError::PermissionDenied);
        }
        if self.lookup_path_internal(&state, new_path).is_ok() {
            return Err(FsError::AlreadyExists);
        }
        if inode.hard_links >= LINK_MAX {
            return Err(FsError::TooManyLinks);
        }
        let (parent, name) = self.lookup_parent_internal(&state, new_path)?;
        self.add_dir_entry(&mut state, parent, &name, src, dirent_type(inode.type_perms))?;
        inode.hard_links += 1;
        inode.creation_time = self.current_time();
        self.write_inode(&state, src, &inode)?;
        self.flush_meta(&mut state)?;
        Ok(())
    }

    fn exists(&self, path: &str) -> bool {
        if self.dev.is_failed() { return false; }
        self.lookup_path(path).is_ok()
    }

    fn metadata(&self, path: &str) -> Result<Metadata, FsError> {
        self.ensure_device_healthy()?;
        let state = self.read_state();
        let inode_num = self.lookup_path_internal(&state, path)?;
        self.metadata_of(&state, inode_num)
    }

    fn metadata_by_inode(&self, inode_num: u32) -> Result<Metadata, FsError> {
        self.ensure_device_healthy()?;
        let state = self.read_state();
        self.metadata_of(&state, inode_num)
    }

    fn chmod(&self, path: &str, mode: u32) -> Result<(), FsError> {
        self.ensure_device_healthy()?;
        self.require_writable()?;
        let state = self.write_state();
        let inode_num = self.lookup_path_internal(&state, path)?;
        let mut inode = self.read_inode(&state, inode_num)?;
        inode.type_perms = (inode.type_perms & 0xF000) | (mode as u16 & 0o7777);
        inode.modification_time = self.current_time();
        self.write_inode(&state, inode_num, &inode)?;
        Ok(())
    }

    /// `chown` backing: the full 32-bit ids, split across the classic 16-bit
    /// fields and `osd2`'s high halves. Bumps the inode change time
    /// (`creation_time` here is ext2's `i_ctime`), not mtime: a change of owner
    /// is not a change of content.
    fn chown(&self, path: &str, uid: Option<u32>, gid: Option<u32>) -> Result<(), FsError> {
        self.ensure_device_healthy()?;
        self.require_writable()?;
        let state = self.write_state();
        let inode_num = self.lookup_path_internal(&state, path)?;
        let mut inode = self.read_inode(&state, inode_num)?;
        if let Some(u) = uid {
            inode.set_owner_uid(u);
        }
        if let Some(g) = gid {
            inode.set_owner_gid(g);
        }
        inode.creation_time = self.current_time();
        self.write_inode(&state, inode_num, &inode)?;
        Ok(())
    }

    /// `utimensat` backing. Modelled on `chmod` directly above — the inode
    /// already carries all three stamps and `write_inode` already persists them,
    /// so this is the plumbing that was missing rather than new capability.
    ///
    /// Deliberately does NOT touch `modification_time` when only `atime_secs` is
    /// given: `chmod` bumps mtime because changing the mode is a change to the
    /// inode, but `touch -a` must leave mtime exactly as it was — that is the
    /// whole point of `UTIME_OMIT`. Times narrow to the on-disk `u32` (ext2 is a
    /// 2038 format); saturating rather than wrapping so a far-future stamp pins
    /// at the maximum instead of silently becoming 1970.
    fn set_times(
        &self,
        path: &str,
        atime_secs: Option<u64>,
        mtime_secs: Option<u64>,
    ) -> Result<(), FsError> {
        self.ensure_device_healthy()?;
        self.require_writable()?;
        if atime_secs.is_none() && mtime_secs.is_none() {
            return Ok(());
        }
        let state = self.write_state();
        let inode_num = self.lookup_path_internal(&state, path)?;
        let mut inode = self.read_inode(&state, inode_num)?;
        if let Some(a) = atime_secs {
            inode.access_time = u32::try_from(a).unwrap_or(u32::MAX);
        }
        if let Some(m) = mtime_secs {
            inode.modification_time = u32::try_from(m).unwrap_or(u32::MAX);
        }
        self.write_inode(&state, inode_num, &inode)?;
        Ok(())
    }

    fn fallocate(&self, path: &str, mode: i32, offset: u64, len: u64) -> Result<(), FsError> {
        self.ensure_device_healthy()?;
        self.require_writable()?;
        if mode != 0 {
            return Err(FsError::NotSupported);
        }
        if len == 0 {
            return Ok(());
        }

        let mut state = self.write_state();
        let inode_num = self.lookup_path_internal(&state, path)?;
        self.fallocate_inode_locked(&mut state, inode_num, offset, len)
    }

    fn truncate(&self, path: &str, length: u64) -> Result<(), FsError> {
        self.ensure_device_healthy()?;
        self.require_writable()?;
        // Extension and shrink are both real now (2026-09-22). The old shape
        // answered `Ok(())` for *extend* — a silent no-op, the exact
        // "accepted and did nothing" failure this tree's own docs call the
        // worst answer a syscall can give — and it was load-bearing for more
        // than bun's shrink: parity-db (`set_len` before every mapping
        // write), SQLite's journals and any `ftruncate`-extended file got
        // success and a zero-byte file. Extension allocates zero blocks up
        // to the new size; shrink keeps the existing free path.
        let mut state = self.write_state();
        let inode_num = self.lookup_path_internal(&state, path)?;
        self.truncate_inode_locked(&mut state, inode_num, length)
    }

    fn stats(&self) -> Result<FsStats, FsError> {
        self.ensure_device_healthy()?;
        // A deferred free whose last pin has gone is free space: finish it
        // first, so `df` after the last `munmap`/`close` shows it.
        if akuma_primitives::inode_pin::unpinned_since(self.deferred.drained_at.load(Ordering::Acquire)) {
            drop(self.write_state());
        }
        let state = self.read_state();
        let total_blocks = state.superblock.total_blocks;
        let unallocated_blocks = state.superblock.unallocated_blocks;

        Ok(FsStats {
            block_size: state.block_size as u32,
            total_blocks: total_blocks as u64,
            free_blocks: unallocated_blocks as u64,
        })
    }

    fn sync(&self) -> Result<(), FsError> {
        self.ensure_device_healthy()?;
        if self.mode == MountMode::ReadOnly { return Ok(()); }
        // Flush any superblock / block-group-descriptor free-count updates that
        // `stage_*` deferred. Every mutating method already flushes its own, so
        // this normally has nothing to do; it is the backstop for unmount and
        // for an explicit `fsync`/`sync` syscall. Data + inode + bitmap blocks
        // are always written through, so there is nothing else to push.
        let mut state = self.write_state();
        self.flush_meta(&mut state)?;
        // The media barrier, after the writes: `flush_meta`'s device writes are
        // *acknowledged* by the adapter, which on USB means "in the drive's
        // volatile cache". Until the device's own `flush` lands, `sync` has
        // promised a durability the stack does not have — the 2026-10-05
        // reboot lost acknowledged renames exactly there (corruption doc §11).
        self.dev.flush().map_err(|_| FsError::IoError)
    }

    fn resolve_inode(&self, path: &str) -> Result<u32, FsError> {
        self.ensure_device_healthy()?;
        self.lookup_path(path)
    }

    fn read_at_by_inode(&self, inode_num: u32, offset: usize, buf: &mut [u8]) -> Result<usize, FsError> {
        self.ensure_device_healthy()?;
        Ext2Filesystem::read_at_by_inode(self, inode_num, offset, buf)
    }

    fn write_at_by_inode(&self, inode_num: u32, offset: usize, data: &[u8]) -> Result<usize, FsError> {
        self.ensure_device_healthy()?;
        Ext2Filesystem::write_at_by_inode(self, inode_num, offset, data)
    }

    fn append_by_inode(&self, inode_num: u32, data: &[u8]) -> Result<(usize, usize), FsError> {
        self.write_by_inode(inode_num, None, data)
    }

    fn truncate_by_inode(&self, inode_num: u32, length: u64) -> Result<(), FsError> {
        self.ensure_device_healthy()?;
        Ext2Filesystem::truncate_by_inode(self, inode_num, length)
    }

    fn fallocate_by_inode(&self, inode_num: u32, mode: i32, offset: u64, len: u64) -> Result<(), FsError> {
        self.ensure_device_healthy()?;
        Ext2Filesystem::fallocate_by_inode(self, inode_num, mode, offset, len)
    }
}

// ============================================================================

#[cfg(all(test, feature = "ext4"))]
mod extent_tests {
    use super::*;

    struct Image(Vec<u8>);
    impl BlockDevice for Image {
        fn read_bytes(&self, offset: u64, dst: &mut [u8]) -> Result<(), ()> {
            let start = usize::try_from(offset).map_err(|_| ())?;
            let end = start.checked_add(dst.len()).ok_or(())?;
            dst.copy_from_slice(self.0.get(start..end).ok_or(())?);
            Ok(())
        }
        fn write_bytes(&self, _: u64, _: &[u8]) -> Result<(), ()> { Err(()) }
    }

    fn header(buf: &mut [u8], entries: u16, max: u16, depth: u16) {
        put_u16(buf, 0, 0xf30a);
        put_u16(buf, 2, entries);
        put_u16(buf, 4, max);
        put_u16(buf, 6, depth);
    }

    #[test]
    fn extent_tree_handles_holes_unwritten_and_corrupt_nodes() {
        let mut image = include_bytes!("../tests/fixtures/test.ext2").to_vec();
        let word = le_u32(&image, 1024 + 96).unwrap() | 0x40;
        put_u32(&mut image, 1024 + 96, word);
        let bs = 1024usize << le_u32(&image, 1024 + 24).unwrap();
        // External leaf with one initialized and one unwritten extent.
        let leaf = &mut image[50 * bs..51 * bs];
        leaf.fill(0);
        header(leaf, 2, ((bs - 12) / 12) as u16, 0);
        put_u32(leaf, 12, 5);
        put_u16(leaf, 16, 3);
        put_u32(leaf, 20, 100);
        put_u32(leaf, 24, 10);
        put_u16(leaf, 28, 0x8002);
        put_u32(leaf, 32, 110);
        let fs = Ext2Filesystem::new_with_options(Image(image), || 0, None, MountMode::ReadOnly).unwrap();
        let state = fs.read_state();
        let mut raw = [0u8; 128];
        put_u32(&mut raw, 32, 0x80000);
        header(&mut raw[40..100], 1, 4, 1);
        put_u32(&mut raw, 52, 5);
        put_u32(&mut raw, 56, 50);
        let inode = Inode::parse(&raw).unwrap();
        assert_eq!(fs.get_block_num(&state, &inode, 4), Ok(None));
        assert_eq!(fs.get_block_num(&state, &inode, 5), Ok(Some(100)));
        assert_eq!(fs.get_block_num(&state, &inode, 7), Ok(Some(102)));
        assert_eq!(fs.get_block_num(&state, &inode, 8), Ok(None));
        assert_eq!(fs.get_block_num(&state, &inode, 10), Ok(None));
        put_u16(&mut raw, 46, 6); // tree depth exceeds the supported format
        assert_eq!(fs.get_block_num(&state, &Inode::parse(&raw).unwrap(), 5), Err(FsError::Corrupt));
        put_u16(&mut raw, 46, 1);
        put_u16(&mut raw, 44, 5); // root capacity exceeds its 60-byte space
        assert_eq!(fs.get_block_num(&state, &Inode::parse(&raw).unwrap(), 5), Err(FsError::Corrupt));
    }

    #[test]
    fn wide_group_descriptors_use_the_recorded_stride_and_reject_high_addresses() {
        let mut image = include_bytes!("../tests/fixtures/test.ext2").to_vec();
        let word = le_u32(&image, 1024 + 96).unwrap() | 0x80;
        put_u32(&mut image, 1024 + 96, word);
        put_u16(&mut image, 1024 + 254, 64);
        put_u32(&mut image, 1024 + 32, 1024);
        // 1 KiB blocks put the descriptor table at block 2.
        let second = 2048 + 64;
        put_u32(&mut image, second + 8, 123);
        let fs = Ext2Filesystem::new_with_options(Image(image.clone()), || 0, None, MountMode::ReadOnly).unwrap();
        assert_eq!(fs.read_bgd(&fs.read_state(), 1).unwrap().inode_table, 123);
        put_u32(&mut image, second + 40, 1);
        let fs = Ext2Filesystem::new_with_options(Image(image), || 0, None, MountMode::ReadOnly).unwrap();
        assert_eq!(fs.read_bgd(&fs.read_state(), 1), Err(FsError::NotSupported));
    }
}
