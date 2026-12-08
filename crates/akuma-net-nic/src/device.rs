//! `VirtioSmoltcpDevice` — smoltcp's `Device` over virtio-net.

use core::sync::atomic::Ordering;
use smoltcp::phy::Device;
use smoltcp::time::Instant;
use crate::counters::C;
use crate::frames::{FrameArena, FrameLease};
use akuma_virtio::net::RxInFlight;

use crate::nic::Nic;
use crate::nicstat;

// VirtIO Smoltcp Device Wrapper
// ============================================================================

/// Bytes of receive buffer posted to the device at a time.
///
/// 2 KB holds an Ethernet frame and is all QEMU ever asks for. Firecracker is
/// different, and silently so: its virtio-net device will not read a single
/// frame from the host tap until the *total* capacity of the receive
/// descriptors the driver has posted reaches `MAX_BUFFER_SIZE` = 65562 bytes
/// (`src/vmm/src/devices/virtio/net/device.rs`, `read_from_mmds_or_tap`). One
/// 2 KB buffer is 2048 of the 65562, so the gate never opens: every inbound
/// frame is dropped and counted in the `no_rx_avail_buffer` metric, with no
/// error anywhere the guest can see. It presents as a NIC that transmits
/// perfectly and receives absolutely nothing.
///
/// So the default is one buffer past that threshold — 65562 rounded up to a
/// multiple of 8 — on every platform rather than under a Firecracker `cfg`.
/// QEMU does not care how large the buffer is, and one size means the receive
/// path that gets exercised daily is the one Firecracker needs.
/// `VIRTIO_NET_F_MRG_RXBUF` would let the device chain several small buffers to
/// the same total, but `virtio-drivers` does not offer that feature, so the
/// capacity has to come from a single descriptor.
///
/// See `docs/archive/AKUMA_FIRECRACKER_KVM.md` §5.1.
pub const RX_BUFFER_LEN: usize = 65_568;

/// The single receive buffer.
///
/// In BSS rather than a [`VirtioSmoltcpDevice`] field: `NetworkState` is built on the
/// kernel stack by [`init`] and then moved into `NETWORK`, so a field this size
/// would be a 64 KB stack temporary on a 96 KB system stack.
///
/// A one-slot [`FrameArena`] rather than a `static mut` since 2026-08-30. What
/// used to be an aliasing obligation on every caller ("hold `NETWORK`, take no
/// second borrow") is now the arena's borrow flag, and the window it has to
/// cover — `receive_begin` until `receive_complete`, when the device owns the
/// buffer by DMA — is exactly the life of the lease
/// `VirtioSmoltcpDevice::rx_posted` holds. See `frames.rs`.
pub(crate) static RX_ARENA: FrameArena<1, RX_BUFFER_LEN> = FrameArena::new();

/// The arena slot the single-buffer path uses. There is only one.
const RX_SLOT: usize = 0;

/// Bytes of the scratch a device that copies frames out of its own ring (the
/// Realtek, the queued wifi link, the host tests' wire) receives into. Owned
/// by the caller (`LoopbackAwareDevice`), so the frame borrows the scratch and
/// not the device, and the transmit token can borrow the device beside it.
pub(crate) const RX_SCRATCH: usize = 2048;
const _: () = assert!(RX_SCRATCH >= crate::queued::FRAME_MAX);

/// A received L2 frame on its way up to smoltcp.
pub(crate) enum RxFrame<'s> {
    /// The virtio receive slot itself, returned by the device: the frame is
    /// `lease[start .. start + len]`, and dropping the frame frees the slot for
    /// the next post. Borrows nothing, so it can travel in an `RxToken` while
    /// the device is borrowed by the `TxToken`.
    Slot { lease: FrameLease<'static, 1, RX_BUFFER_LEN>, start: usize, len: usize },
    /// Copied into the caller's scratch.
    Scratch(&'s [u8]),
}

impl RxFrame<'_> {
    /// The frame's bytes.
    #[must_use]
    pub(crate) fn bytes(&self) -> &[u8] {
        match self {
            // `start + len <= lease.len()` was checked by `akuma-virtio` at
            // completion; `get` keeps a lie from panicking regardless.
            Self::Slot { lease, start, len } => lease.get(*start..start + len).unwrap_or(&[]),
            Self::Scratch(b) => b,
        }
    }
}

pub struct VirtioSmoltcpDevice {
    inner: Nic,
    /// The single transmit buffer.
    tx_buffer: [u8; 2048],
    /// The receive buffer currently posted to the device. `akuma-virtio`'s
    /// `RxInFlight` holds the slot's lease and lets nothing reach it until the
    /// device has completed it; a completed frame then travels up to smoltcp
    /// as [`RxFrame::Slot`], and its drop frees the slot for the next post.
    rx_posted: Option<RxInFlight<1, RX_BUFFER_LEN>>,
}

impl VirtioSmoltcpDevice {
    #[must_use]
    pub const fn new(inner: Nic) -> Self {
        Self {
            inner,
            tx_buffer: [0u8; 2048],
            rx_posted: None,
        }
    }

    #[must_use]
    pub fn mac_address(&self) -> [u8; 6] {
        self.inner.mac_address()
    }

