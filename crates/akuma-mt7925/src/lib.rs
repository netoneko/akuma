//! Pure bring-up logic for yoga7's wifi card, the MediaTek MT7925
//! (`14c3:7925`, Linux's `mt7925e`): everything the driver needs that is not
//! an MMIO access or a DMA buffer.
//!
//! # Why this exists
//!
//! Stage W1 of the port (`docs/archive/AKUMA_WIFI_MT7925.md` § 6): take the
//! card from Linux's hands (or from power-on), set up its DMA rings, push the
//! ROM patch and the RAM code, see the firmware report itself ready and ask it
//! for its capabilities, MAC address included. The split is `akuma-rtw89`'s:
//! the register file and the DMA memory stay in
//! `crates/akuma-drivers-amd64/src/mt7925.rs`, and the sequence lives here,
//! under `forbid(unsafe_code)`, behind [`Bus`] and [`Mem`], with host tests.
//!
//! | module | decides |
//! |---|---|
//! | [`regs`] | register addresses and bits, named as mt76 names them |
//! | [`hw`] | the chip-address → BAR-offset translation (`mt7925_rr/wr/rmw`), and the read-modify-write and poll helpers on top of it |
//! | [`dma`] | the WFDMA descriptor, the ring registers, the host half of a TX and an RX ring |
//! | [`fw`] | the ROM-patch header and sections, the RAM-code trailer and regions, the download modes |
//! | [`mcu`] | command framing (the legacy and the UNI header), event parsing, the sequence counter, command ids |
//! | [`bringup`] | probe, DMA init, firmware download, `fw ready`, the NIC capability query |
//!
//! # Where the sequence comes from
//!
//! Two sources, checked against each other. mt76 as FreeBSD carries it
//! (`sys/contrib/dev/mediatek/mt76/` at FreeBSD `7a5d7dfa3f50`, Linux v7.0
//! underneath; `docs/archive/AKUMA_WIFI_MT7925.md` § 3) says what each step
//! means. A register trace of Linux 6.16's `mt7925e` loading **this** card on
//! yoga7 (`overlays/yoga7/w0-trace.sh`, run `20261128-185512-load`) says what
//! it actually wrote, read and polled, in order. `tests/golden/` holds the
//! configuration accesses of that trace from probe to the firmware reporting
//! ready, and `tests/golden_trace.rs` replays [`bringup`] against it. The
//! ring traffic — indices, descriptors, the firmware chunks themselves, the
//! commands and their answers — travels by DMA or is interleaved with Linux's
//! interrupt handler, and is checked by `tests/sim_chip.rs` against the
//! commands and events the same run recorded.
//!
//! Only the MT7925 PCIe path is here. mt76 serves a dozen chips and three
//! buses through per-chip branches; each function in [`bringup`] is the
//! MT7925/PCIe arm of its namesake, with the others left out.
//!
//! # mt76's notice (BSD-3-Clause-Clear)
//!
//! Copyright (C) 2016, 2018 Felix Fietkau <nbd@nbd.name>; Copyright (C) 2019
//! Lorenzo Bianconi <lorenzo.bianconi83@gmail.com>; Copyright (C) 2020, 2023
//! MediaTek Inc. All rights reserved. Redistribution and use in source and
//! binary forms, with or without modification, are permitted (subject to the
//! limitations in the disclaimer below) provided that the following conditions
//! are met: (1) redistributions of source code must retain the above copyright
//! notice, this list of conditions and the following disclaimer;
//! (2) redistributions in binary form must reproduce the above copyright
//! notice, this list of conditions and the following disclaimer in the
//! documentation and/or other materials provided with the distribution;
//! (3) neither the name of the copyright holder nor the names of its
//! contributors may be used to endorse or promote products derived from this
//! software without specific prior written permission. NO EXPRESS OR IMPLIED
//! LICENSES TO ANY PARTY'S PATENT RIGHTS ARE GRANTED BY THIS LICENSE. THIS
//! SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND
//! ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
//! IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
//! ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE
//! LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR
//! CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF
//! SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
//! INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN
//! CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE)
//! ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE
//! POSSIBILITY OF SUCH DAMAGE.

