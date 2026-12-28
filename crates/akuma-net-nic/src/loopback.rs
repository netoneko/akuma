//! `LoopbackAwareDevice` — the ring that keeps 127.x.x.x off the wire.

use core::sync::atomic::{AtomicUsize, Ordering};
use smoltcp::phy::{Device, DeviceCapabilities};
use smoltcp::time::Instant;
use akuma_primitives::net_runtime::runtime;
use crate::counters::C;
use crate::device::{RxFrame, VirtioSmoltcpDevice, RX_SCRATCH};
use crate::nicstat;
use crate::frames::{FrameArena, FrameLease};

/// The external (wire) side of a [`LoopbackAwareDevice`].
///
/// `LoopbackAwareDevice` used to hard-wire a [`VirtioSmoltcpDevice`]. It no
/// longer does: the amd64 bare-metal target has no virtio-net at all — its NIC
/// is a Realtek on PCI — and a kernel with no NIC still wants a socket layer
/// (loopback, and the `ifconfig`/`SIOCGIF*` surface). This enum is the seam.
///
/// It is an enum rather than a `dyn Device` because `NetworkState` holds it by
/// value in a `static` and a trait object there would cost a `Box` and a
/// vtable hop per frame; and rather than a generic because that would ripple a
/// type parameter through `NETWORK`, `poll()` and every socket call.
// The `Virtio` variant carries a ~2 KB inline staging buffer that
// `LoopbackAwareDevice` held by value before this enum existed; there is
// exactly one `ExternalDevice` in the system, built once at boot into a
// `static`, so boxing it would add a boot-path allocation and a pointer chase
// per frame for nothing.
#[allow(clippy::large_enum_variant)]
pub enum ExternalDevice {
    /// virtio-net (every VMM target).
    Virtio(VirtioSmoltcpDevice),
    /// The Realtek RTL8169/8168 (`amd64` bare metal).
    #[cfg(feature = "rtl8169")]
    Rtl8169(crate::rtl8169::Rtl8169Device),
    /// The Amazon ENA (`amd64` on EC2 Nitro).
    #[cfg(feature = "ena")]
    Ena(crate::ena::EnaDevice),
    /// A link whose driver runs elsewhere and meets the stack at a pair of
    /// frame queues (`queued`): the amd64 wifi station.
    Queued(crate::queued::QueuedDevice),
    /// No wire — loopback only.
    Absent,
    /// A scripted wire for host tests: frames queued here are what
    /// `take_rx_frame` hands up, in order.
    #[cfg(test)]
    Scripted(tests::Wire),
}

/// One-slot staging buffer for [`ExternalDevice::Absent`]: `TxToken::consume`
/// must be handed a `&mut [u8]` of the length smoltcp asked for even when there
/// is nowhere to send it, and a loopback frame is still diverted out of it.
static ABSENT_TX_SCRATCH: FrameArena<1, LOOPBACK_FRAME_BUF> = FrameArena::new();

impl ExternalDevice {
    /// Probe and bring up the Realtek RTL8169/8168 on register window `win`.
    ///
    /// # Errors
    /// A short static string naming why the chip did not come up.
    #[cfg(feature = "rtl8169")]
    pub fn probe_rtl8169(win: akuma_primitives::mmio::MmioWindow) -> Result<Self, &'static str> {
        crate::rtl8169::Rtl8169Device::probe(win)
            .map(Self::Rtl8169)

