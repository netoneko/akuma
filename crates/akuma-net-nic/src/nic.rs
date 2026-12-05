//! The virtio-net device the smoltcp path binds.
//!
//! The device owns a receive buffer from `receive_begin` until the matching
//! completion. That obligation is discharged in `akuma-virtio` itself
//! (`akuma_virtio::net`, 2026-12-05): a receive takes a `'static` arena
//! [`FrameLease`](crate::frames::FrameLease), holds it in an opaque `RxInFlight` while the device may
//! write, and gives it back only at completion — so this file, like the rest
//! of the crate, has no `unsafe`. It used to call two `unsafe fn`s here.
//!
//! There is deliberately no entry point taking a caller's `&mut [u8]`: a new
//! user of the device gets an arena slot, or extends the arena.

use crate::frames::FrameArena;
use akuma_virtio::net::{RxDone, RxInFlight, RxNotDone};
use akuma_virtio::net::NetRaw;

/// The virtio-net device this crate binds. `16` is the virtqueue depth.
pub type NetDev = NetRaw;

/// A virtio-net device with the buffer-lifetime obligation folded in.
pub struct Nic {
    inner: NetDev,
}

impl Nic {
    #[must_use]
    pub const fn new(inner: NetDev) -> Self {
        Self { inner }
    }

    #[must_use]
    pub fn mac_address(&self) -> [u8; 6] {
        self.inner.mac_address()
    }

    /// The token of a receive the device has finished, if any. Does not consume
    /// it — `complete_rx` does.
    pub fn poll_receive(&mut self) -> Option<u16> {
        self.inner.poll_receive()
    }

    /// Blocking transmit: `add_notify_wait_pop`, which spins until the host has
    /// consumed the descriptor.
    ///
    /// Safe upstream because the buffer is released before it returns — that is
    /// exactly what makes it blocking. The asynchronous transmit ring
    /// (`net-noalloc`) measured worse end to end and was removed 2026-11-11.
    pub fn send_blocking(&mut self, frame: &[u8]) -> bool {
        self.inner.send(frame).is_ok()
    }

    /// Post arena slot `slot` to the device to receive into.
    ///
    /// `None` if the slot is out of range, already borrowed, or the virtqueue
    /// is full. Dropping the returned receive before [`Self::complete_rx`]
    /// leaks the slot rather than freeing it under the device.
    pub fn post_rx<const S: usize, const L: usize>(
        &mut self,
        arena: &'static FrameArena<S, L>,
        slot: usize,
    ) -> Option<RxInFlight<S, L>> {
        self.inner.receive_begin(arena.lease(slot)?).ok()
    }

    /// Complete a receive started with `post_rx`.
    ///
    /// `Ok` gives the buffer back with the frame at
    /// `lease[header_len .. header_len + frame_len]` (bounds checked against
    /// the slot by `akuma-virtio`). `Err(Some(rx))` is a receive the device
    /// still owns — keep it and try again; `Err(None)` is a completion with a
    /// length the slot cannot hold, the buffer already released.
    pub fn complete_rx<const S: usize, const L: usize>(
        &mut self,
        rx: RxInFlight<S, L>,
    ) -> Result<RxDone<S, L>, Option<RxInFlight<S, L>>> {
        match self.inner.receive_complete(rx) {
            Ok(done) => Ok(done),
            Err(RxNotDone::InFlight(_, rx)) => Err(Some(rx)),
            Err(RxNotDone::Bad(..)) => Err(None),
        }
    }
}
