// This crate is unsafe-free by design and stays that way: `forbid` (not
// `deny`) so no module can opt back in with a local `allow`. Cargo cannot
// host this per-crate — `[lints] workspace = true` and crate-local lints are
// mutually exclusive — so the ban is spelled here.
#![no_std]
#![forbid(unsafe_code)]
//! Shared physical pages for read-only file-backed mappings.
//!
//! # The problem this solves
//!
//! Before this cache, every file-backed demand fault allocated a **private** PMM
//! frame and copied the file bytes into it (`exceptions.rs`, Pass B). Two
//! processes mapping the same page of the same file therefore held two physical
//! copies, filled by two separate `read_at` calls.
//!
//! That is the mechanism behind "`-j4` is slower than `-j1`" on the self-host
//! build. Four concurrent `rustc`s map the same toolchain — `librustc_driver.so`
//! is 295 MB and `rust-lld` 154 MB — so the *same* text pages were replicated
//! four times in RAM and re-read four times from ext2. Physical memory then runs
//! short, `reclaim_clean_file_pages` evicts clean RO file pages, and every
//! eviction buys a fresh disk read on the next touch. More jobs → more copies →
//! more pressure → more eviction → more I/O, a self-reinforcing thrash loop that
//! `-j1` never enters because one copy of the working set fits.
//!
//! Deduplicating on `(inode, file_offset)` collapses all of it at once: one fill,
//! one frame, one I-cache maintenance pass, however many mappers.
//!
//! # Why reusing the CoW refcount is the whole trick
//!
//! `pmm::free_page` already routes through `cow_ref_dec` and declines to free a
//! frame that still has references. So teardown needs **no** new code: process
//! exit, `munmap`, and `try_evict_ro_page` all free shared frames through their
//! existing paths and simply drop a reference instead.
//!
//! The invariant is `refcount = (1 if cached) + (number of mappings)`:
//!
//! - miss  → fill, map (1 mapping), `insert` does one `cow_ref_inc` → 2 ✓
//! - hit   → `cow_ref_inc` per additional mapper → 3, 4, … ✓
//! - unmap → `free_page` → `cow_ref_dec`; never reaches 0 while cached ✓
//! - evict → drop the entry, then `free_page` for the cache's own reference;
//!   frees only if nobody has it mapped, otherwise the last unmapper frees it ✓
//!
//! # Eligibility (deliberately narrow)
//!
//! A page is shareable only when all of the following hold, because each one
//! rules out a class of correctness bug rather than merely being conservative:
//!
//! - **Mapped read-only to EL0** (`AP_RO_ALL`, i.e. `user_flags::RO`/`RX`).
//!   A writable private file mapping would need copy-on-write before sharing;
//!   ELF data segments carrying relocations stay private.
//! - **Fully covered by file data.** A page straddling `filesz` has a zero-fill
//!   tail whose length depends on the *mapping*, not the file, so two mappers can
//!   legitimately disagree about its contents. One page per segment, not worth it.
//! - **Resolved inode** (`inode != 0`). The path-only fallback has no stable
//!   identity to key on.
//!
//! # Invalidation
//!
//! Stale pages here would be a silent miscompile, not a crash: `rustc` mmaps
//! `.rlib`/`.rmeta` files that `cargo` later rewrites, and ext2 reuses inodes.
//! Every mutating VFS entry point therefore calls [`invalidate_inode`]
//! (`vfs::write_at`, `write_file`, `truncate`, `fallocate`,
//! `remove_file`, `rename`) before the mutation lands.

extern crate alloc;

/// Re-exported so `safe_print!` resolves unqualified throughout this crate —
/// the same move `akuma-exec` makes, and what let the moved call sites keep
/// their original spelling. (`tprint!` lives in `src/console.rs` and does not
/// travel; the two differ only in the timestamp prefix.)
pub use akuma_primitives::safe_print;

use akuma_primitives::FileKey;
use akuma_exec::PhysFrame;
use alloc::collections::BTreeMap;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};


