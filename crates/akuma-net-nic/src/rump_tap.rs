//! Raw L2 packet path for the kernel `rump` feature.
//!
//! Binds a **second** virtio-net device (NIC1) and exposes raw Ethernet
//! frame send/recv, completely bypassing smoltcp. The kernel surfaces this as a
//! `/dev/net/tap0` char device whose `read()`/`write()` move whole frames, so a
//! userspace rump kernel's stock Linux `virtif` backend can drive the NetBSD
//! TCP/IP stack over it.
//!
//! This module is the **hardware** half: it implements [`akuma_rump::RawNic`]
//! over `akuma_virtio::net::NetRaw` (real DMA into the caller's frame buffers) and owns the
//! global instance. The **device-independent** orchestration — NIC selection,
//! the RX two-phase state machine, the malformed-length bounds guard — lives in
//! the `akuma-rump` crate, where it is unit-tested on the host with a mock NIC.
//!
//! NIC0 stays owned by smoltcp (the native stack); `init()` claims the second
//! virtio-net (the plan's §4 option A — dedicated second NIC). When no second
//! NIC is present (the default QEMU command line), `init()` returns `Err` and
//! the tap device never becomes ready; `/dev/net/tap0` then returns `ENODEV`.

use core::sync::atomic::{AtomicBool, Ordering};
use spinning_top::Spinlock;
use akuma_virtio::net::{NetRaw, RxInFlight, RxNotDone};
use crate::frames::FrameArena;
use akuma_rump::{FRAME_BUF, NicError, RawNic, TapNic};

/// The tap's receive buffer: the device writes here, never into a caller's
/// buffer. One slot, posted at a time.
static TAP_RX: FrameArena<1, FRAME_BUF> = FrameArena::new();

/// The real raw NIC: a virtio-net device behind the safe [`RawNic`] trait, so
/// the `akuma-rump` orchestration (and its host tests) need no virtio
/// knowledge.
///
/// The trait passes a `&mut [u8]` to `receive_begin`, and a safe function
/// cannot hand a caller's buffer to DMA (it could be freed under the device).
/// So the device receives into [`TAP_RX`], held by `akuma-virtio`'s
/// `RxInFlight` until completion, and `receive_complete` copies the result
/// into the caller's buffer at the same offsets. One copy of at most
/// [`FRAME_BUF`] bytes per frame; the tap path copies the frame out to
/// userspace anyway.
struct VirtioRawNic {
    inner: NetRaw,
    rx: Option<RxInFlight<1, FRAME_BUF>>,
}

impl VirtioRawNic {
    fn mac(&self) -> [u8; 6] {
        self.inner.mac_address()
    }
}

impl RawNic for VirtioRawNic {
    fn receive_begin(&mut self, _buf: &mut [u8]) -> Result<u16, NicError> {
        if self.rx.is_some() {
            return Err(NicError);
        }
        let lease = TAP_RX.lease(0).ok_or(NicError)?;
        let rx = self.inner.receive_begin(lease).map_err(|_| NicError)?;
        let token = rx.token();
        self.rx = Some(rx);
        Ok(token)
    }
    fn poll_receive(&mut self) -> bool {
        self.inner.poll_receive().is_some()
    }
    fn receive_complete(&mut self, token: u16, buf: &mut [u8]) -> Result<(usize, usize), NicError> {
        let rx = self.rx.take().ok_or(NicError)?;
        if rx.token() != token {
            self.rx = Some(rx);
            return Err(NicError);
        }
        let done = match self.inner.receive_complete(rx) {
            Ok(done) => done,
            Err(RxNotDone::InFlight(_, rx)) => {
                self.rx = Some(rx);
                return Err(NicError);
            }
            Err(RxNotDone::Bad(..)) => return Err(NicError),
        };
        let end = done.header_len + done.frame_len;
        let dst = buf.get_mut(..end).ok_or(NicError)?;
        dst.copy_from_slice(&done.lease[..end]);
        Ok((done.header_len, done.frame_len))
    }
    fn send(&mut self, frame: &[u8]) -> Result<(), NicError> {
        self.inner.send(frame).map_err(|_| NicError)
    }
}

