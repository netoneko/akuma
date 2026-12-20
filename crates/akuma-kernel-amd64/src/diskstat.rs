//! `/proc/diskstat`: how often the root filesystem asks the NVMe drive for
//! anything, the gaps between, which process asked, and the drive's power
//! setup — the data that decides whether the SSD can sleep
//! (`docs/archive/POWER_EXPERIMENT_YOGA7.md`). The arithmetic and the format are
//! `akuma_power::disk`; this file keeps the statics and reads the clocks.
//!
//! Counted at the `drivers::nvme_*` forwarders, so every request of the root
//! filesystem passes here once, in the issuing thread's context (ext2 writes
//! through), and the pid is the one that caused it. Requests the kernel issues
//! from its own threads show pid 0.
//!
//! The counters and the file exist only with the `power-stats` feature; the
//! APST control (`nvme_apst_ms=`) is always here.

use core::sync::atomic::{AtomicU32, AtomicU8, Ordering};

use akuma_power::disk::PowerState;
#[cfg(feature = "power-stats")]
use akuma_power::disk::{self, Op, Stats, Trace};
#[cfg(feature = "power-stats")]
use spinning_top::Spinlock;

#[cfg(feature = "power-stats")]
static STATS: Stats = Stats::new();
#[cfg(feature = "power-stats")]
static TRACE: Spinlock<Trace> = Spinlock::new(Trace::new());
/// APST as `/dev/power` last set it: idle ms (0 = off, the boot state) and the
/// state it ends in.
static APST_MS: AtomicU32 = AtomicU32::new(0);
static APST_STATE: AtomicU8 = AtomicU8::new(0);

#[cfg(feature = "power-stats")]
/// Count one request. `offset`/`bytes` are the device-window offset and length.
pub fn note(op: Op, offset: u64, bytes: usize) {
    let now = crate::net::uptime_us();
    STATS.note(op, bytes as u64, now);
    let pid = crate::usermode::current_pid();
    TRACE.lock().push(now, pid, op, offset, u32::try_from(bytes).unwrap_or(u32::MAX));
}

/// `/dev/power`'s `nvme_apst_ms=`. `Err` (the write's `EINVAL`) where the
/// drive cannot do it.
pub fn set_apst_ms(ms: u16) -> Result<(), &'static str> {
    let target = crate::drivers::nvme_set_apst(u32::from(ms))?;
    APST_STATE.store(target.unwrap_or(0), Ordering::Relaxed);
    APST_MS.store(if target.is_some() { u32::from(ms) } else { 0 }, Ordering::Relaxed);
    Ok(())
}

/// Can `nvme_apst_ms=<non-zero>` work here? (`/dev/power` validates a batch
/// before applying any of it.)
#[must_use]
pub fn apst_possible() -> bool {
    let mut states = [PowerState::default(); 32];
    crate::drivers::nvme_power_states(&mut states).is_some_and(|(_, apst)| apst)
}

#[cfg(feature = "power-stats")]
/// The renderer registered for `/proc/diskstat`.
pub fn render(out: &mut [u8]) -> usize {
    let snap = STATS.snapshot(crate::net::uptime_us());
    let (hits, misses) = akuma_ext2::cache_stats();
    let (slots_used, slots_cap) = akuma_ext2::cache_occupancy();
    let cache = Some(disk::Cache { hits, misses, slots_used, slots_cap });
    let mut states = [PowerState::default(); 32];
    let power = crate::drivers::nvme_power_states(&mut states).map(|(count, apst_supported)| {
        let ms = APST_MS.load(Ordering::Relaxed);
        (count, apst_supported, (ms != 0).then(|| (ms, APST_STATE.load(Ordering::Relaxed))))
    });
    let power = power.map(|(count, apst_supported, apst)| disk::Power {
        states: &states[..usize::from(count).min(32)],
        apst_supported,
        apst,
    });
    let trace = TRACE.lock();
    disk::render(out, &snap, cache, power, &trace)
}