/// The kill switch, published by [`init`]. False until then, which is also what
/// keeps the cache inert on a build that never calls it.
static ENABLED: AtomicBool = AtomicBool::new(false);

/// Elastic growth above the base cap, and the free-RAM multiple required to
/// take it. `const`s from `akuma_config` since 2026-09-01 — they were atomics
/// published by [`init`], which is the pattern that crate exists to retire.
const fn inflate_pct() -> usize {
    akuma_config::FPCACHE_INFLATE_PCT
}

const fn inflate_headroom_mult() -> usize {
    akuma_config::FPCACHE_INFLATE_HEADROOM_MULT
}

/// Is the cache switched on **and** initialised? Not a `const`: the kill switch
/// is one, but the caps [`init`] computes from detected RAM are not, and every
/// reader here needs both.
#[inline]
fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Release one reference to `pa`, attributed to `site`.
///
/// This is `src/pmm.rs::free_page_at` inlined: that shim exists only to supply
/// the current tid and convert a `PhysFrame`, neither of which needs `src/`.
fn free_frame(pa: usize, site: akuma_pmm::FreeSite) {
    akuma_pmm::free_page_at(pa, akuma_primitives::preempt::current_tid() as u32, site);
}

/// One cached page.
#[derive(Clone, Copy)]
struct Entry {
    pa: usize,
    /// Whether this frame has had `dc cvau` + `ic ivau` run over it. A page first
    /// cached from a non-exec RO mapping has not, so a later `RX` mapper must do
    /// the maintenance itself and set this (see [`mark_icache_clean`]).
    icache_done: bool,
}

/// `(inode, mount id, page-aligned file offset)` → frame.
///
/// **Inode-major on purpose.** Lookups are exact-key, so their order is free;
/// [`invalidate_inode`] is a *range* scan over one inode across every mount, and
/// only this ordering makes that a `log n + k` walk instead of a full sweep of
/// the table on every `write(2)`.
///
/// The mount id is finding **F-1** of `docs/archive/EXT2_WRITEBACK_DESIGN.md`.
/// This key used to be the inode number alone, but an inode number means nothing
/// without the filesystem that issued it: `mount(2)` can bring up a second ext2
/// over another disk (`MOUNT_IN_NS`), which put both filesystems' numbers in one
/// keyspace — a mapping of inode 12 on `/data` could be handed the cached page of
/// inode 12 on `/`. Silent wrong bytes, in the one cache whose entries become
/// executable text.
///
/// The id comes from the mount table (`akuma_vfs::ResolvedMount::id`), which
/// assigns it and never reuses it. It is deliberately **not** something a
/// `Filesystem` reports about itself: identity that the identified object gets to
/// assert is identity that can be forged into another filesystem's keyspace.
///
/// IRQs are masked around every access for the same reason `FUTEX_WAITERS` masks
/// them: this table is reachable from the BKL-free fault window, and a nested IRQ
/// that hard-spins for the BKL while a peer core holds this lock is the AB-BA
/// shape `docs/reference/subsystems/locking.md` warns about.
static PAGES: akuma_irq_lock::IrqSpinlock<BTreeMap<(u32, u32, usize), Entry>> = akuma_irq_lock::IrqSpinlock::new(BTreeMap::new());

/// Rotating eviction cursor, so successive evictions sweep the keyspace
/// (clock-like) instead of always dropping the numerically lowest inode.
static EVICT_CURSOR: AtomicUsize = AtomicUsize::new(0);

/// Maximum entries **right now**: the base cap, plus the elastic inflation when
/// free RAM can spare it. 0 until [`init`] runs (cache off). Re-derived by
/// [`reassess_cap`]; every reader loads it fresh rather than caching it.
static CAP_PAGES: AtomicUsize = AtomicUsize::new(0);

/// The un-inflated cap, fixed at [`init`] from RAM size. [`reassess_cap`] never
/// takes the effective cap below this — memory pressure below the base is the
/// [`shrink`] hook's job, not the cap's.
static BASE_CAP_PAGES: AtomicUsize = AtomicUsize::new(0);

