// SPDX-License-Identifier: BSD-2-Clause
//! MediaTek MT79xx USB Bluetooth bring-up.
//!
//! An MT7925 Bluetooth controller enumerates with no firmware running the
//! Bluetooth function: before it answers standard HCI, the host must read its
//! chip id over a vendor control request, download the matching
//! `BT_RAM_CODE_MT7925_1_<n>_hdr.bin` section by section as WMT ("wireless
//! management task") commands tunnelled in HCI vendor command `0xfc6f`, and
//! switch the Bluetooth function on. WMT answers do not arrive on the
//! interrupt endpoint like ordinary events; the host collects each one with a
//! vendor control-IN request, retried until the controller has one ready.
//!
//! This crate is that sequence, translated from MediaTek's ISC-licensed
//! `btmtk.c` (Linux v6.18) — see `PROVENANCE.md` — over a [`Bus`] that
//! performs control transfers. It never sees the interrupt or bulk endpoints:
//! once [`setup::setup`] returns, the controller is a standard HCI controller
//! and belongs to `akuma-bt-hci`'s transport.
//!
//! | module | what | licence |
//! |---|---|---|
//! | [`regs`] | register addresses, vendor request encodings | ISC |
//! | [`fw`] | the `_hdr.bin` container, the firmware file name | ISC |
//! | [`wmt`] | WMT command framing, event decode | ISC |
//! | [`setup`] | `setup`, `subsys_reset`, `shutdown` | ISC |
//! | this file, the simulator | the `Bus` and `Firmware` seams | BSD-2-Clause |
#![no_std]
#![forbid(unsafe_code)]

pub mod fw;
pub mod regs;
pub mod setup;
pub mod wmt;

#[cfg(test)]
mod sim;

/// The control endpoint of one MediaTek USB Bluetooth controller.
pub trait Bus {
    /// The transport's error.
    type Error: core::fmt::Debug;

    /// One control transfer: `setup` is the 8-byte setup packet, `data` the
    /// data stage (written for OUT, filled for IN; empty for none). Returns the
    /// bytes actually transferred.
    ///
    /// # Errors
    /// Whatever the transport reports: a stall, a timeout, a gone device.
    fn control(&mut self, setup: [u8; 8], data: &mut [u8]) -> Result<usize, Self::Error>;

    /// Wait at least `us` microseconds.
    fn delay_us(&mut self, us: u32);
}

/// A firmware file, read in place.
pub trait Firmware {
    /// Its size in bytes.
    fn len(&self) -> usize;

    /// Is it empty?
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Fill `buf` from byte `offset`. `false` if the range is not readable.
    fn read_at(&mut self, offset: usize, buf: &mut [u8]) -> bool;
}

impl Firmware for &[u8] {
    fn len(&self) -> usize {
        <[u8]>::len(self)
    }

    fn read_at(&mut self, offset: usize, buf: &mut [u8]) -> bool {
        match self.get(offset..offset.saturating_add(buf.len())) {
            Some(src) => {
                buf.copy_from_slice(src);
                true
            }
            None => false,
        }
    }
}

/// Why the bring-up stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error<E> {
    /// The control transfer failed.
    Bus(E),
    /// The controller never produced the WMT event for this operation.
    WmtTimeout(u8),
    /// A WMT event arrived for another operation (expected, got).
    WmtWrongOp(u8, u8),
    /// A WMT event too short to decode.
    WmtMalformed,
    /// The firmware said no to a download (the status it gave).
    PatchStatus(wmt::Status),
    /// A register read returned fewer than four bytes.
    ShortRead(u32),
    /// The firmware file is not a container this code understands.
    Firmware(&'static str),
    /// The chip id is not one this crate drives.
    Unsupported(u32),
    /// The subsystem reset never reported done.
    ResetTimeout,
}