    /// Take the next received frame, if the device has one ready.
    ///
    /// The frame is the receive slot itself ([`RxFrame::Slot`], virtio header
    /// already skipped). It borrows nothing; while it lives the slot cannot be
    /// re-posted, so drop it (smoltcp's `consume` returning does) before the
    /// next call.
    ///
    /// There is one receive buffer, so every packet costs a fresh
    /// `receive_begin`. A ring of them (the `net-noalloc` feature, removed
    /// 2026-11-11) measured worse; see `docs/archive/AKUMA_FEATURE_AUDIT.md`.
    /// `pub(crate)` for `loopback::LoopbackAwareDevice`, which wraps this device
    /// and drives its receive path directly. That wrapper is the only caller.
    pub(crate) fn take_rx_frame(&mut self) -> Option<RxFrame<'static>> {
        {
            // Phase 1: ensure a receive buffer is posted to the device.
            if self.rx_posted.is_none() {
                let t = nicstat::start();
                // NOTE: do not log from here. `Device::receive` is called by
                // `iface.poll()` from inside the `NETWORK` critical section, which
                // runs with preemption disabled — see the comment above the
                // deferred `DhcpReport` emission in `poll()`. A print here spins on
                // `CONSOLE_LOCK`, and on a single-vCPU guest a holder that has been
                // preempted can never run to release it. Counters
                // (`C.rx_buffers_posted` below) are safe; console I/O is not.
                let Some(posted) = self.inner.post_rx(&RX_ARENA, RX_SLOT) else {
                    C.rx_begin_failures.fetch_add(1, Ordering::Relaxed);
                    return None;
                };
                nicstat::record_rx_begin(t);
                self.rx_posted = Some(posted);
                C.rx_buffers_posted.fetch_add(1, Ordering::Relaxed);
            }
            // Phase 2: has the device filled it?
            if self.inner.poll_receive().is_some() {
                // Phase 1 above sets `rx_posted` before we ever get here, so
                // this is `Some` by construction — but this is the per-packet
                // receive path, and a panic is not how it should report a broken
                // invariant. Drop the frame and let the next poll retry.
                let posted = self.rx_posted.take()?;
                let t = nicstat::start();
                // `complete_rx` validates `hdr_len + pkt_len` against the slot,
                // so a malformed device response cannot hand smoltcp a frame
                // that runs off the end of it.
                let done = match self.inner.complete_rx(posted) {
                    Ok(done) => done,
                    // Still the device's: keep it posted and poll again.
                    Err(Some(posted)) => {
                        self.rx_posted = Some(posted);
                        return None;
                    }
                    // A length the slot cannot hold; the slot is free again.
                    Err(None) => return None,
                };
                nicstat::record_rx_packet(t, done.frame_len);
                C.rx_frames_received.fetch_add(1, Ordering::Relaxed);
                return Some(RxFrame::Slot { lease: done.lease, start: done.header_len, len: done.frame_len });
            }
            nicstat::record_rx_empty();
            None
        }
    }

    /// Fill one outbound frame and dispose of it.
    ///
    /// `fill` writes the L2 frame into the staging region. `divert` is then
    /// handed the filled frame and returns `true` if it must **not** reach the
    /// wire — that is how loopback traffic is intercepted without this function
    /// needing to know what loopback is.
    ///
    /// Every frame goes through `NetRaw::send`, which spins until the host
    /// consumes the descriptor — 20-26 us per packet with `NETWORK` held and IRQs masked
    /// (`docs/archive/AKUMA_NET_ISSUES.md` §3.2).
    /// `pub(crate)` for the same reason as [`Self::take_rx_frame`] — the
    /// loopback wrapper diverts frames through it.
    pub(crate) fn emit_frame<R>(
        &mut self,
        len: usize,
        fill: impl FnOnce(&mut [u8]) -> R,
        divert: impl FnOnce(&[u8]) -> bool,
    ) -> R {
                {
            let end = len.min(self.tx_buffer.len());
            let res = fill(&mut self.tx_buffer[..end]);
            if divert(&self.tx_buffer[..end]) {
                return res;
            }
            let t = nicstat::start();
            let ok = self.inner.send_blocking(&self.tx_buffer[..end]);
            nicstat::record_tx(t, end, ok);
            if ok {
                C.tx_frames_sent.fetch_add(1, Ordering::Relaxed);
            } else {
                C.tx_drop_count.fetch_add(1, Ordering::Relaxed);
            }
            res
        }
    }
}

impl Device for VirtioSmoltcpDevice {
    type RxToken<'a> = VirtioRxToken;
    type TxToken<'a> = VirtioTxToken<'a>;

    fn receive(&mut self, _timestamp: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        // The frame owns its slot's lease and borrows nothing of `self`, so the
        // tx token can take `self` beside it.
        let frame = self.take_rx_frame()?;
        Some((VirtioRxToken { frame }, VirtioTxToken { dev: self }))
    }

    fn transmit(&mut self, _timestamp: Instant) -> Option<Self::TxToken<'_>> {
        Some(VirtioTxToken { dev: self })
    }

    fn capabilities(&self) -> smoltcp::phy::DeviceCapabilities {
        let mut caps = smoltcp::phy::DeviceCapabilities::default();
        caps.max_transmission_unit = 1514;
        caps
    }
}

pub struct VirtioRxToken {
    frame: RxFrame<'static>,
}

impl smoltcp::phy::RxToken for VirtioRxToken {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(self.frame.bytes())
    }
}

pub struct VirtioTxToken<'a> {
    dev: &'a mut VirtioSmoltcpDevice,
}

impl smoltcp::phy::TxToken for VirtioTxToken<'_> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        // No diversion: this device has no loopback queue.
        self.dev.emit_frame(len, f, |_| false)
    }
}