/// Inserts since the last [`reassess_cap`], so the free-RAM check runs on a
/// coarse cadence instead of per insert. Inserts happen only on a *miss*, so
/// this samples fastest exactly when the cache is under pressure and stops
/// entirely when it is serving hits.
static INSERTS_SINCE_REASSESS: AtomicUsize = AtomicUsize::new(0);

/// Inserts between reassessments. At the ~2.6 K miss/s of a thrashing mmap'd
/// workload that is ~5 checks/s; at a healthy hit rate it is silent.
const REASSESS_EVERY_INSERTS: usize = 512;

pub static HITS: AtomicUsize = AtomicUsize::new(0);
pub static MISSES: AtomicUsize = AtomicUsize::new(0);
pub static EVICTIONS: AtomicUsize = AtomicUsize::new(0);
/// Evictions forced to take a **still-mapped** entry.
///
/// The bounded scan found no unmapped one. Each costs the next mapper a
/// `read_at` while freeing nothing, so
/// this is the number that matters when the cache thrashes — `evict` alone cannot tell
/// a cheap eviction from an expensive one. A high ratio against `evict` means the cache
/// is genuinely too small for the working set, not merely full.
pub static EVICTIONS_MAPPED: AtomicUsize = AtomicUsize::new(0);
pub static INVALIDATIONS: AtomicUsize = AtomicUsize::new(0);

/// Size the cache from total RAM. Called once from `fs::init`.
///
/// This cache is a *deduplicator*, not an extra consumer: an entry whose frame is
/// still mapped costs nothing beyond the map node, since that frame was going to
/// exist anyway. Only entries with zero mappers hold memory that would otherwise
/// be free, which is why the cap can be generous relative to the ext2 block cache.
pub fn init(total_ram_bytes: usize) {
    // `akuma_config::SHARED_FILE_PAGES_ENABLED` (config flag sweep, 2026-11-11):
    // removed. It was a global kill switch read by every kernel's `fs::init`
    // (AArch64, amd64, both tokio kernels) through this one call, born `true`
    // 2026-08-05 and never flipped since. The cache always arms now.
    //
    // `ENABLED` is still an atomic, and still armed here rather than being a
    // `const`: it means "the kill switch is on **and** the caps below are set",
    // and every `enabled()` reader goes on to use them. The two tunables it used
    // to be ordered against are `const`s now, so the window the old comment
    // guarded no longer exists — but the caps are still runtime state.
    ENABLED.store(true, Ordering::Relaxed);
    let divisor = akuma_config::FPCACHE_BASE_RAM_DIVISOR.max(1);
    let base = (total_ram_bytes / divisor) / 4096;
    BASE_CAP_PAGES.store(base, Ordering::Relaxed);
    CAP_PAGES.store(base, Ordering::Relaxed);
    safe_print!(
        160,
        "[fpcache] shared file-page cache enabled, base cap={} pages (+{}% elastic)\n",
        base,
        inflate_pct()
    );
    // Boot is the cheapest moment there will ever be to grant the inflation, so
    // take the first reading now instead of waiting for 512 misses to accumulate.
    reassess_cap();
}

/// Pages the cap may grow by when RAM allows: [`config::FPCACHE_INFLATE_PCT`] of
/// the base cap.
///
/// [`config::FPCACHE_INFLATE_PCT`]: FpcacheConfig::inflate_pct
fn inflation_pages() -> usize {
    BASE_CAP_PAGES
        .load(Ordering::Relaxed)
        .saturating_mul(inflate_pct())
        / 100
}

