//! A NIC that is two frame queues: [`ExternalDevice::Queued`](crate::ExternalDevice).
//!
//! For a link whose driver runs on its own schedule rather than inside
//! `iface.poll()` — the amd64 wifi station (`crates/akuma-kernel-amd64/src/rtw89_sta.rs`) is the
//! first: it owns the radio from its own daemon, joins, handshakes, and only
//! then has Ethernet frames to give. Coupling that driver to this crate would
//! drag the card into the network stack; instead the two meet at a
//! [`FrameQueues`]:
//!
//! - the driver [`deliver`](FrameQueues::deliver)s each received frame (as
//!   Ethernet: destination, source, ethertype, payload) and drains
//!   [`next_transmit`](FrameQueues::next_transmit) for what the stack sent;
//! - the stack sees an ordinary device — [`QueuedDevice`] takes from the
//!   receive queue and puts into the transmit queue.
//!
//! # No spinning
//!
//! Neither side waits unboundedly. The queues sit between two threads that
//! may share one core (`nosmp` on the metal), and a thread spinning on a lock
//! its preempted holder cannot release until the spinner yields is a hang. So
//! each side retries a lock a bounded number of times ([`BRIEF_TRIES`], a few
//! microseconds) and then gives up: a contended push drops the frame (counted),
//! a contended pop answers "nothing yet". The bound matters on SMP, where the
//! two threads really do run at once and a holder on another core releases
//! within a frame copy: a single `try_lock` turned every such collision into a
//! drop (the yoga7's first all-cores boot, 2026-11-30).
//!
//! # A full transmit queue is "wait", not a loss
//!
//! TCP hands over a whole window in one poll, more than the queue holds, and a frame dropped here costs a
//! retransmission: with a 512 KiB send buffer an upload fell from 8 to 0.4 MB/s. So [`QueuedDevice::has_room`] refuses
//! the stack a transmit token near the top, the frames stay in the sockets' buffers, and the driver, once it has made
//! room, sees [`FrameQueues::take_refused`] and wakes the stack. A driver that takes nothing for [`STUCK_US`] is not
//! waited for: tokens are for loopback too, which has to work while a radio does not.
//!
//! # Link changes
//!
//! A link that joins and drops (wifi) tells the stack through an atomic
//! **generation**: the driver calls [`FrameQueues::link_changed`] when the
//! link comes up or goes away, and the stack's poll loop, which reads
//! [`ExternalDevice::link_generation`](crate::ExternalDevice::link_generation)
//! every lap, restarts DHCP when it moves — so a join gets an address at once
//! instead of after the client's backoff, and a rejoin (perhaps to another
//! network) never keeps a stale lease. No callback: the driver never runs the
//! stack's code, so no lock order between them exists to get wrong.
//!
//! No allocation: fixed slots of [`FRAME_MAX`] bytes, [`MAX_SLOTS`] per
//! direction in the `static`, of which [`FrameQueues::set_capacity`] (the
//! `wifiq=` boot parameter) uses the first [`DEFAULT_SLOTS`] unless told
//! otherwise.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

#[cfg(feature = "smoltcp")]
use smoltcp::phy::DeviceCapabilities;
#[cfg(feature = "smoltcp")]
use smoltcp::time::Instant;
use spinning_top::Spinlock;

/// Bytes per frame slot: an Ethernet frame of MTU 1500 (1514), rounded up.
pub const FRAME_MAX: usize = 1536;
/// Frames a queue can be set to hold, per direction: what the `static` is
/// sized for (2 x 256 x 1536 B = 768 KiB per link).
pub const MAX_SLOTS: usize = 256;

/// Frames queued per direction unless [`FrameQueues::set_capacity`] says otherwise.
///
/// One TCP window arrives faster than the stack's poll drains 16, the old
/// fixed size (`docs/archive/WIFI_QUEUE_SIZES.md`).
pub const DEFAULT_SLOTS: usize = 128;

/// How long a full transmit queue may go without the driver taking a frame before the stack stops waiting for it.
#[cfg(feature = "smoltcp")]
const STUCK_US: i64 = 50_000;

/// Attempts at a contended queue lock before giving up.
///
/// Long enough for a holder on another core to finish copying one frame, short
/// enough that a holder preempted on this core costs microseconds, not a hang.
pub const BRIEF_TRIES: u32 = 1024;

