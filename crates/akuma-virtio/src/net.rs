//! The virtio-net device, raw: frames in and out of two virtqueues, no stack.
//!
//! Driven in-tree since 2026-11-01; it replaced `virtio-drivers`' `VirtIONetRaw`
//! and keeps its method names and contracts, so `akuma-net-nic`'s `Nic` and the
//! rump tap changed only their type. Every buffer carries the 12-byte
//! `virtio_net_hdr` at its front ([`HEADER_LEN`]): the caller reserves it on
//! transmit ([`NetRaw::fill_buffer_header`]) and skips it on receive.
//!
//! # The obligation
//!
//! A receive hands a buffer to the device, which owns it (writes it) until the
//! matching completion. That cannot be stated in a safe signature over a
//! caller's `&mut [u8]`, so the receive path takes no such thing
//! (2026-12-05; it was a pair of `unsafe fn`s). [`NetRaw::receive_begin`] takes
//! a `'static` [`FrameLease`] — a slot of a `static` arena, so it stays
//! allocated at a fixed address — and returns an [`RxInFlight`] that holds the
//! lease without exposing it, so nothing touches the buffer while the device
//! may write it. [`NetRaw::receive_complete`] takes that same `RxInFlight` back,
//! so it cannot be given another buffer, and returns the lease once the device
//! is done. An `RxInFlight` dropped before completion **leaks** its slot (it is
//! never released, so never reused under the device) rather than freeing it.
//! Transmit is [`NetRaw::send`], which waits for the device before returning.

use core::sync::atomic::{AtomicBool, Ordering};

use akuma_dma::DmaArray;
use akuma_dma::align::A64;
use akuma_dma::frames::FrameLease;
use core::mem::ManuallyDrop;
use akuma_virtqueue::net::{CONFIG_MAC, F_MAC, RX_QUEUE, TX_QUEUE};
use akuma_virtqueue::queue::UsedError;
use akuma_virtqueue::{Buf, Layout};

use crate::mmio::Transport;
use crate::ring::{Queue, Ring, phys_of};

pub use akuma_virtqueue::net::HEADER_LEN;

/// Entries per queue: up to 16 receive buffers posted and 16 frames in flight.
pub const QUEUE_SIZE: usize = 16;
const RING_WORDS: usize = Layout::new(QUEUE_SIZE).words();
/// Devices this driver can run at once: the stack's NIC and the rump tap's.
pub const MAX_NICS: usize = 2;

static RINGS: [[Ring<RING_WORDS>; 2]; MAX_NICS] = [const { [const { Ring::new() }; 2] }; MAX_NICS];
/// The all-zero `virtio_net_hdr` [`NetRaw::send`] chains in front of a bare
/// frame. Never written, so one serves every device.
static ZERO_HEADER: DmaArray<u8, 16, A64> = DmaArray::new();
static CLAIMED: [AtomicBool; MAX_NICS] = [const { AtomicBool::new(false) }; MAX_NICS];

/// Why a net operation failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetError {
    /// The transport did not come up (see [`crate::mmio::Error`]).
    Transport,
    /// Every one of [`MAX_NICS`] is taken.
    NoSlot,
    /// The queue has no free descriptor.
    Full,
    /// The request has not completed yet.
    NotReady,
    /// The device completed something else, or something it was never given.
    Device,
    /// A buffer too short to hold the header, or too long for a descriptor.
    Buffer,
}

impl_display!(NetError {
    Transport => "virtio-net transport init failed",
    NoSlot => "no free virtio-net slot",
    Full => "virtqueue full",
    NotReady => "not completed",
    Device => "device completed an unexpected request",
    Buffer => "bad buffer length",
});

type NetQueue = Queue<QUEUE_SIZE, RING_WORDS>;

/// A virtio-net device with its receive and transmit queues.
pub struct NetRaw {
    transport: Transport,
    rx: NetQueue,
    tx: NetQueue,
    mac: [u8; 6],
    /// Which `RINGS` pair this device claimed: stamped on every [`RxInFlight`]
    /// so a receive cannot be completed on a different device.
    id: usize,
}

