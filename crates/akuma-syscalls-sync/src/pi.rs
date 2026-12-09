//! Priority-inheritance futexes (`FUTEX_LOCK_PI`, `FUTEX_TRYLOCK_PI`,
//! `FUTEX_UNLOCK_PI`): the futex-word transitions and the waiter queue.
//!
//! The protocol is futex(2)'s. The word is `0` when the lock is free and the
//! owner's TID otherwise, with [`FUTEX_WAITERS`] set while anyone is queued in
//! the kernel. Userspace takes a free lock with `cmpxchg(0, tid)` and releases
//! an uncontended one with `cmpxchg(tid, 0)`; it enters the kernel only when
//! that fails, and the kernel's changes to the word must therefore be atomic
//! against those user instructions (the glue's compare-and-swap loop applies
//! what this module decides).
//!
//! **Inheritance itself is vacuous on Akuma**: there are no thread priorities to
//! lend, so the "PI" part is the lock protocol and a FIFO hand-off. What matters
//! to programs is that the ops exist: musl's `pthread_mutexattr_setprotocol(
//! PTHREAD_PRIO_INHERIT)` probes `LOCK_PI`/`UNLOCK_PI` and returns the kernel's
//! errno unchanged, and libpulse asserts that answer is `0` or `ENOTSUP` —
//! `ENOSYS` aborted mpv and Chromium's audio service.
//!
//! Not modelled: `FUTEX_OWNER_DIED` hand-over (robust PI mutexes) and `ESRCH`
//! for an owner that no longer exists. A lock whose owner died holding it with
//! waiters queued leaves them queued, as a non-robust mutex would.

use akuma_primitives::errno::negated::{EAGAIN, EDEADLK, EPERM};
use akuma_syscalls_linux::flags::futex as f;

/// Set in the word while the kernel holds waiters for it.
pub const FUTEX_WAITERS: u32 = 0x8000_0000;
/// Set by the kernel when an owner died holding a robust lock (not produced here).
pub const FUTEX_OWNER_DIED: u32 = 0x4000_0000;
/// The owner's TID.
pub const FUTEX_TID_MASK: u32 = 0x3fff_ffff;

/// The absolute uptime deadline of a `FUTEX_LOCK_PI`/`FUTEX_LOCK_PI2` timeout.
///
/// Both are absolute: `LOCK_PI` against `CLOCK_REALTIME` always,
/// `LOCK_PI2` against `CLOCK_MONOTONIC` unless `FUTEX_CLOCK_REALTIME` is set.
/// That is `FUTEX_WAIT_BITSET`'s rule, so the conversion is
/// [`crate::deadline_us`]'s.
#[must_use]
pub fn deadline_us(op: i32, timeout_us: u64, now_us: u64, utc_now_us: Option<u64>) -> u64 {
    let realtime = f::cmd_of(op) == f::FUTEX_LOCK_PI || f::is_realtime(op);
    let as_bitset = f::FUTEX_WAIT_BITSET | if realtime { f::FUTEX_CLOCK_REALTIME } else { 0 };
    crate::deadline_us(as_bitset, timeout_us, now_us, utc_now_us)
}

/// What `FUTEX_LOCK_PI` should do with the word it read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lock {
    /// The lock is free: swap the word for `new` and return 0.
    Acquire { new: u32 },
    /// The caller already owns it: return this errno.
    Fail(u64),
    /// Mark it contended: swap the word for `new`, then queue and wait.
    MarkWaiters { new: u32 },
    /// Already marked: queue and wait.
    Wait,
}

/// Decide `FUTEX_LOCK_PI` for word `w` and caller `me`. `queued` is whether
/// other waiters are queued for this word (an acquirer keeps the waiters bit
/// set for them).
#[must_use]
pub const fn lock(w: u32, me: u32, queued: bool) -> Lock {
    let owner = w & FUTEX_TID_MASK;
    if owner == 0 {
        return Lock::Acquire { new: me | if queued { FUTEX_WAITERS } else { 0 } };
    }
    if owner == me {
        return Lock::Fail(EDEADLK);
    }
    if w & FUTEX_WAITERS == 0 { Lock::MarkWaiters { new: w | FUTEX_WAITERS } } else { Lock::Wait }
}