            .map_err(|e| match e {
                akuma_net_rtl8169::Error::ResetTimeout => "reset timed out (chip wedged or absent)",
                akuma_net_rtl8169::Error::RingMisaligned { .. } => "descriptor ring misaligned",
                akuma_net_rtl8169::Error::RingLength { .. } => "descriptor ring length not a power of two",
                akuma_net_rtl8169::Error::UnknownChip(_) => "unrecognised RTL816x family member",
                akuma_net_rtl8169::Error::ImplausibleMac(_) => "implausible MAC — chip not responding",
            })
    }

    /// Probe and bring up the Amazon ENA on register window `win`.
    ///
    /// # Errors
    /// A short static string naming why the device did not come up.
    #[cfg(feature = "ena")]
    pub fn probe_ena(
        win: akuma_primitives::mmio::MmioWindow,
    ) -> Result<Self, crate::ena::ProbeFail> {
        crate::ena::EnaDevice::probe(win).map(Self::Ena)
    }

    /// The station MAC, or all-zero when there is no wire.
    #[must_use]
    pub fn mac_address(&self) -> [u8; 6] {
        match self {
            Self::Virtio(d) => d.mac_address(),
            #[cfg(feature = "rtl8169")]
            Self::Rtl8169(d) => d.mac_address(),
            #[cfg(feature = "ena")]
            Self::Ena(d) => d.mac_address(),
            Self::Queued(d) => d.mac_address(),
            Self::Absent => [0; 6],
            #[cfg(test)]
            Self::Scripted(_) => [0x02, 0, 0, 0, 0, 1],
        }
    }

    /// For a link that comes and goes (`Queued`): a counter that moves on
    /// every up/down, which the stack's poll compares against the last it saw
    /// to restart DHCP. `None` for a wire that is simply there.
    #[must_use]
    pub fn link_generation(&self) -> Option<u32> {
        match self {
            Self::Queued(d) => Some(d.link_generation()),
            _ => None,
        }
    }

    /// Whether the stack may build a frame now; `false` only for a link that queues and has no room.
    fn has_room(&mut self, now: Instant) -> bool {
        match self {
            Self::Queued(d) => d.has_room(now),
            _ => true,
        }
    }

    pub(crate) fn capabilities(&self) -> DeviceCapabilities {
        match self {
            Self::Virtio(d) => d.capabilities(),
            #[cfg(feature = "rtl8169")]
            Self::Rtl8169(d) => d.capabilities(),
            #[cfg(feature = "ena")]
            Self::Ena(d) => d.capabilities(),
            Self::Queued(d) => d.capabilities(),
            Self::Absent => {
                let mut caps = DeviceCapabilities::default();
                caps.max_transmission_unit = 1514;
                caps
            }
            #[cfg(test)]
            Self::Scripted(_) => DeviceCapabilities::default(),
        }
    }

    /// The next received frame: the virtio slot itself, or a copy in
    /// `scratch` for the devices that copy out of their own rings.
    pub(crate) fn take_rx_frame<'s>(&mut self, scratch: &'s mut [u8; RX_SCRATCH]) -> Option<RxFrame<'s>> {
        match self {
            Self::Virtio(d) => d.take_rx_frame(),
            #[cfg(feature = "rtl8169")]
            Self::Rtl8169(d) => d.take_rx_frame(scratch),
            #[cfg(feature = "ena")]
            Self::Ena(d) => d.take_rx_frame(scratch),
            Self::Queued(d) => d.take_rx_frame(scratch),
            Self::Absent => None,
            #[cfg(test)]
            Self::Scripted(w) => w.take(scratch),
        }
    }

    pub(crate) fn emit_frame<R>(
        &mut self,
        len: usize,
        fill: impl FnOnce(&mut [u8]) -> R,
        divert: impl FnOnce(&[u8]) -> bool,
    ) -> R {
        match self {
            Self::Virtio(d) => d.emit_frame(len, fill, divert),
            #[cfg(feature = "rtl8169")]
            Self::Rtl8169(d) => d.emit_frame(len, fill, divert),
            #[cfg(feature = "ena")]
            Self::Ena(d) => d.emit_frame(len, fill, divert),
            Self::Queued(d) => d.emit_frame(len, fill, divert),
            Self::Absent => {
                let end = len.min(LOOPBACK_FRAME_BUF);
                ABSENT_TX_SCRATCH.with_slot(0, |scratch| {
                    let res = fill(&mut scratch[..end]);
                    if !divert(&scratch[..end]) {
                        // Nowhere to send a non-loopback frame; smoltcp will retry.
                        C.tx_drop_count.fetch_add(1, Ordering::Relaxed);
                    }
                    res
                }).expect("absent TX scratch already borrowed")
            }
            #[cfg(test)]
            Self::Scripted(_) => {
                let mut frame = alloc::vec![0u8; len];
                let res = fill(&mut frame);
                divert(&frame);
                res
            }
        }
    }
}