/// A receive buffer the device owns: posted by [`NetRaw::receive_begin`],
/// finished by [`NetRaw::receive_complete`]. Holds the buffer's lease and does
/// not let anyone reach it.
///
/// Dropped before completion, the lease is never dropped (`ManuallyDrop`), so
/// the arena keeps the slot marked borrowed for good: the device may still
/// write it, and it must not be handed out again.
#[must_use = "dropping an in-flight receive leaks its buffer slot"]
pub struct RxInFlight<const S: usize, const L: usize> {
    lease: ManuallyDrop<FrameLease<'static, S, L>>,
    token: u16,
    dev: usize,
}

impl<const S: usize, const L: usize> RxInFlight<S, L> {
    /// The device's token for this receive.
    #[must_use]
    pub const fn token(&self) -> u16 {
        self.token
    }
}


/// A finished receive: the buffer back, and where the frame is in it.
pub struct RxDone<const S: usize, const L: usize> {
    /// The buffer, the driver's again.
    pub lease: FrameLease<'static, S, L>,
    /// Bytes of `virtio_net_hdr` at the front.
    pub header_len: usize,
    /// Frame bytes after the header; `header_len + frame_len <= lease.len()`.
    pub frame_len: usize,
}

/// Why [`NetRaw::receive_complete`] did not finish a receive.
pub enum RxNotDone<const S: usize, const L: usize> {
    /// Still the device's (not completed yet, or the device completed something
    /// else): here it is back, to poll again later.
    InFlight(NetError, RxInFlight<S, L>),
    /// The device finished with the buffer but reported a length it cannot
    /// hold: the buffer is the driver's again, the frame is garbage.
    Bad(NetError, FrameLease<'static, S, L>),
}

impl NetRaw {
    /// Bring the device in `transport` up.
    pub fn new(mut transport: Transport) -> Result<Self, NetError> {
        let n = CLAIMED.iter().position(|c| !c.swap(true, Ordering::AcqRel)).ok_or(NetError::NoSlot)?;
        let [rx_ring, tx_ring] = &RINGS[n];
        let features = transport.begin(F_MAC).map_err(|_| NetError::Transport)?;
        let rx = NetQueue::setup(&mut transport, RX_QUEUE, rx_ring.claim().ok_or(NetError::NoSlot)?)
            .map_err(|_| NetError::Transport)?;
        let tx = NetQueue::setup(&mut transport, TX_QUEUE, tx_ring.claim().ok_or(NetError::NoSlot)?)
            .map_err(|_| NetError::Transport)?;
        transport.driver_ok();
        // QEMU and Firecracker always offer MAC; without it the address is the
        // locally administered one QEMU would have picked.
        let mac = if features & F_MAC != 0 {
            core::array::from_fn(|i| transport.config_u8(CONFIG_MAC + i))
        } else {
            [0x52, 0x54, 0x00, 0x12, 0x34, 0x56]
        };
        Ok(Self { transport, rx, tx, mac, id: n })
    }

    #[must_use]
    pub const fn mac_address(&self) -> [u8; 6] {
        self.mac
    }

    /// The transport's slot register base, for the IRQ acknowledge path.
    #[must_use]
    pub const fn transport(&self) -> &Transport {
        &self.transport
    }

    /// The token of the next completed receive, if any, without consuming it.
    #[must_use]
    #[allow(clippy::cast_possible_truncation)] // a junk id fails `receive_complete`'s token match
    pub fn poll_receive(&self) -> Option<u16> {
        self.rx.sq.peek_used(self.rx.mem).map(|id| id as u16)
    }