/// Re-derive the effective cap from current free RAM.
///
/// Grants the inflation while free RAM is at least
/// [`config::FPCACHE_INFLATE_HEADROOM_MULT`]x the inflation, and withdraws it
/// once free RAM falls below the inflation itself. Those are deliberately two
/// different thresholds: a single one would let a workload parked on the line
/// flip the cap on every call.
///
/// Withdrawing the inflation does **not** evict anything by itself — the
/// over-cap trim in [`insert`] is lazy, so an over-cap cache drains one entry
/// per subsequent insert, preferring unmapped victims exactly as it always has.
/// Acute pressure is still [`shrink`]'s job; this only stops the cache *growing*
/// into memory that someone else now needs.
///
/// Cheap enough to call from anywhere: `pmm::free_count` is two relaxed atomic
/// loads (`akuma_pmm::stats`), no lock, so this is safe inside an IRQ-masked
/// region and cannot participate in a lock cycle.
///
/// [`config::FPCACHE_INFLATE_HEADROOM_MULT`]: FpcacheConfig::inflate_headroom_mult
pub fn reassess_cap() {
    if !enabled() {
        return;
    }
    let base = BASE_CAP_PAGES.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    let extra = inflation_pages();
    if extra == 0 {
        CAP_PAGES.store(base, Ordering::Relaxed);
        return;
    }
    let free = akuma_pmm::free_count();
    // Engaged-ness is derived, not stored: the cap already knows whether the
    // inflation is granted, and a second copy could disagree with it. Grow only
    // with the full headroom free, but hold the growth until free RAM drops
    // below the inflation itself — the band between those two is what stops a
    // workload parked on the line toggling the cap on every reassessment.
    let inflated = CAP_PAGES.load(Ordering::Relaxed) > base;
    let want_inflated = akuma_kacho::hysteresis(
        inflated,
        free as u64,
        extra.saturating_mul(inflate_headroom_mult().max(1)) as u64,
        extra as u64,
    );
    if want_inflated != inflated {
        CAP_PAGES.store(if want_inflated { base + extra } else { base }, Ordering::Relaxed);
    }
}

/// Effective cap in pages (diagnostics / `[FPCACHE]` PSTATS line).
pub fn cap() -> usize {
    CAP_PAGES.load(Ordering::Relaxed)
}

/// Is a page mapped with `map_flags` eligible for the shared file-page cache?
///
/// The decision is `akuma_mmap::user_flags::is_shareable_mapping`, which is pure
/// and host-tested; this is the one place that reads the
/// `SHARED_FILE_PAGES_ENABLED` kill switch and hands it over.
///
/// **Why the read is here and not in the predicate.** It used to be the other way
/// round: the function lived in `akuma_exec::memmath` and read the gate itself
/// through an injectable `ExecConfig`, because that injection was the only way to
/// host-test it (`TRIM_FAT_EMBARASSING_DUPLICATIONS.md` §5.11). That coupling is
/// what stranded it in `akuma-exec` when the rest of `memmath` moved down —
/// `akuma-mmap` has an empty `[dependencies]` table and cannot read an
/// `ExecConfig`. Taking the gate as an argument dissolves the problem: the
/// predicate is pure and testable without any injection, the switch is read at
/// the boundary that owns it, and `memmath` is gone
/// (`docs/archive/AKUMA_EXEC_SPLIT_AGAIN.md` §7.4).
///
/// Callers on the fault path should hoist this out of per-page loops —
/// `akuma_exec::runtime::config()` returns the whole ~45-field struct **by
/// value**, which is why `exceptions.rs` evaluates it once per fault rather than
/// up to 512 times.
#[must_use]
pub fn is_shareable_mapping(map_flags: u64) -> bool {
    akuma_exec::mmu::user_flags::is_shareable_mapping(
        map_flags,
        akuma_exec::runtime::config().shared_file_pages_enabled,
    )
}