// Loopback-Aware Device Wrapper
// ============================================================================

/// Check if an Ethernet frame carries a loopback (127.x.x.x) address.
///
/// Inspects the `EtherType` and the relevant IP address fields:
/// - ARP (0x0806): sender protocol address at byte 28, target at byte 38
/// - IPv4 (0x0800): source IP at byte 26, destination at byte 30
///
/// Used in both directions: on TX a match is diverted into the internal ring,
/// and on RX a match *from the wire* is a martian and is dropped.
fn is_loopback_frame(frame: &[u8]) -> bool {
    if frame.len() < 14 {
        return false;
    }
    let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
    match ethertype {
        // ARP: match if either sender (bytes 28) or target (bytes 38) IP is 127.x.x.x
        0x0806 => frame.len() >= 42 && (frame[28] == 127 || frame[38] == 127),
        // IPv4: match if either source (byte 26) or dest (byte 30) IP is 127.x.x.x
        0x0800 => frame.len() >= 34 && (frame[26] == 127 || frame[30] == 127),
        _ => false,
    }
}

/// A lease on one [`LOOPBACK_ARENA`] slot. Named because it appears in three
/// signatures and the const-generic form is unreadable inline.
type LoopbackLease = FrameLease<'static, LOOPBACK_RING, LOOPBACK_FRAME_BUF>;

/// Bytes per loopback frame slot. Loopback frames are pure L2 (no virtio
/// header, MTU 1514 — see `capabilities()`), but this matches every other
/// frame buffer in this file: one size means one set of bounds to reason about.
const LOOPBACK_FRAME_BUF: usize = 2048;

/// Loopback frames that may be queued at once: enough to cover one
/// TCP-handshake-shaped burst between two `poll()` calls, not a backlog.
const LOOPBACK_RING: usize = 32;

/// Slots a new segment may not take: they are for the replies that come with a received frame.
const LOOPBACK_RESERVE: usize = 4;

/// Frame storage for the loopback ring. Not a `LoopbackAwareDevice` field —
/// `NetworkState` (which owns the device) is built on the stack before being
/// moved into the `NETWORK` static, and `LOOPBACK_RING * LOOPBACK_FRAME_BUF`
/// (64 KiB) inline would push that far past a comfortable kernel stack frame.
static LOOPBACK_ARENA: FrameArena<LOOPBACK_RING, LOOPBACK_FRAME_BUF> = FrameArena::new();

/// Loopback frames dropped because the ring was full, or (should be
/// impossible — `capabilities()` caps the MTU well under this) too large for
/// a slot. `docs/archive/FREEZE_INSTRUMENTATION_PLAN.md` F5 flagged the old
/// `VecDeque` for growing without bound instead of ever hitting this path.
static LOOPBACK_DROP_COUNT: AtomicUsize = AtomicUsize::new(0);

#[must_use]
pub fn loopback_drop_count() -> usize {
    LOOPBACK_DROP_COUNT.load(Ordering::Relaxed)
}

/// Frames from the wire dropped as martians: a 127/8 source or destination
/// (IPv4), or a 127/8 sender or target (ARP), on the external device.
///
/// Nothing legitimate produces one — `127/8` never leaves a host — so a
/// non-zero count is a misconfigured peer or someone probing. Always on,
/// unlike `nicstat`, because it is the evidence the filter is doing its job.
static MARTIAN_DROP_COUNT: AtomicUsize = AtomicUsize::new(0);

