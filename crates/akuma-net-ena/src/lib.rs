//! Amazon Elastic Network Adapter (ENA) — the device protocol and the
//! driver, as pure logic. No MMIO or DMA accesses occur in this crate: the
//! kernel glue (`akuma-net-nic` behind the `ena` feature) supplies a mapped
//! register BAR and DMA-backed regions; the `model` feature supplies a
//! simulated device so the whole bring-up and datapath protocol runs in host
//! tests, the way `akuma-net-rtl8169` is tested against `FakeChip`.
//!
//! Register fields and entry layouts follow AWS's `ena_regs_defs.h`,
//! `ena_admin_defs.h`, `ena_eth_io_defs.h` and `ena_common_defs.h`, revision
//! `77facd6719172a5f39ea5c810b126a8b40b7e4fe`. See `AWS-LICENSE`.
//!
//! # Reading order
//!
//! * [`regs`] — the register file and its bit fields;
//! * [`mem`] — the [`mem::DmaMem`]/[`mem::Mems`] traits every ring is
//!   expressed through;
//! * [`admin`] — the admin queue protocol (commands, completions, features,
//!   AENQ);
//! * [`datapath`] — TX/RX descriptors and their completions;
//! * [`device`] — the driver: reset → admin queue → identity → queue pair →
//!   polled packet I/O;
//! * [`model`] (feature `model`) — a simulated ENA device for host tests.
//!
//! # Scope
//!
//! One interface, one TX/RX queue pair, polling everywhere, no checksum
//! offloads, no LLQ, no RSS, no interrupt moderation — the first milestone
//! from `docs/archive/AWS_ENA_DRIVER.md`. On an EC2 Nitro instance that is
//! exactly the shape of a `t3.nano`'s single ENA function.

#![no_std]
#![forbid(unsafe_code)]

pub mod admin;
pub mod datapath;
pub mod device;
pub mod mem;
pub mod regs;
#[cfg(feature = "model")]
pub mod model;

pub use device::{Device, Error, ProbeInfo, Regs, TxError};
pub use mem::{DmaMem, Mems};

/// Cursor for ENA rings whose entries carry a phase bit.
///
/// The caller must initialize the backing ring to zero, check the phase before
/// consuming a completion, and synchronize DMA before reading its payload.
/// (Retained as the crate's first public primitive; the driver proper now
/// derives index+phase from total counts — see `device::Device`.)
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RingCursor {
    depth: u16,
    index: u16,
    phase: bool,
}

impl RingCursor {
    #[must_use]
    pub const fn new(depth: u16) -> Option<Self> {
        if depth == 0 || !depth.is_power_of_two() {
            None
        } else {
            Some(Self { depth, index: 0, phase: true })
        }
    }

    #[must_use]
    pub const fn index(&self) -> u16 {
        self.index
    }

    #[must_use]
    pub const fn phase(&self) -> bool {
        self.phase
    }

    pub fn advance(&mut self) {
        self.index += 1;
        if self.index == self.depth {
            self.index = 0;
            self.phase = !self.phase;
        }
    }
}

/// Index of a total count in a ring of `depth` (a power of two).
#[must_use]
pub const fn idx_of(total: u16, depth: usize) -> u16 {
    total & (depth as u16 - 1)
}

/// Phase of a total count in a ring of `depth`: the first pass over the ring
/// carries phase **true** (the device initialises every ring's phase to 1),
/// flipping on every wrap. The AENQ is the exception — its head starts at
/// `depth` (see `device::Device::poll_aenq`).
#[must_use]
pub const fn phase_of(total: u16, depth: usize) -> bool {
    (total >> (depth as u32).trailing_zeros()) & 1 == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_phase_changes_only_on_wrap() {
        assert_eq!(RingCursor::new(3), None);
        let mut cursor = RingCursor::new(2).unwrap();
        assert_eq!((cursor.index(), cursor.phase()), (0, true));
        cursor.advance();
        assert_eq!((cursor.index(), cursor.phase()), (1, true));
        cursor.advance();
        assert_eq!((cursor.index(), cursor.phase()), (0, false));
        cursor.advance();
        cursor.advance();
        assert_eq!((cursor.index(), cursor.phase()), (0, true));
    }

    #[test]
    fn totals_derive_index_and_phase_like_the_cursor() {
        // 512-deep ring: wraps at 512, phase flips per pass.
        for pass in 0u32..4 {
            for i in 0u16..512 {
                let total = pass * 512 + u32::from(i);
                assert_eq!(idx_of(total as u16, 512), i);
                assert_eq!(phase_of(total as u16, 512), pass % 2 == 0);
            }
        }
        // u16 wrap-around stays coherent for every power-of-two depth ≤ 512:
        // 65536 is a whole number of passes, so the phase resumes correctly.
        for depth in [8usize, 16, 32, 64, 128, 256, 512] {
            let t = u16::MAX;
            let t2 = t.wrapping_add(1);
            assert_eq!(idx_of(t2, depth), idx_of(0, depth));
            assert_eq!(phase_of(t2, depth), phase_of(0, depth));
        }
    }
}