/// Look up a cached page and take a reference for a new mapper.
///
/// On hit the returned frame is already filled and may be mapped immediately —
/// no allocation, no `read_at`. The caller **must** either map it or hand it to
/// `pmm::free_page` (e.g. when it loses the install race), so the reference this
/// takes is always balanced.
///
/// `want_exec` upgrades the I-cache state: a frame first cached as plain RO data
/// has never been through `ic ivau`, so an `RX` mapper needs to do that before
/// executing from it. Returns `(frame, needs_icache_maintenance)`.
pub fn lookup_and_ref(
    key: FileKey,
    file_off: usize,
    want_exec: bool,
) -> Option<(PhysFrame, bool)> {
    let (mount_id, inode) = key.parts();
    if !enabled() {
        return None;
    }
    let hit = {
        let pages = PAGES.lock();
        let hit = pages.get(&(inode, mount_id, file_off)).copied();
        if let Some(ref h) = hit {
            // Take the mapper's reference while the entry is still present.
            // Every free path (insert-eviction, invalidate_inode, shrink)
            // removes the entry under this same PAGES hold BEFORE dropping the
            // cache's reference, so "entry present" ⇒ the cache still holds a
            // reference ⇒ this inc can never land on a count that already hit
            // zero. Inc'ing after the lock drop raced those paths: dec 1->0
            // freed and poisoned the frame, then the late inc resurrected it
            // and the mapper installed poison as file content (memory.md,
            // "Frame lifecycle" W1). COW_REFCOUNTS is a leaf lock already
            // taken under this hold by insert's eviction scan, so the nesting
            // order is established.
            akuma_pmm::cow_ref_inc(h.pa);
        }
        hit
    }?;
    HITS.fetch_add(1, Ordering::Relaxed);
    Some((PhysFrame::new(hit.pa), want_exec && !hit.icache_done))
}

/// A complete read-ahead window in one tree descent. Only for callers
/// with coherent instruction caches. A gap returns no references, so a
/// mixed window can still use the ordinary per-page path unchanged.
#[cfg(target_arch = "x86_64")]
#[must_use]
pub fn lookup_run_and_ref<const N: usize>(key: FileKey, file_off: usize) -> Option<[PhysFrame; N]> {
    if !enabled() {
        return None;
    }
    const { assert!(N > 0 && N <= 32) };
    let run = {
        let pages = PAGES.lock();
        let run = cached_run::<N>(&pages, key, file_off)?;
        // As in lookup_and_ref, eviction must not slip between lookup
        // and pin. No AS lock, PTE edit or frame disposal under PAGES.
        for frame in &run {
            akuma_pmm::cow_ref_inc(frame.addr);
        }
        run
    };
    HITS.fetch_add(N, Ordering::Relaxed);
    Some(run)
}

#[cfg(any(target_arch = "x86_64", test))]
fn cached_run<const N: usize>(
    pages: &BTreeMap<(u32, u32, usize), Entry>,
    key: FileKey,
    file_off: usize,
) -> Option<[PhysFrame; N]> {
    let (mount, inode) = key.parts();
    let mut entries = pages.range((inode, mount, file_off)..);
    let mut run = [PhysFrame::new(0); N];
    for (i, frame) in run.iter_mut().enumerate() {
        let off = file_off.checked_add(i.checked_mul(akuma_primitives::addr::PAGE_SIZE)?)?;
        let (&k, entry) = entries.next()?;
        if k != (inode, mount, off) {
            return None;
        }
        *frame = PhysFrame::new(entry.pa);
    }
    Some(run)
}

/// Record that `frame` has had I-cache maintenance, so later `RX` mappers can skip it.
pub fn mark_icache_clean(key: FileKey, file_off: usize, frame: PhysFrame) {
    let (mount_id, inode) = key.parts();
    if !enabled() {
        return;
    }
    if let Some(e) = PAGES.lock().get_mut(&(inode, mount_id, file_off))
        && e.pa == frame.addr
    {
        e.icache_done = true;
    }
}