#[must_use]
pub fn martian_drop_count() -> usize {
    MARTIAN_DROP_COUNT.load(Ordering::Relaxed)
}

/// Martians [`LoopbackAwareDevice::receive`] discards in one call before
/// reporting "nothing to receive" instead. Each discard consumes a real frame
/// from the device, so the loop already ends when the wire goes quiet; this
/// only stops a sustained stream of them from holding `NETWORK` for a whole
/// ring's worth of drops per call. The frames behind it are taken next lap.
const MARTIAN_DROPS_PER_RECEIVE: usize = 16;

/// A fixed-capacity ring of loopback frames, replacing what used to be a
/// `VecDeque<Vec<u8>>`.
///
/// The old queue paid a zeroing heap allocation and a copy for every loopback
/// frame (`docs/archive/AKUMA_NET_ISSUES.md` §"one per-packet allocation
/// remains", `docs/archive/BENCHMARK_PERFORMANCE_ATTEMPT_0.md` §6) and had no
/// capacity bound, which `docs/archive/SCHEDULING_INVESTIGATION.md` flagged as
/// an unbounded-queue-without-backpressure smell. This ring bounds depth at
/// [`LOOPBACK_RING`] and drops (counted) on overflow instead of growing —
/// the same backpressure a real NIC's finite ring already gives external
/// traffic.
///
/// # Why holding a borrow into a shared static is sound
///
/// Every push and pop happens under the `NETWORK` spinlock (`push` from
/// `TxToken::consume` during egress, `pop` from `Device::receive` during
/// ingress), so there is exactly one thread touching the ring at a time. A
/// slot popped by `pop` is only reused by a `push` after `LOOPBACK_RING`
/// further pushes advance `tail` all the way back around to it — and by then
/// the `RxToken::consume` call that borrowed it has long since returned,
/// because `receive()`/`consume()` are synchronous and non-reentrant on this
/// slot (the one case where a `push` runs "inside" an outstanding `pop` —
/// smoltcp generating an immediate reply, e.g. an ICMP echo, from within the
/// rx closure it was handed alongside the tx token — targets `tail`, a
/// different slot from the `head` slot still being read, as long as
/// `LOOPBACK_RING >= 2`).
///
/// Since 2026-08-30 that argument is *checked* rather than asserted: slots come
/// from [`LOOPBACK_ARENA`], `pop` hands out a [`FrameLease`] that holds the slot
/// until the `RxToken` is consumed, and a `push` that lands on a slot still
/// leased is refused and counted as a drop instead of overwriting a frame
/// smoltcp is reading.
pub(crate) struct LoopbackRing {
    /// Length of the frame in slot `i`, valid only while that slot is queued.
    lens: [u16; LOOPBACK_RING],
    /// Next slot to pop.
    head: usize,
    /// Next slot to push into.
    tail: usize,
    /// Frames currently queued.
    count: usize,
}

impl LoopbackRing {
    const fn new() -> Self {
        Self {
            lens: [0; LOOPBACK_RING],
            head: 0,
            tail: 0,
            count: 0,
        }
    }

