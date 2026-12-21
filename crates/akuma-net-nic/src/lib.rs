//! The virtio-net device: DMA buffers, the raw NIC wrapper, and smoltcp's
//! `Device` impls.
//!
//! # What this crate is for
//!
//! The NIC side of networking, split out of `akuma-net` on 2026-08-30 to hold
//! all of networking's `unsafe` in one place (`docs/archive/AKUMA_NET_SPLIT.md`
//! §5.1c). Since 2026-12-05 it holds none and carries
//! `#![forbid(unsafe_code)]`: each obligation moved to the crate that owns the
//! fact (`docs/archive/AKUMA_NET_NIC_FORBID.md`).
//!
//! # The one obligation, and where it is discharged
//!
//! > A buffer handed to the device is owned by it — written by DMA — until the
//! > matching completion. It must stay allocated, at a fixed address, and
//! > untouched by the driver for that whole window.
//!
//! `akuma-virtio`'s receive takes a `'static` [`frames::FrameLease`] (a slot of
//! a BSS [`frames::FrameArena`]) and holds it in an opaque `RxInFlight` until
//! completion; dropped early, the slot leaks rather than being reused under
//! the device. [`nic`] and the rump tap use that. A received frame travels to
//! smoltcp as the slot's lease itself, or as a copy in a scratch buffer the
//! receive token borrows beside the transmit token's borrow of the device — so
//! no token is built from a raw pointer. The NIC interrupt is acknowledged
//! through `akuma_virtio::mmio::InterruptAck`.
//!
//! # Why smoltcp is here
//!
//! Because the `Device` impls are: their tokens are built from this crate's
//! frame types, which is what made the old `RxToken`-construction `unsafe`
//! sites removable here.
//!
//! The first draft kept this crate smoltcp-free so a future rump backend could
//! share it. That was protecting a consumer that does not exist: the device
//! cluster has exactly one user, and `rump_tap` reaches the hardware through
//! `akuma_rump::RawNic` on a completely separate path. If a second backend ever
//! wants these buffers, split [`frames`] out then — it has no smoltcp in it.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

/// Re-exported so `crate::safe_print!(…)` resolves here as it does in the
/// sibling crates.
pub use akuma_primitives::safe_print;

pub mod counters;
pub use akuma_dma::frames;
pub mod ifstats;
pub mod ingress;
pub mod nic;
pub mod nicstat;
pub mod irq;
#[cfg(feature = "smoltcp")]
pub mod device;
#[cfg(feature = "smoltcp")]
pub mod loopback;
/// A link that meets the stack at two frame queues (`ExternalDevice::Queued`).
pub mod queued;
#[cfg(feature = "rump")]
pub mod rump_tap;

/// The Realtek RTL8169/8168 glue — MMIO + DMA (through `akuma-dma` and
/// `MmioWindow`) behind the `rtl8169` feature. Off for every target but amd64 bare metal.
#[cfg(feature = "rtl8169")]
pub mod rtl8169;

/// The Amazon ENA glue — MMIO + DMA behind the `ena` feature, for EC2 Nitro
/// instances. Same split as `rtl8169`: the logic lives in `akuma-net-ena`.
#[cfg(feature = "ena")]
pub mod ena;

#[cfg(feature = "smoltcp")]
pub use device::{VirtioSmoltcpDevice, VirtioRxToken, VirtioTxToken, RX_BUFFER_LEN};
#[cfg(feature = "smoltcp")]
pub use loopback::{
    ExternalDevice, LoopbackAwareDevice, LoopbackAwareRxToken, LoopbackAwareTxToken,
    loopback_drop_count, martian_drop_count,
};
#[cfg(feature = "rtl8169")]
pub use rtl8169::Rtl8169Device;
#[cfg(feature = "ena")]
pub use ena::EnaDevice;
pub use irq::{bind as nic_bind, nic_irq_ack, nic_irq_count, nic_slot, NIC_SLOT_NONE};
pub use nic::{Nic, NetDev};
pub use counters::{canaries_intact, counter_block_addr, isr_history, link_state,
    rx_counters, tx_drop_count, tx_frames_completed, tx_frames_sent, tx_stalls};