/// Publish a freshly filled frame. Takes the cache's own reference.
///
/// Call this only for a page that satisfies every eligibility rule in the module
/// docs; `frame` must be fully filled (and I-cache-maintained if `icache_done`)
/// *before* publishing, since a peer core can map it the instant it lands.
pub fn insert(key: FileKey, file_off: usize, frame: PhysFrame, icache_done: bool) {
    let (mount_id, inode) = key.parts();
    if !enabled() {
        return;
    }
    // Re-derive the elastic cap on a coarse cadence. Placed before the read
    // below so a freshly granted inflation takes effect on this very insert,
    // and before the `PAGES` lock so it never lengthens that hold.
    if INSERTS_SINCE_REASSESS.fetch_add(1, Ordering::Relaxed) >= REASSESS_EVERY_INSERTS {
        INSERTS_SINCE_REASSESS.store(0, Ordering::Relaxed);
        reassess_cap();
    }
    let cap = CAP_PAGES.load(Ordering::Relaxed);
    if cap == 0 {
        return;
    }
    MISSES.fetch_add(1, Ordering::Relaxed);

    let evicted = (|| {
        let mut pages = PAGES.lock();
        // Lost the race to a peer filling the same page: keep the existing entry
        // so both mappers converge on one frame, and let the caller's frame stay
        // private (it is already correct, just not shared).
        if pages.contains_key(&(inode, mount_id, file_off)) {
            return None;
        }
        pages.insert((inode, mount_id, file_off), Entry { pa: frame.addr, icache_done });
        // The cache's own reference, taken while the entry is being published
        // and only when it actually was. Taking it after this closure left a
        // window where the entry was visible with no cache reference — every
        // mapper could unmap and dec the count to zero, freeing the frame
        // under a live cache entry — and it also ran on the lost-race early
        // return above, leaking one count per race (memory.md, "Frame
        // lifecycle" W2).
        akuma_pmm::cow_ref_inc(frame.addr);

        if pages.len() <= cap {
            return None;
        }
        // Over cap: drop one entry at/after the rotating cursor, wrapping.
        //
        // **Prefer an entry nobody maps.** Evicting a *mapped* page costs a future
        // `read_at` for the next mapper while freeing nothing now — the frame survives
        // on its mappers' references — so a full cache that evicts blindly re-reads its
        // own hot set from disk. That is the thrash `shrink` already avoids with the
        // same `cow_ref_get(pa) <= 1` test ("cached with no mappers"); this path was
        // the one place that skipped it, and it is the path a *full* cache takes on
        // every insert. Measured: builds at 86-155 s with `evict=5337`, against 43-44 s
        // with `evict=147` on the same tree.
        //
        // The scan is bounded (`EVICT_SCAN`), because `cow_ref_get` takes the CoW table
        // lock per candidate and this runs inside the `PAGES` hold with IRQs masked. If
        // no unmapped entry turns up within the window, fall back to the old
        // any-entry-at-the-cursor behaviour rather than growing past cap.
        const EVICT_SCAN: usize = 64;
        let cursor = EVICT_CURSOR.load(Ordering::Relaxed);
        let mut unmapped = None;
        let mut fallback = None;
        // NOTE: the cursor is inert and always has been — `(0, ..)` sorts below
        // every real key (inode 0 is never cached), so the first range is the
        // whole table and the second is empty, and the scan starts at the lowest
        // inode every time rather than sweeping. Preserved verbatim through the
        // key change so this commit alters no eviction behaviour; fixing it is
        // its own change, with its own A/B.
        for (k, v) in pages
            .range((0u32, 0u32, cursor)..)
            .chain(pages.range(..(0u32, 0u32, cursor)))
            .map(|(k, v)| (*k, *v))
            .filter(|(k, _)| *k != (inode, mount_id, file_off))
            .take(EVICT_SCAN)
        {
            if fallback.is_none() {
                fallback = Some((k, v));
            }
            if akuma_pmm::cow_ref_get(v.pa) <= 1 {
                unmapped = Some((k, v));
                break;
            }
        }
        let took_mapped = unmapped.is_none();
        let (vk, ve) = unmapped.or(fallback)?;
        pages.remove(&vk);
        EVICT_CURSOR.store(vk.2.wrapping_add(4096), Ordering::Relaxed);
        Some((ve.pa, took_mapped))
    })();

    if let Some((pa, took_mapped)) = evicted {
        EVICTIONS.fetch_add(1, Ordering::Relaxed);
        if took_mapped {
            EVICTIONS_MAPPED.fetch_add(1, Ordering::Relaxed);
        }
        // Drop the cache's reference. Frees only if nobody still has it mapped;
        // otherwise the last unmapper frees it through the same path.
        free_frame(pa, akuma_pmm::FreeSite::FpcacheEvict);
    }
}