    /// Copy `frame` into the next free slot. Drops and counts it
    /// (`LOOPBACK_DROP_COUNT`) if the ring is full or the frame does not fit
    /// a slot — the latter should be unreachable given the MTU, but a
    /// malformed frame must not overrun `LOOPBACK_BUFS`.
    fn push(&mut self, frame: &[u8]) {
        if self.count == LOOPBACK_RING || frame.len() > LOOPBACK_FRAME_BUF {
            LOOPBACK_DROP_COUNT.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let slot = self.tail;
        // A `None` here means the slot is still leased by an `RxToken` smoltcp
        // has not finished with — the case the struct-level argument says
        // cannot happen. Drop and count it rather than overwriting a frame
        // that is being read.
        let copied = LOOPBACK_ARENA.with_slot(slot, |dst| {
            dst[..frame.len()].copy_from_slice(frame);
        });
        if copied.is_none() {
            LOOPBACK_DROP_COUNT.fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.lens[slot] = frame.len() as u16;
        self.tail = (self.tail + 1) % LOOPBACK_RING;
        self.count += 1;
        // A loopback frame never touches virtio, so unlike a real packet it
        // has no interrupt of its own to end a parked core's `wfi`/
        // `blocking_relax` halt — without this it rides the periodic timer
        // tick, the exact cost `AKUMA_NET_ISSUES.md` §3.1 removed for
        // external traffic. See `NetRuntime::wake_netpoll` and
        // `docs/archive/LOOPBACK_RING_CONVERSION.md`.
        (runtime().wake_netpoll)();
    }

    /// Hand back the oldest queued frame, if any, as a lease on its
    /// [`LOOPBACK_ARENA`] slot plus the frame's length.
    ///
    /// The lease is what keeps the slot out of `push`'s reach until the
    /// `RxToken` carrying it has been consumed.
    fn pop(&mut self) -> Option<(LoopbackLease, usize)> {
        if self.count == 0 {
            return None;
        }
        let slot = self.head;
        let len = self.lens[slot] as usize;
        let lease = LOOPBACK_ARENA.lease(slot)?;
        self.head = (self.head + 1) % LOOPBACK_RING;
        self.count -= 1;
        Some((lease, len))
    }
}

/// Whether an outgoing frame is addressed to this machine's own address `own`, IPv4 or an ARP question about it: no
/// access point or switch sends such a frame back, so it goes round the ring as Linux sends it over `lo`.
fn is_to_self(frame: &[u8], own: [u8; 4]) -> bool {
    let at = match frame.get(12..14) {
        Some([0x08, 0x06]) => 38,
        Some([0x08, 0x00]) => 30,
        _ => return false,
    };
    own != [0; 4] && frame.get(at..at + 4) == Some(&own[..])
}

/// A composite device that wraps `VirtIO` for external traffic and an internal
/// ring for loopback (127.x.x.x) traffic.
///
/// Outgoing frames destined for
/// loopback addresses are intercepted in `TxToken::consume()` and queued
/// internally rather than being sent through `VirtIO`. `receive()` checks
/// the loopback ring first, then falls back to `VirtIO`.
pub struct LoopbackAwareDevice {
    external: ExternalDevice,
    loopback: LoopbackRing,
    /// The interface's address, for [`is_to_self`]; zeros while it has none.
    own: [u8; 4],
    /// Where a copying device (`Rtl8169`, `Queued`) puts a received frame. A
    /// field of its own so the `RxToken` borrows it while the `TxToken`
    /// borrows `external` and `loopback`: disjoint borrows, no raw pointers.
    rx_scratch: [u8; RX_SCRATCH],
}

impl LoopbackAwareDevice {
    #[must_use]
    pub const fn new(external: ExternalDevice) -> Self {
        Self {
            external,
            loopback: LoopbackRing::new(),
            own: [0; 4],
            rx_scratch: [0; RX_SCRATCH],
        }
    }

    #[must_use]
    pub fn mac_address(&self) -> [u8; 6] {
        self.external.mac_address()
    }

    /// Say which address is this machine's own, whenever it may have changed.
    pub const fn set_own_address(&mut self, own: [u8; 4]) {
        self.own = own;
    }

    /// [`ExternalDevice::link_generation`] of the wire behind this device.
    #[must_use]
    pub fn link_generation(&self) -> Option<u32> {
        self.external.link_generation()
    }
}

impl Device for LoopbackAwareDevice {
    type RxToken<'a> = LoopbackAwareRxToken<'a>;
    type TxToken<'a> = LoopbackAwareTxToken<'a>;

    fn receive(&mut self, _timestamp: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        // Choose the frame BEFORE building the tx token. Doing it in this order
        // is what lets the two tokens be plain disjoint field borrows
        // (`&mut self.virtio` and `&mut self.loopback`) instead of the
        // `&raw mut` aliasing this used to need: the loopback pop wants the
        // ring mutably, and the tx token wants to keep it.
        let source = if let Some((frame, len)) = self.loopback.pop() {
            // An internally queued frame is already in hand — no device round
            // trip, and `receive` drains these ahead of the wire.
            FrameSource::Loopback(frame, len)
        } else {
            let mut dropped = 0;
            loop {
                let frame = self.external.take_rx_frame(&mut self.rx_scratch)?;
                // Drop martians. The interface owns `127.0.0.1/8` alongside the
                // NIC's address, so smoltcp accepts a frame addressed to it
                // whichever device it arrived on; Linux refuses one on a
                // non-loopback device (`ip_route_input`, absent
                // `route_localnet`), and until 2026-09-25 this handed it up
                // unchecked — so `127.0.0.1` as a peer or bound address proved
                // nothing about where a connection came from
                // (`docs/archive/AKUMA_NET_LOOPBACK_BIND_EXPOSED.md`).
                //
                // The ingress filter (`crate::ingress`, off unless `net.allow=`
                // installed a policy) reads the same frame and drops by the
                // same path, so a refused frame never reaches the stack. A
                // dropped frame is dropped here, before the next
                // `take_rx_frame`, which frees the virtio slot for re-posting.
                let bytes = frame.bytes();
                let martian = is_loopback_frame(bytes);
                let refused = !martian && crate::ingress::drops(bytes);
                if !martian && !refused {
                    crate::ifstats::record_wire_rx(bytes.len());
                    break FrameSource::External(frame);
                }
                if martian {
                    MARTIAN_DROP_COUNT.fetch_add(1, Ordering::Relaxed);
                }
                dropped += 1;
                if dropped == MARTIAN_DROPS_PER_RECEIVE {
                    return None;
                }
            }
        };

        let tx = LoopbackAwareTxToken {
            own: self.own,
            external: &mut self.external,
            loopback: &mut self.loopback,
        };
        let rx = match source {
            FrameSource::Loopback(frame, len) => LoopbackAwareRxToken(RxSource::Loopback(frame, len)),
            FrameSource::External(frame) => LoopbackAwareRxToken(RxSource::External(frame)),
        };
        Some((rx, tx))
    }

    fn transmit(&mut self, timestamp: Instant) -> Option<Self::TxToken<'_>> {
        // A full ring is "wait", as a full link is: a dropped frame stalled its connection for a second. Whoever polls
        // next empties it, and every `push` has asked for that poll.
        if self.loopback.count >= LOOPBACK_RING - LOOPBACK_RESERVE || !self.external.has_room(timestamp) {
            return None;
        }
        Some(LoopbackAwareTxToken {
            own: self.own,
            external: &mut self.external,
            loopback: &mut self.loopback,
        })
    }

    fn capabilities(&self) -> smoltcp::phy::DeviceCapabilities {
        self.external.capabilities()
    }
}

/// Where the frame `receive` is about to hand up came from.
///
/// Exists so the decision can be made before either token is built — see
/// `LoopbackAwareDevice::receive`.
enum FrameSource<'s> {
    /// A frame popped off the internal loopback ring, borrowed `'static` out
    /// of `LOOPBACK_BUFS`.
    Loopback(LoopbackLease, usize),
    /// A frame from the wire.
    External(RxFrame<'s>),
}

/// smoltcp's receive token: one frame, opaque outside this crate.
pub struct LoopbackAwareRxToken<'a>(RxSource<'a>);