    /// Transmit one bare frame (no header: a zeroed one is chained in front of
    /// it, as `VirtIONetRaw::send` did) and wait for the device to take it.
    ///
    /// Refused while any other transmit is in flight: then the only element the
    /// device can complete is this one, so waiting for it cannot consume
    /// another request's completion.
    pub fn send(&mut self, frame: &[u8]) -> Result<(), NetError> {
        if self.tx.sq.num_free() != QUEUE_SIZE {
            return Err(NetError::Full);
        }
        let len = u32::try_from(frame.len()).map_err(|_| NetError::Buffer)?;
        if len == 0 {
            return Err(NetError::Buffer);
        }
        #[allow(clippy::cast_possible_truncation)]
        let bufs = [
            Buf { addr: phys_of(ZERO_HEADER.addr() as *const u8), len: HEADER_LEN as u32, device_writes: false },
            Buf { addr: phys_of(frame.as_ptr()), len, device_writes: false },
        ];
        // `frame` is borrowed for this whole call and the loop below does not
        // return until the device has completed this token, so the device's
        // ownership window ends before the borrow does.
        let token = self.tx.submit(&self.transport, &bufs).map_err(|_| NetError::Full)?;
        loop {
            match self.tx.sq.pop_used(self.tx.mem) {
                Some(Ok((h, _))) if h == token => return Ok(()),
                Some(_) => {}
                None => core::hint::spin_loop(),
            }
        }
    }

    /// Post `lease`'s slot for the device to receive one frame into.
    ///
    /// The lease goes into the returned [`RxInFlight`] and comes back from
    /// [`Self::receive_complete`]; on refusal it comes straight back.
    pub fn receive_begin<const S: usize, const L: usize>(
        &mut self,
        mut lease: FrameLease<'static, S, L>,
    ) -> Result<RxInFlight<S, L>, (NetError, FrameLease<'static, S, L>)> {
        let len = match buf_len(lease.len()) {
            Ok(len) => len,
            Err(e) => return Err((e, lease)),
        };
        // The address only: the reference ends here, and from now until
        // completion the lease sits in `RxInFlight`, which offers no access.
        let addr = phys_of(lease.as_mut_ptr());
        let b = Buf { addr, len, device_writes: true };
        match self.rx.submit(&self.transport, &[b]) {
            Ok(token) => Ok(RxInFlight { lease: ManuallyDrop::new(lease), token, dev: self.id }),
            Err(_) => Err((NetError::Full, lease)),
        }
    }

    /// Finish a receive: the buffer back and where the frame is, or why not.
    pub fn receive_complete<const S: usize, const L: usize>(
        &mut self,
        rx: RxInFlight<S, L>,
    ) -> Result<RxDone<S, L>, RxNotDone<S, L>> {
        if rx.dev != self.id {
            return Err(RxNotDone::InFlight(NetError::Device, rx));
        }
        let len = match complete(&mut self.rx, rx.token) {
            Ok(len) => len as usize,
            Err(e) => return Err(RxNotDone::InFlight(e, rx)),
        };
        // The device has returned the descriptor: the buffer is ours again.
        let RxInFlight { lease, .. } = rx;
        let lease = ManuallyDrop::into_inner(lease);
        // The length is the device's word; it must fit what was offered.
        if len < HEADER_LEN || len > lease.len() {
            return Err(RxNotDone::Bad(NetError::Device, lease));
        }
        Ok(RxDone { lease, header_len: HEADER_LEN, frame_len: len - HEADER_LEN })
    }
}

/// A buffer length a descriptor can carry, and long enough for the header.
fn buf_len(len: usize) -> Result<u32, NetError> {
    if len < HEADER_LEN {
        return Err(NetError::Buffer);
    }
    u32::try_from(len).map_err(|_| NetError::Buffer)
}

/// Consume `token`'s completion: the bytes the device wrote.
fn complete(q: &mut NetQueue, token: u16) -> Result<u32, NetError> {
    match q.sq.pop_used_expect(q.mem, token) {
        None => Err(NetError::NotReady),
        Some(Ok(len)) => Ok(len),
        Some(Err(UsedError::WrongToken { .. } | UsedError::BadId(_) | UsedError::NotInFlight(_))) => Err(NetError::Device),
    }
}
