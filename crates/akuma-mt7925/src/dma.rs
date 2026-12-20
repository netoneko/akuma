//! WFDMA: descriptors, ring registers and the host half of the rings.
//!
//! The 16-byte descriptor (`struct mt76_desc`), a ring's four
//! registers (`struct mt76_queue_regs`), and the host half of a TX and an RX
//! ring (`mt76_dma_alloc_queue`, `mt76_dma_add_buf`, `mt76_dma_kick_queue`,
//! `mt76_dma_dequeue`, `mt76_dma_rx_fill_buf`).
//!
//! # Ring sizes and buffer pools
//!
//! The rings have Linux's sizes (`MT7925_*_RING_SIZE`), because the size is
//! a register the W0 trace checks. The **buffers** behind them do not: mt76
//! gives every RX entry its own page-pool buffer (511 event + 1535 frame
//! buffers, 4 MiB), where this gives an RX ring `K` buffers and entry `i` the
//! buffer `i % K`. That is safe because the chip only ever owns the entries
//! between its DMA index and the host's CPU index, and [`RxRing`] never lets
//! that window exceed `K`: an entry is handed to the chip only after the entry
//! `K` behind it — the previous user of its buffer — was consumed.

use crate::{Bus, Mem, Region, field_get, field_prep};

/// Bytes per descriptor.
pub const DESC: usize = 16;

/// `MT_DMA_CTL_SD_LEN1`, `MT_DMA_CTL_LAST_SEC1`, `MT_DMA_CTL_SD_LEN0`,
/// `MT_DMA_CTL_LAST_SEC0`, `MT_DMA_CTL_DMA_DONE` (`dma.h`).
pub const CTL_SD_LEN1: u32 = 0x0000_3fff;
pub const CTL_LAST_SEC1: u32 = 1 << 14;
pub const CTL_SD_LEN0: u32 = 0x3fff_0000;
pub const CTL_LAST_SEC0: u32 = 1 << 30;
pub const CTL_DMA_DONE: u32 = 1 << 31;

/// One ring's place in DMA memory and in the register file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RingSpec {
    /// The ring's descriptors.
    pub desc: Region,
    /// Its buffer pool.
    pub buf: Region,
    /// Base of its four registers: `ring_base + 0x10 * hw_idx`.
    pub regs: u32,
    /// Entries (Linux's size; the `ring_size` register).
    pub ndesc: u16,
    /// Buffers in the pool.
    pub slots: u16,
    /// Bytes per buffer.
    pub slot_bytes: u16,
}

impl RingSpec {
    #[must_use]
    pub const fn desc_bytes(&self) -> usize {
        self.ndesc as usize * DESC
    }
    #[must_use]
    pub const fn buf_bytes(&self) -> usize {
        self.slots as usize * self.slot_bytes as usize
    }
}

/// The five rings, as `mt7925_dma_init` sets them up.
pub mod layout {
    use super::RingSpec;
    use crate::{Region, regs};

    /// TX ring 0, frames (`MT7925_TXQ_BAND0`, 2048).
    ///
    /// A slot holds a frame's TX word block and, after it, the frame (`tx`);
    /// slot `i` is token `i`, busy until the card's TX-free notification
    /// returns it ([`crate::tokens`]). 256 slots, 512 KiB: 64 ran out in bursts.
    pub const TX0: RingSpec = RingSpec {
        desc: Region::Tx0Desc,
        buf: Region::Tx0Buf,
        regs: regs::TX_RING_BASE,
        ndesc: 2048,
        slots: 256,
        slot_bytes: 2048,
    };
    /// TX ring 15, commands (`MT7925_TXQ_MCU_WM`, 256). Commands are at most
    /// 1450 bytes in the W0 runs; a slot holds a 4 KiB `max_len` one.
    pub const WM: RingSpec = RingSpec {
        desc: Region::WmDesc,
        buf: Region::WmBuf,
        regs: regs::TX_RING_BASE + 0x10 * 15,
        ndesc: 256,
        slots: 8,
        slot_bytes: 4096,
    };
    /// TX ring 16, firmware chunks (`MT7925_TXQ_FWDL`, 128), 4096 bytes each
    /// (`max_len` in `mt76_connac2_load_patch`).
    pub const FWDL: RingSpec = RingSpec {
        desc: Region::FwdlDesc,
        buf: Region::FwdlBuf,
        regs: regs::TX_RING_BASE + 0x10 * 16,
        ndesc: 128,
        slots: 16,
        slot_bytes: 4096,
    };
    /// RX ring 0, events (`MT7925_RXQ_MCU_WM`, 512), `MT_RX_BUF_SIZE` buffers.
    pub const EVT: RingSpec = RingSpec {
        desc: Region::EvtDesc,
        buf: Region::EvtBuf,
        regs: regs::RX_RING_BASE,
        ndesc: 512,
        slots: 32,
        slot_bytes: 2048,
    };
    /// RX ring 2, frames (`MT7925_RXQ_BAND0`, 1536).
    pub const RX: RingSpec = RingSpec {
        desc: Region::RxDesc,
        buf: Region::RxBuf,
        regs: regs::RX_RING_BASE + 0x10 * 2,
        ndesc: 1536,
        slots: 128,
        slot_bytes: 2048,
    };
}