/// Decide `FUTEX_TRYLOCK_PI`: the word to swap in, or the errno.
pub const fn trylock(w: u32, me: u32, queued: bool) -> Result<u32, u64> {
    match lock(w, me, queued) {
        Lock::Acquire { new } => Ok(new),
        Lock::Fail(e) => Err(e),
        Lock::MarkWaiters { .. } | Lock::Wait => Err(EAGAIN),
    }
}

/// Decide `FUTEX_UNLOCK_PI`: the word to swap in, given the waiter the lock is
/// handed to (`next`, with whether more remain queued behind it), or `EPERM`
/// when the caller does not own the lock.
pub const fn unlock(w: u32, me: u32, next: Option<(u32, bool)>) -> Result<u32, u64> {
    if w & FUTEX_TID_MASK != me {
        return Err(EPERM);
    }
    Ok(match next {
        None => 0,
        Some((tid, more)) => tid | if more { FUTEX_WAITERS } else { 0 },
    })
}

/// One queued `FUTEX_LOCK_PI` caller: the word's key, its TID, and the
/// caller's own handle (what the glue wakes it through).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Slot<K, H> {
    key: K,
    tid: u32,
    handle: H,
    seq: u64,
}

/// The PI waiters of the whole system, at most `N`, in arrival order per key.
///
/// Fixed-size on purpose: no allocation on the contended-lock path. A full
/// table refuses the waiter (the glue answers `EAGAIN`, which musl and glibc
/// treat as "try again").
pub struct PiQueue<K, H, const N: usize> {
    slots: [Option<Slot<K, H>>; N],
    seq: u64,
}

impl<K: Copy + PartialEq, H: Copy, const N: usize> PiQueue<K, H, N> {
    #[must_use]
    pub const fn new() -> Self {
        Self { slots: [None; N], seq: 0 }
    }

    /// Queue `tid` for `key`. `false` when the table is full.
    pub fn push(&mut self, key: K, tid: u32, handle: H) -> bool {
        let Some(free) = self.slots.iter_mut().find(|s| s.is_none()) else { return false };
        self.seq += 1;
        *free = Some(Slot { key, tid, handle, seq: self.seq });
        true
    }

    /// Whether `tid` is still queued for `key` (a waiter that is not has been
    /// handed the lock).
    #[must_use]
    pub fn contains(&self, key: K, tid: u32) -> bool {
        self.slots.iter().flatten().any(|s| s.key == key && s.tid == tid)
    }

    /// Whether anyone is queued for `key`.
    #[must_use]
    pub fn any(&self, key: K) -> bool {
        self.slots.iter().flatten().any(|s| s.key == key)
    }

    fn first(&self, key: K) -> Option<usize> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.filter(|s| s.key == key).map(|s| (i, s.seq)))
            .min_by_key(|&(_, seq)| seq)
            .map(|(i, _)| i)
    }

    /// The longest-waiting caller for `key` and whether others wait behind it:
    /// the `next` that [`unlock`] takes. Read before the word is swapped, so a
    /// failed swap leaves the queue as it was.
    #[must_use]
    pub fn peek(&self, key: K) -> Option<(u32, bool)> {
        let i = self.first(key)?;
        let tid = self.slots[i]?.tid;
        let more = self.slots.iter().enumerate().any(|(j, s)| j != i && s.is_some_and(|s| s.key == key));
        Some((tid, more))
    }

    /// Take the longest-waiting caller for `key`: its TID, its handle, and
    /// whether others remain queued behind it.
    pub fn pop(&mut self, key: K) -> Option<(u32, H, bool)> {
        let s = self.slots[self.first(key)?].take()?;
        Some((s.tid, s.handle, self.any(key)))
    }

    /// Drop `tid` from `key`'s queue (it timed out or was interrupted). `true`
    /// if it was there; `false` means it was handed the lock meanwhile.
    pub fn remove(&mut self, key: K, tid: u32) -> bool {
        match self.slots.iter_mut().find(|s| s.is_some_and(|s| s.key == key && s.tid == tid)) {
            Some(s) => {
                *s = None;
                true
            }
            None => false,
        }
    }

    /// Drop `tid` from every queue (the thread is gone).
    pub fn purge(&mut self, tid: u32) {
        for s in &mut self.slots {
            if s.is_some_and(|s| s.tid == tid) {
                *s = None;
            }
        }
    }
}

impl<K: Copy + PartialEq, H: Copy, const N: usize> Default for PiQueue<K, H, N> {
    fn default() -> Self {
        Self::new()
    }
}