/// `l`, if it can be had within [`BRIEF_TRIES`] attempts.
fn brief<T>(l: &Spinlock<T>) -> Option<spinning_top::guard::SpinlockGuard<'_, T>> {
    for _ in 0..BRIEF_TRIES {
        if let Some(g) = l.try_lock() {
            return Some(g);
        }
        core::hint::spin_loop();
    }
    None
}

/// A FIFO of up to `cap` (at most [`MAX_SLOTS`]) frames.
struct Ring {
    buf: [[u8; FRAME_MAX]; MAX_SLOTS],
    len: [u16; MAX_SLOTS],
    head: usize,
    count: usize,
    cap: usize,
}

impl Ring {
    // Only ever evaluated to initialise a `static` (`FrameQueues::new` is
    // `const`), never built on a stack at run time.
    #[allow(clippy::large_stack_arrays, clippy::large_stack_frames)]
    const fn new() -> Self {
        Self { buf: [[0; FRAME_MAX]; MAX_SLOTS], len: [0; MAX_SLOTS], head: 0, count: 0, cap: DEFAULT_SLOTS }
    }

    fn push(&mut self, f: &[u8]) -> bool {
        if self.count >= self.cap || f.len() > FRAME_MAX {
            return false;
        }
        let at = (self.head + self.count) % self.cap;
        self.buf[at][..f.len()].copy_from_slice(f);
        self.len[at] = f.len() as u16;
        self.count += 1;
        true
    }

    fn pop(&mut self, out: &mut [u8]) -> Option<usize> {
        if self.count == 0 {
            return None;
        }
        let n = usize::from(self.len[self.head]).min(out.len());
        out[..n].copy_from_slice(&self.buf[self.head][..n]);
        self.head = (self.head + 1) % self.cap;
        self.count -= 1;
        Some(n)
    }
}

/// The meeting point of a driver and the stack. One `static` per link.
pub struct FrameQueues {
    rx: Spinlock<Ring>,
    tx: Spinlock<Ring>,
    mac: Spinlock<[u8; 6]>,
    /// Bumped on every link up/down ([`FrameQueues::link_changed`]).
    link_gen: AtomicU32,
    /// Rung after the stack queues a frame ([`FrameQueues::on_transmit`]):
    /// the driver runs on its own schedule, and a frame left for its next
    /// timed lap waits as long as that lap is away.
    ///
    /// **Never rung where the frame is queued.** That is inside the stack's
    /// `NETWORK` critical section with preemption off, and waking another
    /// thread from there wedged ryzen whole (2026-10-06: console, sshd and the
    /// link all stopped; the watchdog saw ticks, so nothing reset it). The
    /// queue only sets [`FrameQueues::tx_pending`]; the stack calls
    /// [`ring_deferred`] once the lock is released.
    tx_doorbell: Spinlock<Option<fn()>>,
    tx_pending: AtomicBool,
    /// Frames dropped because a queue was full or busy.
    pub rx_dropped: AtomicU32,
    pub tx_dropped: AtomicU32,
    /// Frames in the transmit queue, and how often the driver has taken one; readable without its lock.
    tx_count: AtomicUsize,
    tx_taken: AtomicU32,
    /// The stack was refused a token since [`FrameQueues::take_refused`].
    tx_refused: AtomicBool,
    /// [`FrameQueues::capacity`], readable without a queue lock (the "no
    /// spinning" rule: the driver asks it every lap).
    cap: AtomicUsize,
}

impl FrameQueues {
    /// For a `static` only: the queues are 768 KiB, so there is no `Default`
    /// and a run-time call would put them on a stack.
    #[must_use]
    #[allow(clippy::new_without_default, clippy::large_stack_frames)]
    pub const fn new() -> Self {
        Self {
            rx: Spinlock::new(Ring::new()),
            tx: Spinlock::new(Ring::new()),
            mac: Spinlock::new([0; 6]),
            link_gen: AtomicU32::new(0),
            tx_doorbell: Spinlock::new(None),
            tx_pending: AtomicBool::new(false),
            rx_dropped: AtomicU32::new(0),
            tx_dropped: AtomicU32::new(0),
            tx_count: AtomicUsize::new(0),
            tx_taken: AtomicU32::new(0),
            tx_refused: AtomicBool::new(false),
            cap: AtomicUsize::new(DEFAULT_SLOTS),
        }
    }