/// Ring register offsets within a ring's block (`struct mt76_queue_regs`).
pub const Q_DESC_BASE: u32 = 0x0;
pub const Q_RING_SIZE: u32 = 0x4;
pub const Q_CPU_IDX: u32 = 0x8;
pub const Q_DMA_IDX: u32 = 0xc;

/// `mt76_dma_alloc_queue` → `mt76_dma_queue_reset(reset_idx = true)`.
///
/// Every descriptor marked done, both indices zeroed, then `mt76_dma_sync_idx`
/// (base, size, and a read of the DMA index). Returns that index, which is
/// where both host cursors start. Ring registers are BAR offsets written with
/// plain `writel` in mt76 (`Q_WRITE`), so this goes to the [`Bus`] directly.
pub fn alloc(bus: &mut impl Bus, mem: &mut impl Mem, spec: &RingSpec) -> u16 {
    for i in 0..spec.ndesc as usize {
        mem.write32(spec.desc, i * DESC + 4, CTL_DMA_DONE);
    }
    bus.wr(spec.regs + Q_CPU_IDX, 0);
    bus.wr(spec.regs + Q_DMA_IDX, 0);
    bus.wr(spec.regs + Q_DESC_BASE, mem.addr(spec.desc, 0));
    bus.wr(spec.regs + Q_RING_SIZE, u32::from(spec.ndesc));
    (bus.rr(spec.regs + Q_DMA_IDX) % u32::from(spec.ndesc)) as u16
}

/// Why a ring refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RingError {
    /// Every buffer is still the chip's.
    Full,
    /// Larger than a buffer.
    TooLong,
}

/// The host half of a TX ring whose buffers are its own pool (WM, FWDL).
#[derive(Clone, Copy, Debug)]
pub struct TxRing {
    pub spec: RingSpec,
    /// Next entry to fill (`q->head`).
    head: u16,
    /// Oldest entry the chip may not have consumed yet (`q->tail`).
    tail: u16,
}

impl TxRing {
    #[must_use]
    pub const fn new(spec: RingSpec, start: u16) -> Self {
        Self { spec, head: start, tail: start }
    }

    #[must_use]
    pub const fn head(&self) -> u16 {
        self.head
    }

    fn in_flight(&self) -> u16 {
        (self.head + self.spec.ndesc - self.tail) % self.spec.ndesc
    }

    /// `mt76_dma_tx_cleanup` without the frees: move `tail` up to the chip's
    /// DMA index. Returns entries still in flight.
    pub fn reap(&mut self, bus: &mut impl Bus) -> u16 {
        let dma = (bus.rr(self.spec.regs + Q_DMA_IDX) % u32::from(self.spec.ndesc)) as u16;
        // Only move forward over entries actually in flight.
        let ahead = (dma + self.spec.ndesc - self.tail) % self.spec.ndesc;
        if ahead <= self.in_flight() {
            self.tail = dma;
        }
        self.in_flight()
    }

