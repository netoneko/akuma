//! The ext2 flusher behind `/dev/power` `ext2_flush_ms` (`akuma_ext2::set_deferred_flush`).
//!
//! `0`, the default, keeps every ext2 file write synchronous and no daemon exists. The first
//! non-zero value spawns one daemon; each lap parks for the period and, if a deferred write left
//! dirty blocks since the last lap, runs the same `sync_all_filesystems` as `sync(2)`. Setting
//! `0` again turns deferral off and syncs once from the caller, so nothing stays dirty.
//! `docs/archive/EXT2_SYNC_WRITE_COST.md`.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

static PERIOD_MS: AtomicU32 = AtomicU32::new(0);
static SPAWNED: AtomicBool = AtomicBool::new(false);
/// An idle lap's park while deferral is off (the daemon outlives an `ext2_flush_ms=0`).
const OFF_PARK_MS: u64 = 1000;

/// The current period; `0` = writes flush per call.
#[must_use]
pub fn period_ms() -> u16 {
    PERIOD_MS.load(Ordering::Relaxed) as u16
}

/// Apply `ext2_flush_ms=<ms>`.
pub fn set_period_ms(ms: u16) {
    PERIOD_MS.store(u32::from(ms), Ordering::Release);
    if ms == 0 {
        akuma_ext2::set_deferred_flush(false);
        if akuma_ext2::take_flush_pending() {
            let _ = akuma_vfs_glue::sync_all_filesystems();
        }
        return;
    }
    if !SPAWNED.swap(true, Ordering::AcqRel) && crate::sched::spawn_daemon(flush_daemon).is_none() {
        // No task slot: stay synchronous rather than leave writes nobody flushes.
        SPAWNED.store(false, Ordering::Release);
        PERIOD_MS.store(0, Ordering::Release);
        return;
    }
    akuma_ext2::set_deferred_flush(true);
}

extern "C" fn flush_daemon() -> ! {
    loop {
        let ms = u64::from(PERIOD_MS.load(Ordering::Acquire));
        let park = if ms == 0 { OFF_PARK_MS } else { ms };
        crate::sched::block_until_deadline(crate::net::uptime_us() + park * 1000);
        if akuma_ext2::take_flush_pending() {
            let _ = akuma_vfs_glue::sync_all_filesystems();
        }
    }
}