enum RxSource<'a> {
    /// A frame that was looped back internally: its arena lease and length.
    Loopback(LoopbackLease, usize),
    /// A frame received from the external device.
    External(RxFrame<'a>),
}

impl smoltcp::phy::RxToken for LoopbackAwareRxToken<'_> {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        match self.0 {
            RxSource::Loopback(lease, len) => f(&lease[..len]),
            RxSource::External(frame) => f(frame.bytes()),
        }
    }
}

pub struct LoopbackAwareTxToken<'a> {
    own: [u8; 4],
    external: &'a mut ExternalDevice,
    loopback: &'a mut LoopbackRing,
}

impl smoltcp::phy::TxToken for LoopbackAwareTxToken<'_> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let ring = self.loopback;
        let own = self.own;
        let mut looped = false;
        let res = self.external.emit_frame(len, f, |frame| {
            // Frames addressed to 127.x or to ourselves never reach the wire: copy them into the
            // internal ring, which `receive` drains ahead of the device.
            if !is_loopback_frame(frame) && !is_to_self(frame, own) {
                return false;
            }
            ring.push(frame);
            nicstat::record_loopback(frame.len());
            crate::ifstats::record_loopback(frame.len());
            looped = true;
            true
        });
        if !looped {
            crate::ifstats::record_wire_tx(len);
        }
        res
    }
}

