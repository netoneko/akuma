//! The NIC's virtio-mmio interrupt and transmit-queue doorbell.
//!
//! Device-level MMIO, deliberately separate from the smoltcp `Device` impl:
//! `nic_irq_ack` runs from IRQ context, which must never take `NETWORK`.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use akuma_primitives::OnceCopy;
use akuma_virtio::mmio::InterruptAck;

// NIC interrupt
// ============================================================================

/// NIC0's interrupt acknowledge handle, captured during the stack's `init`.
///
/// Held separately from the `NetRaw` inside `NETWORK` because the IRQ
/// handler must reach it **without taking a lock**: the core it interrupted may
/// be the one holding `NETWORK`, and a handler that blocked on it would wedge
/// the machine. A lock-free `OnceCopy` of a `Copy` handle is the same discipline
/// the timer IRQ uses for the GIC (`docs/reference/subsystems/locking.md`).
/// The handle is `akuma-virtio`'s, made from the validated transport, so this
/// file no longer forms an MMIO address itself (it held the crate's last
/// `unsafe` until 2026-12-05).
static NIC_ACK: OnceCopy<InterruptAck> = OnceCopy::new();

/// Record which virtio-mmio slot the stack bound, and its MMIO base.
///
/// Called once from the stack's `init` **before** the device is moved into the
/// `NETWORK` lock: afterwards the device is only reachable under that lock, and
/// IRQ context must never take it. A concurrent `nic_irq_ack` either finds no
/// handle and returns, or finds a fully published one (`OnceCopy`).
pub fn bind(slot: u32, ack: InterruptAck) {
    NIC_ACK.set(ack);
    NIC_SLOT.store(slot, Ordering::Release);
}

/// virtio-mmio slot index of NIC0, or [`NIC_SLOT_NONE`] before [`init`].
pub(crate) static NIC_SLOT: AtomicU32 = AtomicU32::new(NIC_SLOT_NONE);
/// Sentinel for "no NIC found / not initialised yet".
pub const NIC_SLOT_NONE: u32 = u32::MAX;

/// The virtio-mmio slot NIC0 was probed at, for the kernel to derive its GIC
/// INTID from. `None` when there is no NIC or the stack has not initialised.
///
/// The kernel owns the slot-to-INTID mapping (it is a property of the machine,
/// not of this crate) — see `src/main.rs`.
#[must_use]
pub fn nic_slot() -> Option<u32> {
    match NIC_SLOT.load(Ordering::Acquire) {
        NIC_SLOT_NONE => None,
        slot => Some(slot),
    }
}

/// Acknowledge NIC0's pending interrupt. **Safe to call from IRQ context.**
///
/// Reads `InterruptStatus` and writes it straight back to `InterruptACK`, which
/// is all the virtio-mmio spec requires to de-assert a level-triggered line.
/// Deliberately does nothing else: the *value* of the NIC interrupt is that it
/// makes a `WFI` return, so the netpoll loop runs immediately instead of waiting
/// for the next scheduler tick. Draining the queue here would need `NETWORK`,
/// which this context must never take.
///
/// A no-op before [`bind`] has recorded the handle, so an early spurious
/// interrupt cannot fault.
pub fn nic_irq_ack() {
    let Some(ack) = NIC_ACK.get() else {
        return;
    };
    NIC_IRQS.fetch_add(1, Ordering::Relaxed);
    ack.ack();
}


/// Count of NIC interrupts taken. The first thing to check when a latency fix
/// that depends on the interrupt does not move: if this is 0, the SPI never
/// reached the CPU and the stack is still tick-driven.
static NIC_IRQS: AtomicU64 = AtomicU64::new(0);

/// How many NIC interrupts have been taken since boot.
#[must_use]
pub fn nic_irq_count() -> u64 {
    NIC_IRQS.load(Ordering::Relaxed)
}