/// Drop every cached page belonging to `inode`, **on every mount**.
///
/// Called from the mutating VFS entry points, and from ext2's inode-freed hook.
///
/// Deliberately id-blind, and that is what keeps identity out of the filesystem
/// layer entirely. The hook fires from inside `Ext2Filesystem::free_inode`, which
/// has no idea which mount it is reached through — and it must not be told,
/// because a filesystem that knows its own cache identity is a filesystem that
/// can name someone else's. Dropping a few extra entries costs a re-read;
/// keeping one stale entry hands a mapper another file's bytes. So this over-
/// invalidates by construction and the hook stays `fn(u32)`.
///
/// Cheap when the inode is absent, which is the common case: build outputs are
/// written far more often than the toolchain images that populate this cache are
/// mapped. The inode-major key ordering is what makes it a range scan rather than
/// a full sweep — see [`PAGES`].
pub fn invalidate_inode(inode: u32) {
    if !enabled() || inode == 0 {
        return;
    }
    let dropped: alloc::vec::Vec<usize> = {
        let mut pages = PAGES.lock();
        let keys: alloc::vec::Vec<(u32, u32, usize)> = pages
            .range((inode, 0u32, 0usize)..=(inode, u32::MAX, usize::MAX))
            .map(|(k, _)| *k)
            .collect();
        keys.iter().filter_map(|k| pages.remove(k).map(|e| e.pa)).collect()
    };
    if dropped.is_empty() {
        return;
    }
    INVALIDATIONS.fetch_add(dropped.len(), Ordering::Relaxed);
    for pa in dropped {
        free_frame(pa, akuma_pmm::FreeSite::FpcacheInvalidate);
    }
}

/// Number of cached pages (diagnostics / `[FPCACHE]` PSTATS line).
#[must_use]
pub fn len() -> usize {
    PAGES.lock().len()
}

/// The key every scan of [`PAGES`] can start from: it sorts below every real one.
const FIRST_KEY: (u32, u32, usize) = (0, 0, 0);

/// Where the next [`shrink`] resumes, so repeated calls sweep the whole table instead of
/// walking the same still-mapped entries at its start every time.
static SHRINK_FROM: akuma_irq_lock::IrqSpinlock<(u32, u32, usize)> = akuma_irq_lock::IrqSpinlock::new(FIRST_KEY);

/// Release up to `want` *unmapped* cached pages back to the PMM under memory
/// pressure. Returns how many it released.
///
/// Without this the cache would pin its frames against `reclaim_clean_file_pages`:
/// that sweep frees a process's mapping, but a frame the cache still references
/// survives, so reclaim would report progress and free nothing. Entries whose
/// frame is still mapped (refcount 2 or more) are skipped: evicting those
/// costs a future re-read without freeing anything now.
///
/// **Allocates nothing**, because it runs when there is no memory: victims are collected in
/// small stack batches. Each [`PAGES`] hold looks at no more than `SCAN` entries, since the hold
/// masks IRQs and the table has several hundred thousand entries on a 16 GiB machine. One call makes
/// at most one lap of the table. It takes only leaf locks (`PAGES`, the CoW counts, the PMM), one after
/// the other or in the order [`insert`] established, so any allocation path outside those may call it.
pub fn shrink(want: usize) -> usize {
    const BATCH: usize = 32;
    const SCAN: usize = 1024;
    if !enabled() || want == 0 {
        return 0;
    }
    let mut lap = len();
    let mut from = *SHRINK_FROM.lock();
    let mut freed = 0;
    while freed < want && lap > 0 {
        let mut victims = [(FIRST_KEY, 0usize); BATCH];
        let mut n = 0;
        let mut seen = 0;
        let mut next = FIRST_KEY;
        {
            let mut pages = PAGES.lock();
            for (k, e) in pages.range(from..) {
                if seen == SCAN.min(lap) || n == BATCH.min(want - freed) {
                    next = *k;
                    break;
                }
                seen += 1;
                // refcount 1 == cached with no mappers: freeing it actually returns memory. A new
                // mapper takes its reference under this same hold, so the count cannot rise before the removal.
                if akuma_pmm::cow_ref_get(e.pa) <= 1 {
                    victims[n] = (*k, e.pa);
                    n += 1;
                }
            }
            for (k, _) in &victims[..n] {
                pages.remove(k);
            }
        }
        for &(_, pa) in &victims[..n] {
            free_frame(pa, akuma_pmm::FreeSite::FpcacheEvict);
        }
        if seen == 0 && from == FIRST_KEY {
            break; // emptied by someone else meanwhile
        }
        freed += n;
        lap = lap.saturating_sub(seen);
        from = next;
    }
    *SHRINK_FROM.lock() = from;
    EVICTIONS.fetch_add(freed, Ordering::Relaxed);
    freed
}