    /// Hold `n` frames per direction (clamped to `1..=MAX_SLOTS`). Meant for
    /// boot, before the link carries traffic: frames already queued are
    /// dropped, because a FIFO cannot change its modulus under them.
    pub fn set_capacity(&self, n: usize) {
        let n = n.clamp(1, MAX_SLOTS);
        for ring in [&self.rx, &self.tx] {
            let mut r = ring.lock();
            r.cap = n;
            r.head = 0;
            r.count = 0;
        }
        self.tx_count.store(0, Ordering::Relaxed);
        self.cap.store(n, Ordering::Relaxed);
    }

    /// Frames each direction holds.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.cap.load(Ordering::Relaxed)
    }

    /// The link's MAC, before the stack is built on it.
    pub fn set_mac(&self, mac: [u8; 6]) {
        *self.mac.lock() = mac;
    }

    /// Driver side: `ring` is called after the stack has queued frames —
    /// typically a wake of the driver's thread — from [`ring_deferred`], with
    /// no lock of the stack's held. This also makes `self` the queues
    /// [`ring_deferred`] looks at.
    pub fn on_transmit(&'static self, ring: fn()) {
        *self.tx_doorbell.lock() = Some(ring);
        *ACTIVE.lock() = Some(self);
    }

    /// Ring the doorbell if frames were queued since it last rang.
    pub fn ring_if_pending(&self) {
        if self.tx_pending.swap(false, Ordering::AcqRel) {
            let ring = self.tx_doorbell.try_lock().and_then(|d| *d);
            if let Some(ring) = ring {
                ring();
            }
        }
    }

    /// Driver side: the link came up or went away. The stack restarts DHCP
    /// on its next poll.
    pub fn link_changed(&self) {
        self.link_gen.fetch_add(1, Ordering::Release);
    }

    /// The link generation: moves on every [`FrameQueues::link_changed`].
    #[must_use]
    pub fn link_generation(&self) -> u32 {
        self.link_gen.load(Ordering::Acquire)
    }

    /// Driver side: hand a received Ethernet frame to the stack. `false` if
    /// it was dropped (queue full or busy, or longer than [`FRAME_MAX`]).
    pub fn deliver(&self, frame: &[u8]) -> bool {
        let ok = brief(&self.rx).is_some_and(|mut r| r.push(frame));
        if !ok {
            self.rx_dropped.fetch_add(1, Ordering::Relaxed);
        }
        ok
    }

    /// Driver side: the next Ethernet frame the stack sent, into `out`.
    pub fn next_transmit(&self, out: &mut [u8]) -> Option<usize> {
        let mut tx = brief(&self.tx)?;
        let n = tx.pop(out)?;
        self.tx_count.store(tx.count, Ordering::Relaxed);
        self.tx_taken.fetch_add(1, Ordering::Relaxed);
        Some(n)
    }

    /// Driver side, after draining: whether the stack was refused room since the last call, and so waits for a wake.
    #[must_use]
    pub fn take_refused(&self) -> bool {
        self.tx_refused.swap(false, Ordering::AcqRel)
    }

    /// Driver side: forget every queued transmit (the link went down).
    pub fn flush_transmit(&self) {
        if let Some(mut t) = brief(&self.tx) {
            t.head = 0;
            t.count = 0;
            self.tx_count.store(0, Ordering::Relaxed);
        }
    }
}

/// The queues whose driver registered a doorbell ([`FrameQueues::on_transmit`]).
static ACTIVE: Spinlock<Option<&'static FrameQueues>> = Spinlock::new(None);

/// Stack side: ring the registered driver's doorbell if the stack queued
/// frames for it. Call with no stack lock held — `smoltcp_net::poll` does,
/// right after releasing `NETWORK`.
pub fn ring_deferred() {
    let q = ACTIVE.try_lock().and_then(|a| *a);
    if let Some(q) = q {
        q.ring_if_pending();
    }
}

/// The stack's side of a [`FrameQueues`].
#[cfg(feature = "smoltcp")]
pub struct QueuedDevice {
    q: &'static FrameQueues,
    tx_scratch: [u8; FRAME_MAX],
    /// [`FrameQueues::tx_taken`] as last seen, and when the queue last had room or had moved.
    taken_seen: u32,
    moved_us: i64,
}

#[cfg(feature = "smoltcp")]
impl QueuedDevice {
    #[must_use]
    pub const fn new(q: &'static FrameQueues) -> Self {
        Self { q, tx_scratch: [0; FRAME_MAX], taken_seen: 0, moved_us: 0 }
    }

    #[must_use]
    pub fn mac_address(&self) -> [u8; 6] {
        *self.q.mac.lock()
    }