    /// Copy `parts`, back to back, into the next buffer and hand it to the
    /// chip (the parts let a header and its body go straight into DMA memory
    /// without being assembled on the stack first):
    /// `mt76_dma_tx_queue_skb_raw` (one buffer, `info` 0) and
    /// `mt76_dma_kick_queue`.
    ///
    /// # Errors
    ///
    /// [`RingError::TooLong`] past a buffer, [`RingError::Full`] while
    /// every buffer is in flight (call [`TxRing::reap`]).
    pub fn push(&mut self, bus: &mut impl Bus, mem: &mut impl Mem, parts: &[&[u8]]) -> Result<u16, RingError> {
        let total: usize = parts.iter().map(|p| p.len()).sum();
        if total > self.spec.slot_bytes as usize {
            return Err(RingError::TooLong);
        }
        if self.in_flight() >= self.spec.slots.min(self.spec.ndesc - 1) {
            return Err(RingError::Full);
        }
        let idx = self.head;
        let slot = (idx % self.spec.slots) as usize * self.spec.slot_bytes as usize;
        let mut at = slot;
        for p in parts {
            mem.write(self.spec.buf, at, p);
            at += p.len();
        }
        let d = idx as usize * DESC;
        let len = total as u32;
        mem.write32(self.spec.desc, d, mem.addr(self.spec.buf, slot));
        mem.write32(self.spec.desc, d + 8, 0);
        mem.write32(self.spec.desc, d + 12, 0);
        mem.write32(self.spec.desc, d + 4, field_prep(CTL_SD_LEN0, len) | CTL_LAST_SEC0);
        self.head = (idx + 1) % self.spec.ndesc;
        mem.fence();
        bus.wr(self.spec.regs + Q_CPU_IDX, u32::from(self.head));
        Ok(idx)
    }
}

/// The host half of an RX ring.
impl TxRing {
    /// Bus address of the frame in TX slot `slot`: after its word block.
    #[must_use]
    pub fn frame_addr(&self, mem: &impl Mem, slot: u16) -> u32 {
        mem.addr(self.spec.buf, slot as usize * self.spec.slot_bytes as usize + crate::tx::TXWI_LEN)
    }

    /// Queue a cut-through frame: `txwi` and `frame` into slot `slot` (the
    /// caller's token, which it keeps busy until the card frees it), the
    /// descriptor covering the word block only.
    ///
    /// # Errors
    ///
    /// [`RingError::TooLong`] if the frame does not fit its slot;
    /// [`RingError::Full`] if the descriptors are all in flight.
    pub fn push_frame(
        &mut self,
        bus: &mut impl Bus,
        mem: &mut impl Mem,
        slot: u16,
        txwi: &[u8; crate::tx::TXWI_LEN],
        frame: &[u8],
    ) -> Result<u16, RingError> {
        if slot >= self.spec.slots || crate::tx::TXWI_LEN + frame.len() > self.spec.slot_bytes as usize {
            return Err(RingError::TooLong);
        }
        if self.in_flight() >= self.spec.ndesc - 1 {
            return Err(RingError::Full);
        }
        let at = slot as usize * self.spec.slot_bytes as usize;
        mem.write(self.spec.buf, at, txwi);
        mem.write(self.spec.buf, at + crate::tx::TXWI_LEN, frame);
        let idx = self.head;
        let d = idx as usize * DESC;
        mem.write32(self.spec.desc, d, mem.addr(self.spec.buf, at));
        mem.write32(self.spec.desc, d + 8, 0);
        mem.write32(self.spec.desc, d + 12, 0);
        mem.write32(self.spec.desc, d + 4, field_prep(CTL_SD_LEN0, crate::tx::TXWI_LEN as u32) | CTL_LAST_SEC0);
        self.head = (idx + 1) % self.spec.ndesc;
        mem.fence();
        bus.wr(self.spec.regs + Q_CPU_IDX, u32::from(self.head));
        Ok(idx)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct RxRing {
    pub spec: RingSpec,
    /// Next entry to read (`q->tail`).
    tail: u16,
    /// Next entry to hand to the chip; written to the CPU index (`q->head`).
    head: u16,
}

/// One received buffer, still in DMA memory: entry, its buffer's offset in
/// the pool, and the length the chip wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rx {
    pub entry: u16,
    pub buf_off: usize,
    pub len: usize,
}

impl RxRing {
    #[must_use]
    pub const fn new(spec: RingSpec, start: u16) -> Self {
        Self { spec, tail: start, head: start }
    }