/// One-line summary for the 30 s PSTATS block.
///
/// Writes into the caller's buffer instead of returning a `String` — this runs
/// on the periodic memory-monitor tick and shouldn't need a healthy heap to
/// report itself.
pub fn stats_line(w: &mut dyn core::fmt::Write) {
    let _ = writeln!(
        w,
        "[FPCACHE] entries={}/{} hits={} misses={} evict={} evict_mapped={} inval={}",
        len(),
        cap(),
        HITS.load(Ordering::Relaxed),
        MISSES.load(Ordering::Relaxed),
        EVICTIONS.load(Ordering::Relaxed),
        EVICTIONS_MAPPED.load(Ordering::Relaxed),
        INVALIDATIONS.load(Ordering::Relaxed),
    );
}

#[cfg(test)]
mod run_tests {
    use super::*;

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn missing_tail_pins_nothing_and_complete_run_survives_invalidation() {
        akuma_pmm::register_config(akuma_pmm::PmmConfig {
            cow_ref_ledger: false,
            pmm_uaf_quarantine: false,
            pmm_premature_free_check: false,
        });
        init(1 << 30);
        let key = FileKey::try_from_raw(3, 19).unwrap();
        let frames = [PhysFrame::new(0x3000), PhysFrame::new(0x8000)];
        insert(key, 0, frames[0], false);
        assert!(lookup_run_and_ref::<2>(key, 0).is_none());
        assert_eq!(akuma_pmm::cow_ref_get(frames[0].addr), 2);
        insert(key, 4096, frames[1], false);
        assert_eq!(lookup_run_and_ref(key, 0), Some(frames));
        invalidate_inode(19);
        assert!(lookup_run_and_ref::<2>(key, 0).is_none());
        for frame in frames {
            // The original mapper and the run pin remain after eviction.
            assert_eq!(akuma_pmm::cow_ref_get(frame.addr), 2);
            assert!(!akuma_pmm::cow_ref_dec(frame.addr));
            assert!(akuma_pmm::cow_ref_dec(frame.addr));
        }
    }

    #[test]
    fn run_requires_exact_offsets_and_identity_but_not_contiguous_frames() {
        let key = FileKey::try_from_raw(2, 7).unwrap();
        let mut pages = BTreeMap::new();
        let a = Entry { pa: 0x9000, icache_done: false };
        let b = Entry { pa: 0x3000, icache_done: true };
        pages.insert((7, 2, 4096), a);
        pages.insert((7, 3, 8192), b);
        pages.insert((8, 2, 8192), b);
        assert!(cached_run::<2>(&pages, key, 4096).is_none());
        pages.insert((7, 2, 12288), b);
        assert!(cached_run::<2>(&pages, key, 4096).is_none());
        pages.insert((7, 2, 8192), b);
        assert_eq!(cached_run(&pages, key, 4096), Some([PhysFrame::new(a.pa), PhysFrame::new(b.pa)]));
        pages.insert((7, 2, usize::MAX), a);
        assert!(cached_run::<2>(&pages, key, usize::MAX).is_none());
    }
}

#[cfg(test)]
mod tests;