static TAP: Spinlock<Option<TapNic<VirtioRawNic>>> = Spinlock::new(None);
static READY: AtomicBool = AtomicBool::new(false);

/// Bind NIC1 to the tap path.
///
/// Probes the virtio-mmio slots for their device ids, then asks `akuma-rump`
/// which address is the **second** virtio-net (the first is smoltcp's NIC0).
/// Returns the NIC1 MAC on success, or `Err` if no second virtio-net exists.
pub fn init() -> Result<[u8; 6], &'static str> {
    // Probe device ids (hardware-bound) and let akuma-rump pick the slot.
    let slots = akuma_virtio::probe::scan();

    let addr = akuma_rump::select_second_net_addr(&slots)
        .ok_or("tap: no second virtio-net (NIC1) device found")?;
    init_at(addr)
}

/// Bind the tap path to a SPECIFIC virtio-mmio slot address, instead of auto-selecting the
/// second virtio-net.
///
/// Used when a core owns a dedicated NIC at a known slot — the rump-on-secondary experiment
/// binds the NIC on `virtio-mmio-bus.5` (docs/MULTIKERNEL_NETWORKING_EXPERIMENT.md Stage 0/1).
/// Returns the NIC MAC on success.
pub fn init_at(addr: usize) -> Result<[u8; 6], &'static str> {
    let transport = akuma_virtio::probe::transport_at_slot(addr)
        .ok_or("tap: not a virtio-mmio slot, or transport init failed")?;
    let inner = NetRaw::new(transport).map_err(|_| "tap: virtio-net init failed")?;

    let nic = VirtioRawNic { inner, rx: None };
    let mac = nic.mac();
    *TAP.lock() = Some(TapNic::new(nic));
    READY.store(true, Ordering::Release);
    Ok(mac)
}

/// Whether NIC1 was found and bound (i.e. `/dev/net/tap0` is usable).
#[must_use]
pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

/// Pull one received L2 frame into `buf`. `Some(len)` if a frame was available
/// (truncated to `buf.len()`), `None` if none ready (caller → `EAGAIN`).
pub fn read_frame(buf: &mut [u8]) -> Option<usize> {
    let mut guard = TAP.lock();
    guard.as_mut()?.read_frame(buf)
}

/// Non-consuming readiness check for `poll`/`ppoll` on `/dev/net/tap0`.
///
/// Reports whether a frame is waiting without taking it, so a following
/// `read_frame` still sees the same pending frame. Returns `false` (not just
/// "no data") if the tap was never bound.
pub fn has_frame() -> bool {
    let mut guard = TAP.lock();
    guard.as_mut().is_some_and(akuma_rump::TapNic::has_frame)
}

/// Blocking variant of [`read_frame`]: wait until a frame is available, then return it.
///
/// Cooperative — re-polls the tap and yields the CPU to the scheduler between attempts
/// (Akuma's net is poll-based, no RX IRQ), so the calling thread (the rump virtif RX
/// kthread) sleeps efficiently instead of busy-waiting. Returns `None` only if
/// interrupted, or if `timeout_us` elapses with no frame.
pub fn read_frame_blocking(buf: &mut [u8], timeout_us: Option<u64>) -> Option<usize> {
    let rt = akuma_primitives::net_runtime::runtime();
    let start = (rt.uptime_us)();
    loop {
        if let Some(n) = read_frame(buf) {
            return Some(n);
        }
        if (rt.is_current_interrupted)() {
            return None;
        }
        if let Some(t) = timeout_us
            && (rt.uptime_us)() - start > t {
                return None;
            }
        // Drop the Big Kernel Lock across the wait under shared-kernel SMP (same freeze
        // class as the socket/DNS waits). Rump is not in the devbox-smoltcp default path,
        // but keep the idiom consistent so it's correct if rump ever runs under smp-shared.
        (rt.blocking_relax)();
    }
}

/// Transmit one raw L2 (Ethernet) frame. Returns the bytes accepted on success.
pub fn write_frame(frame: &[u8]) -> Result<usize, &'static str> {
    let mut guard = TAP.lock();
    let tap = guard.as_mut().ok_or("tap: not ready")?;
    tap.write_frame(frame).map_err(|_| "tap: send failed")
}