    /// Host head/tail, device DMA index, oldest descriptor control, CPU doorbell.
    pub fn snapshot(&self, bus: &mut impl Bus, mem: &impl Mem) -> [u32; 5] {
        [u32::from(self.head), u32::from(self.tail), bus.rr(self.spec.regs + Q_DMA_IDX),
            mem.read32(self.spec.desc, self.tail as usize * DESC + 4), bus.rr(self.spec.regs + Q_CPU_IDX)]
    }

    fn arm(&self, mem: &mut impl Mem, idx: u16) {
        let slot = (idx % self.spec.slots) as usize * self.spec.slot_bytes as usize;
        let d = idx as usize * DESC;
        mem.write32(self.spec.desc, d, mem.addr(self.spec.buf, slot));
        mem.write32(self.spec.desc, d + 8, 0);
        mem.write32(self.spec.desc, d + 12, 0);
        mem.write32(self.spec.desc, d + 4, field_prep(CTL_SD_LEN0, u32::from(self.spec.slot_bytes)));
    }

    /// `mt76_dma_rx_fill_buf`: hand the chip as many entries as there are
    /// buffers, then one CPU-index write.
    pub fn fill(&mut self, bus: &mut impl Bus, mem: &mut impl Mem) {
        let n = self.spec.slots.min(self.spec.ndesc - 1);
        for _ in 0..n {
            self.arm(mem, self.head);
            self.head = (self.head + 1) % self.spec.ndesc;
        }
        mem.fence();
        bus.wr(self.spec.regs + Q_CPU_IDX, u32::from(self.head));
    }

    /// `mt76_dma_dequeue`: the oldest entry, if the chip is done with it.
    /// The buffer stays readable until [`RxRing::release`].
    pub fn peek(&self, mem: &impl Mem) -> Option<Rx> {
        if self.tail == self.head {
            return None;
        }
        let ctrl = mem.read32(self.spec.desc, self.tail as usize * DESC + 4);
        if ctrl & CTL_DMA_DONE == 0 {
            return None;
        }
        let len = (field_get(CTL_SD_LEN0, ctrl) as usize).min(self.spec.slot_bytes as usize);
        let buf_off = (self.tail % self.spec.slots) as usize * self.spec.slot_bytes as usize;
        Some(Rx { entry: self.tail, buf_off, len })
    }