#[cfg(test)]
mod tests {
    use super::{martian_drop_count, ExternalDevice, LoopbackAwareDevice, MARTIAN_DROPS_PER_RECEIVE};
    use smoltcp::phy::{Device, RxToken};
    use smoltcp::time::Instant;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    /// A wire that delivers the frames queued on it, in order. `held` is the
    /// frame last handed up, kept alive until the next `take` the way a real
    /// NIC's ring slot is.
    pub struct Wire {
        queue: VecDeque<Vec<u8>>,
        held: Vec<u8>,
    }

    impl Wire {
        pub(crate) fn take<'s>(&mut self, scratch: &'s mut [u8]) -> Option<crate::device::RxFrame<'s>> {
            self.held = self.queue.pop_front()?;
            let n = self.held.len();
            scratch[..n].copy_from_slice(&self.held);
            Some(crate::device::RxFrame::Scratch(&scratch[..n]))
        }
    }

    /// `MARTIAN_DROP_COUNT` is a process-wide static and `cargo test` runs
    /// tests on threads, so every test that reads a delta holds this.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn device(frames: impl IntoIterator<Item = Vec<u8>>) -> LoopbackAwareDevice {
        LoopbackAwareDevice::new(ExternalDevice::Scripted(Wire {
            queue: frames.into_iter().collect(),
            held: Vec::new(),
        }))
    }

    /// A minimal Ethernet + IPv4 header, enough for `is_loopback_frame`.
    fn ipv4(src: [u8; 4], dst: [u8; 4]) -> Vec<u8> {
        let mut f = vec![0u8; 34];
        f[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
        f[26..30].copy_from_slice(&src);
        f[30..34].copy_from_slice(&dst);
        f
    }

    fn arp(sender: [u8; 4], target: [u8; 4]) -> Vec<u8> {
        let mut f = vec![0u8; 42];
        f[12..14].copy_from_slice(&0x0806u16.to_be_bytes());
        f[28..32].copy_from_slice(&sender);
        f[38..42].copy_from_slice(&target);
        f
    }

    /// What `receive` hands up next, as bytes.
    fn next(dev: &mut LoopbackAwareDevice) -> Option<Vec<u8>> {
        let (rx, _tx) = dev.receive(Instant::ZERO)?;
        Some(rx.consume(<[u8]>::to_vec))
    }

    const LAN: [u8; 4] = [192, 168, 1, 50];
    const NIC: [u8; 4] = [192, 168, 1, 120];

    #[test]
    fn absent_device_stages_and_releases_transmit_scratch() {
        let mut dev = ExternalDevice::Absent;
        for value in [7, 9] {
            let result = dev.emit_frame(4, |frame| {
                frame.fill(value);
                value + 1
            }, |frame| {
                assert_eq!(frame, &[value; 4]);
                true
            });
            assert_eq!(result, value + 1);
        }
    }

    /// The defect's second layer: a frame from the wire addressed to (or
    /// claiming to come from) 127/8 was handed up unchecked, and smoltcp
    /// accepted it because the interface owns `127.0.0.1/8`.
    #[test]
    fn a_loopback_frame_from_the_wire_is_dropped_and_counted() {
        let _g = SERIAL.lock().unwrap();
        let before = martian_drop_count();
        let good = ipv4(LAN, NIC);
        let mut dev = device([
            ipv4(LAN, [127, 0, 0, 1]),
            ipv4([127, 0, 0, 1], NIC),
            arp(LAN, [127, 0, 0, 1]),
            arp([127, 0, 0, 1], NIC),
            good.clone(),
        ]);
        assert_eq!(next(&mut dev), Some(good), "the martians are skipped, not the frame behind them");
        assert_eq!(martian_drop_count() - before, 4);
        assert_eq!(next(&mut dev), None);
    }

    #[test]
    fn ordinary_traffic_is_untouched() {
        let _g = SERIAL.lock().unwrap();
        let before = martian_drop_count();
        let frames = [ipv4(LAN, NIC), arp(LAN, NIC), ipv4(LAN, [255, 255, 255, 255])];
        let mut dev = device(frames.clone());
        for f in frames {
            assert_eq!(next(&mut dev), Some(f));
        }
        assert_eq!(martian_drop_count(), before);
    }

    /// A sustained stream of martians gives up the call rather than draining
    /// the whole ring under `NETWORK`; the frame behind them arrives next call.
    #[test]
    fn a_burst_of_martians_is_bounded_per_call() {
        let _g = SERIAL.lock().unwrap();
        let good = ipv4(LAN, NIC);
        let mut frames: Vec<_> =
            (0..MARTIAN_DROPS_PER_RECEIVE).map(|_| ipv4(LAN, [127, 0, 0, 1])).collect();
        frames.push(good.clone());
        let mut dev = device(frames);
        assert_eq!(next(&mut dev), None);
        assert_eq!(next(&mut dev), Some(good));
    }

    #[test]
    fn frames_to_our_own_address_come_back_and_a_full_ring_refuses() {
        use smoltcp::phy::TxToken;
        use akuma_primitives::net_runtime::{register, NetRuntime};
        let _g = SERIAL.lock().unwrap();
        register(NetRuntime {
            uptime_us: || 0, utc_seconds: || None, yield_now: || (), blocking_relax: || (),
            park_until: |_| (), current_waker: || std::task::Waker::noop().clone(),
            current_core_id: || 0, current_box_id: || 0, current_thread_id: || 0,
            is_current_interrupted: || false, rng_fill: |b| b.fill(0),
            wake_netpoll: || (),
        });
        let mut dev = device([]);
        let send = |dev: &mut LoopbackAwareDevice, f: &[u8]| {
            dev.transmit(Instant::ZERO).map(|t| t.consume(f.len(), |b| b.copy_from_slice(f))).is_some()
        };
        let mine = [ipv4(NIC, NIC), arp(NIC, NIC)];
        assert!(send(&mut dev, &mine[0]));
        assert_eq!(next(&mut dev), None, "no address known yet: out it goes");
        dev.set_own_address(NIC);
        for f in &mine {
            assert!(send(&mut dev, f));
            assert_eq!(next(&mut dev).as_ref(), Some(f));
        }
        assert!(send(&mut dev, &ipv4(NIC, LAN)));
        assert_eq!(next(&mut dev), None);
        let dropped = super::loopback_drop_count();
        let sent = (0..100).take_while(|_| send(&mut dev, &mine[0])).count();
        assert_eq!(sent, super::LOOPBACK_RING - super::LOOPBACK_RESERVE);
        assert_eq!(super::loopback_drop_count(), dropped);
        assert!(next(&mut dev).is_some());
        assert!(send(&mut dev, &mine[0]));
    }
}