    #[must_use]
    pub fn link_generation(&self) -> u32 {
        self.q.link_generation()
    }

    #[allow(clippy::unused_self)] // the same shape as every other device's
    pub(crate) fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.max_transmission_unit = 1514;
        caps
    }

    /// Whether the stack may have a transmit token: not while three quarters of the queue are taken (the rest is for
    /// the replies that come with a received frame), unless the driver is stuck.
    pub(crate) fn has_room(&mut self, now: Instant) -> bool {
        let now = now.total_micros();
        let taken = self.q.tx_taken.load(Ordering::Relaxed);
        let room = self.q.tx_count.load(Ordering::Relaxed) < self.q.capacity().div_ceil(4) * 3;
        if room || taken != self.taken_seen {
            self.taken_seen = taken;
            self.moved_us = now;
        }
        if room || now - self.moved_us > STUCK_US {
            return true;
        }
        self.q.tx_refused.store(true, Ordering::Release);
        false
    }

    /// The next received frame, copied into the caller's `scratch`.
    pub(crate) fn take_rx_frame<'s>(&self, scratch: &'s mut [u8]) -> Option<crate::device::RxFrame<'s>> {
        let n = brief(&self.q.rx)?.pop(scratch)?;
        Some(crate::device::RxFrame::Scratch(&scratch[..n]))
    }

    pub(crate) fn emit_frame<R>(
        &mut self,
        len: usize,
        fill: impl FnOnce(&mut [u8]) -> R,
        divert: impl FnOnce(&[u8]) -> bool,
    ) -> R {
        let end = len.min(FRAME_MAX);
        let res = fill(&mut self.tx_scratch[..end]);
        if divert(&self.tx_scratch[..end]) {
            return res;
        }
        let ok = brief(&self.q.tx).is_some_and(|mut t| {
            let ok = t.push(&self.tx_scratch[..end]);
            self.q.tx_count.store(t.count, Ordering::Relaxed);
            ok
        });
        if ok {
            // Rung later, outside the stack's lock (`ring_deferred`).
            self.q.tx_pending.store(true, Ordering::Release);
        } else {
            self.q.tx_dropped.fetch_add(1, Ordering::Relaxed);
        }
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static Q: FrameQueues = FrameQueues::new();

    #[test]
    fn a_full_queue_refuses_until_the_driver_moves_or_is_stuck() {
        static FULL: FrameQueues = FrameQueues::new();
        let q: &'static FrameQueues = &FULL;
        q.set_capacity(8);
        let mut dev = QueuedDevice::new(q);
        let at = Instant::from_micros;
        for _ in 0..6 {
            assert!(dev.has_room(at(1_000_000)));
            dev.emit_frame(60, |_| (), |_| false);
        }
        assert!(!dev.has_room(at(1_000_100)), "6 of 8 taken");
        assert!(!dev.has_room(at(1_000_000 + STUCK_US)));
        assert!(q.take_refused() && !q.take_refused());
        let mut out = [0; FRAME_MAX];
        assert_eq!(q.next_transmit(&mut out), Some(60));
        assert!(dev.has_room(at(1_100_000)));
        dev.emit_frame(60, |_| (), |_| false);
        assert!(!dev.has_room(at(1_100_010)), "full again, and the driver moved just now");
        assert!(dev.has_room(at(1_100_020 + STUCK_US)), "nothing taken for longer: a stuck driver is not waited for");
        assert_eq!(q.tx_dropped.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn frames_cross_in_order_and_a_full_queue_drops() {
        static FULL: FrameQueues = FrameQueues::new();
        let q: &'static FrameQueues = &FULL;
        assert_eq!(q.capacity(), DEFAULT_SLOTS);
        let mut dev = QueuedDevice::new(q);
        let mut scratch = [0u8; crate::device::RX_SCRATCH];
        assert!(dev.take_rx_frame(&mut scratch).is_none());
        for i in 0..DEFAULT_SLOTS {
            assert!(q.deliver(&[i as u8; 60]));
        }
        assert!(!q.deliver(&[0xff; 60]), "a full queue refuses");
        assert_eq!(q.rx_dropped.load(Ordering::Relaxed), 1);
        for i in 0..DEFAULT_SLOTS {
            let frame = dev.take_rx_frame(&mut scratch).unwrap();
            let f = frame.bytes();
            assert_eq!((f.len(), f[0]), (60, i as u8));
        }
        assert!(dev.take_rx_frame(&mut scratch).is_none());

        dev.emit_frame(100, |b| b.fill(7), |_| false);
        dev.emit_frame(10, |b| b.fill(8), |_| true); // diverted: never queued
        let mut out = [0u8; FRAME_MAX];
        assert_eq!(q.next_transmit(&mut out), Some(100));
        assert_eq!(out[99], 7);
        assert_eq!(q.next_transmit(&mut out), None);
    }

    #[test]
    fn the_capacity_is_set_at_boot_and_clamped() {
        static C: FrameQueues = FrameQueues::new();
        let mut out = [0u8; FRAME_MAX];
        assert!(C.deliver(&[1; 60]));
        C.set_capacity(3);
        assert_eq!(C.capacity(), 3);
        let dev = QueuedDevice::new(&C);
        let mut scratch = [0u8; crate::device::RX_SCRATCH];
        assert!(dev.take_rx_frame(&mut scratch).is_none(), "resizing empties the queue");
        // Wrap the FIFO a few times at the new modulus.
        for round in 0..5u8 {
            for i in 0..3u8 {
                assert!(C.deliver(&[round * 10 + i; 60]));
            }
            assert!(!C.deliver(&[0xff; 60]));
            for i in 0..3u8 {
                assert_eq!(dev.take_rx_frame(&mut scratch).unwrap().bytes()[0], round * 10 + i);
            }
        }
        assert_eq!(C.next_transmit(&mut out), None);
        C.set_capacity(0);
        assert_eq!(C.capacity(), 1);
        C.set_capacity(1_000_000);
        assert_eq!(C.capacity(), MAX_SLOTS);
    }

    #[test]
    fn a_busy_queue_never_blocks_either_side() {
        Q.set_mac([2, 0, 0, 0, 0, 9]);
        let held = Q.rx.lock();
        assert!(!Q.deliver(&[1; 60]), "busy: dropped, not waited for");
        drop(held);
        let mut dev = QueuedDevice::new(&Q);
        assert_eq!(dev.mac_address(), [2, 0, 0, 0, 0, 9]);
        let held = Q.tx.lock();
        dev.emit_frame(60, |b| b.fill(1), |_| false);
        drop(held);
        assert_eq!(Q.tx_dropped.load(Ordering::Relaxed), 1);
        let mut out = [0u8; FRAME_MAX];
        assert_eq!(Q.next_transmit(&mut out), None);
    }

    #[test]
    fn the_doorbell_rings_after_the_lock_once_for_all_queued_frames() {
        use core::sync::atomic::AtomicU32;
        static RUNG: AtomicU32 = AtomicU32::new(0);
        fn ring() {
            RUNG.fetch_add(1, Ordering::Relaxed);
        }
        static OWN0: FrameQueues = FrameQueues::new();
        let q: &'static FrameQueues = &OWN0;
        q.on_transmit(ring);
        let mut dev = QueuedDevice::new(q);
        dev.emit_frame(60, |b| b.fill(1), |_| false);
        dev.emit_frame(60, |b| b.fill(2), |_| false);
        dev.emit_frame(60, |b| b.fill(3), |_| true); // diverted: no frame
        // Nothing rings where frames are queued (inside the stack's lock)...
        assert_eq!(RUNG.load(Ordering::Relaxed), 0);
        // ...but once, after, for everything queued.
        q.ring_if_pending();
        q.ring_if_pending();
        assert_eq!(RUNG.load(Ordering::Relaxed), 1);
        dev.emit_frame(60, |b| b.fill(4), |_| true);
        q.ring_if_pending();
        assert_eq!(RUNG.load(Ordering::Relaxed), 1, "a diverted frame queues nothing");
    }

    #[test]
    fn link_changes_move_the_generation_the_device_reports() {
        static OWN1: FrameQueues = FrameQueues::new();
        let q: &'static FrameQueues = &OWN1;
        let dev = QueuedDevice::new(q);
        let g0 = dev.link_generation();
        q.link_changed();
        q.link_changed();
        assert_eq!(dev.link_generation(), g0.wrapping_add(2));
    }

    #[test]
    fn oversized_frames_are_refused() {
        static OWN2: FrameQueues = FrameQueues::new();
        let q: &'static FrameQueues = &OWN2;
        assert!(!q.deliver(&[0; FRAME_MAX + 1]));
        q.deliver(&[3; 20]);
        q.flush_transmit();
        let mut out = [0u8; FRAME_MAX];
        assert_eq!(q.next_transmit(&mut out), None);
    }

}