    /// Done with the entry [`RxRing::peek`] returned: give the chip the next
    /// entry, whose buffer that one just freed.
    pub fn release(&mut self, bus: &mut impl Bus, mem: &mut impl Mem) {
        self.tail = (self.tail + 1) % self.spec.ndesc;
        self.arm(mem, self.head);
        self.head = (self.head + 1) % self.spec.ndesc;
        mem.fence();
        bus.wr(self.spec.regs + Q_CPU_IDX, u32::from(self.head));
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::collections::BTreeMap;
    use std::vec;
    use std::vec::Vec;

    use super::*;

    #[derive(Default)]
    struct M(BTreeMap<Region, Vec<u8>>);
    impl M {
        fn region(&mut self, r: Region) -> &mut Vec<u8> {
            self.0.entry(r).or_insert_with(|| vec![0; 1 << 20])
        }
    }
    impl Mem for M {
        fn addr(&self, r: Region, off: usize) -> u32 {
            0x1000_0000 + (r as u32) * 0x10_0000 + off as u32
        }
        fn read32(&self, r: Region, off: usize) -> u32 {
            self.0.get(&r).map_or(0, |v| u32::from_le_bytes(v[off..off + 4].try_into().unwrap()))
        }
        fn write32(&mut self, r: Region, off: usize, v: u32) {
            self.region(r)[off..off + 4].copy_from_slice(&v.to_le_bytes());
        }
        fn read(&self, r: Region, off: usize, out: &mut [u8]) {
            out.copy_from_slice(&self.0[&r][off..off + out.len()]);
        }
        fn write(&mut self, r: Region, off: usize, d: &[u8]) {
            self.region(r)[off..off + d.len()].copy_from_slice(d);
        }
        fn fence(&mut self) {}
    }

    #[derive(Default)]
    struct Regs(BTreeMap<u32, u32>, Vec<(u32, u32)>);
    impl Bus for Regs {
        fn rr(&mut self, off: u32) -> u32 {
            *self.0.get(&off).unwrap_or(&0)
        }
        fn wr(&mut self, off: u32, v: u32) {
            self.0.insert(off, v);
            self.1.push((off, v));
        }
        fn delay_us(&mut self, _: u32) {}
    }

    #[test]
    fn alloc_writes_the_trace_order() {
        let (mut b, mut m) = (Regs::default(), M::default());
        let start = alloc(&mut b, &mut m, &layout::TX0);
        assert_eq!(start, 0);
        assert_eq!(b.1, [(0xd_4308, 0), (0xd_430c, 0), (0xd_4300, m.addr(Region::Tx0Desc, 0)), (0xd_4304, 0x800)]);
        assert_eq!(m.read32(Region::Tx0Desc, 4 + 16 * 2047), CTL_DMA_DONE);
    }

    #[test]
    fn tx_descriptor_is_one_buffer_last_segment() {
        let (mut b, mut m) = (Regs::default(), M::default());
        let mut r = TxRing::new(layout::WM, 0);
        assert_eq!(r.push(&mut b, &mut m, &[&[7; 64], &[7; 4]]), Ok(0));
        assert_eq!(m.read32(Region::WmDesc, 4), (68 << 16) | CTL_LAST_SEC0);
        assert_eq!(m.read32(Region::WmDesc, 0), m.addr(Region::WmBuf, 0));
        assert_eq!(b.0[&(0xd_43f0 + Q_CPU_IDX)], 1);
    }

    #[test]
    fn tx_ring_stops_at_its_pool_and_reaps() {
        let (mut b, mut m) = (Regs::default(), M::default());
        let mut r = TxRing::new(layout::FWDL, 0);
        for _ in 0..16 {
            r.push(&mut b, &mut m, &[&[0; 4096]]).unwrap();
        }
        assert_eq!(r.push(&mut b, &mut m, &[&[0; 1]]), Err(RingError::Full));
        b.0.insert(layout::FWDL.regs + Q_DMA_IDX, 10);
        assert_eq!(r.reap(&mut b), 6);
        assert!(r.push(&mut b, &mut m, &[&[0; 1]]).is_ok());
        assert_eq!(r.push(&mut b, &mut m, &[&[0; 4096], &[0; 1]]), Err(RingError::TooLong));
    }

    #[test]
    fn rx_window_never_exceeds_the_pool() {
        let (mut b, mut m) = (Regs::default(), M::default());
        let mut r = RxRing::new(layout::EVT, 0);
        r.fill(&mut b, &mut m);
        assert_eq!(b.0[&(layout::EVT.regs + Q_CPU_IDX)], 32);
        assert!(r.peek(&m).is_none(), "nothing done yet");
        for round in 0..2048u32 {
            let e = (round % 512) as usize;
            // The chip completes the oldest entry.
            let ctrl = m.read32(Region::EvtDesc, e * DESC + 4);
            m.write32(Region::EvtDesc, e * DESC + 4, (ctrl & !CTL_SD_LEN0) | (44 << 16) | CTL_DMA_DONE);
            let snapshot = r.snapshot(&mut b, &m);
            assert_eq!(snapshot[1], e as u32);
            assert_eq!(snapshot[4], snapshot[0], "CPU doorbell matches the armed head");
            assert_ne!(snapshot[3] & CTL_DMA_DONE, 0);
            let got = r.peek(&m).unwrap();
            assert_eq!(got, Rx { entry: e as u16, buf_off: (e % 32) * 2048, len: 44 });
            r.release(&mut b, &mut m);
            let cpu = b.0[&(layout::EVT.regs + Q_CPU_IDX)];
            assert_eq!(cpu, (33 + round) % 512);
            // The newly exposed entry uses the buffer just released.
            let exposed = ((cpu + 511) % 512) as usize;
            assert_eq!(m.read32(Region::EvtDesc, exposed * DESC), m.addr(Region::EvtBuf, (exposed % 32) * 2048));
            assert_eq!(exposed % 32, e % 32);
        }
    }
}