#![no_std]
#![forbid(unsafe_code)]

pub mod bringup;
pub mod dma;
pub mod fw;
pub mod hw;
pub mod mcu;
pub mod regs;
pub mod join;
pub mod scan;
pub mod station;
pub mod tokens;
pub mod tx;

/// The card's register file as the driver sees it: 32-bit accesses at
/// offsets into BAR0 (2 MiB), plus a way to wait.
///
/// Every access the MT7925 driver makes is 32 bits wide — the W0 trace has no
/// other width — so unlike `akuma_rtw89::Bus` there are no byte or half-word
/// forms. Offsets are **BAR offsets**; chip addresses (`0x7c060010`, ...) are
/// translated by [`hw::Hw`] first, exactly as `mt7925_rr` does.
pub trait Bus {
    fn rr(&mut self, off: u32) -> u32;
    fn wr(&mut self, off: u32, v: u32);
    /// Wait at least `us` microseconds.
    fn delay_us(&mut self, us: u32);
}

/// A region of DMA memory the driver owns, named by what it holds.
///
/// Descriptor rings and buffer pools, each a fixed number of fixed-size
/// slots (`dma::layout`). The glue backs each with a page-aligned static below
/// 4 GiB (the card is a 32-bit DMA master: mt76 sets a 32-bit mask).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Region {
    /// TX ring 0 (data, `MT7925_TXQ_BAND0`): descriptors.
    Tx0Desc,
    /// TX ring 0's frame slots (word block + frame).
    Tx0Buf,
    /// TX ring 15 (`MT7925_TXQ_MCU_WM`, commands): descriptors.
    WmDesc,
    /// TX ring 16 (`MT7925_TXQ_FWDL`, firmware chunks): descriptors.
    FwdlDesc,
    /// RX ring 0 (`MT7925_RXQ_MCU_WM`, events): descriptors.
    EvtDesc,
    /// RX ring 2 (`MT7925_RXQ_BAND0`, frames): descriptors.
    RxDesc,
    /// Command buffers, one per in-flight command.
    WmBuf,
    /// Firmware-chunk buffers.
    FwdlBuf,
    /// Event buffers.
    EvtBuf,
    /// Frame buffers.
    RxBuf,
}

/// DMA memory: the regions of [`Region`], read and written a word or a run of
/// bytes at a time, with their bus addresses.
///
/// Reads of memory the **device** writes (an RX descriptor's `ctrl`, an event
/// buffer) must not be cached across a poll; the glue implements these with
/// volatile accesses, and nothing here holds a slice over DMA memory.
pub trait Mem {
    /// Bus address of byte `off` of `r`. Below 4 GiB, checked by the glue.
    fn addr(&self, r: Region, off: usize) -> u32;
    fn read32(&self, r: Region, off: usize) -> u32;
    fn write32(&mut self, r: Region, off: usize, v: u32);
    fn read(&self, r: Region, off: usize, out: &mut [u8]);
    fn write(&mut self, r: Region, off: usize, data: &[u8]);
    /// Order every write to DMA memory before a later doorbell (`wmb()`).
    /// x86 stores are ordered; the glue makes this a compiler fence.
    fn fence(&mut self);
}

/// Linux's `FIELD_PREP`: `val` shifted into `mask`.
#[must_use]
pub const fn field_prep(mask: u32, val: u32) -> u32 {
    (val << mask.trailing_zeros()) & mask
}

/// Linux's `FIELD_GET`.
#[must_use]
pub const fn field_get(mask: u32, v: u32) -> u32 {
    (v & mask) >> mask.trailing_zeros()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_helpers_match_linux() {
        assert_eq!(field_prep(0x3fff_0000, 0x44), 0x0044_0000);
        assert_eq!(field_get(0xffff_0000, 0x7001_184d), 0x7001);
        assert_eq!(field_prep(0x30, 3), 0x30);
    }
}
