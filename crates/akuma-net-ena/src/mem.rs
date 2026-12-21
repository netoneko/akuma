//! Device-visible memory, as traits.
//!
//! The driver core never touches `unsafe` and never sees a raw pointer: every
//! queue ring and buffer it works with is a [`DmaMem`] — a fixed-size region
//! the *device* can DMA to and the CPU reads/writes through checked byte and
//! word accessors — and the set of regions a bring-up needs is a [`Mems`].
//!
//! Two implementations exist:
//!
//! * the kernel glue (`akuma-net-nic`'s `ena` module) wraps `.bss`
//!   [`akuma_dma::DmaArray`] statics, exactly as the RTL8169 glue does;
//! * the `model` feature's simulated device backs every region with an inline
//!   array and invents bus addresses — so the whole bring-up and datapath
//!   protocol runs host-side, no hardware required.


/// One device-visible memory region.
///
/// (Regions are compile-time sized; `is_empty` would be a constant `false`,
/// so the `len_without_is_empty` shape is deliberate.)
#[allow(clippy::len_without_is_empty)]
/// Regions are compile-time sized, so `is_empty` would be a constant
/// `false` — the trait's `len`-without-`is_empty` shape is deliberate.
#[allow(clippy::len_without_is_empty)]
pub trait DmaMem {

/// Implementations must guarantee the region is contiguous in bus space,
/// aligned to at least 8 bytes, and zero-initialised. `phys()` is the bus
/// address the device writes descriptors into; `get32`/`set32` are the CPU
/// side of the same bytes, little-endian, at byte offsets that the driver
/// keeps 4-byte aligned.
/// Regions are compile-time sized, so `is_empty` would be a constant
/// `false` — the trait's `len`-without-`is_empty` shape is deliberate.
#[allow(clippy::len_without_is_empty)]
pub trait DmaMem {
    /// Region size in bytes.
    fn len(&self) -> usize;

    /// Bus (DMA) address of byte 0.
    fn phys(&self) -> u64;

    /// Read one little-endian word at byte offset `off`.
    ///
    /// # Panics
    /// If `off + 4 > self.len()` or `off` is not 4-byte aligned: the layouts
    /// are compile-time facts, and an OOB here is a driver bug worth dying on.
    fn get32(&self, off: usize) -> u32;

    /// Write one little-endian word at byte offset `off`.
    ///
    /// # Panics
    /// Same bounds/alignment rule as [`DmaMem::get32`].
    fn set32(&mut self, off: usize, v: u32);

    /// Copy bytes out of the region (`off..off + dst.len()`).
    ///
    /// # Panics
    /// If the byte range exceeds the region.
    fn read_bytes(&self, off: usize, dst: &mut [u8]);

    /// Copy bytes into the region.
    ///
    /// # Panics
    /// If the byte range exceeds the region.
    fn write_bytes(&mut self, off: usize, src: &[u8]);

    /// Bus address of byte `off` (used for descriptor buffer pointers).
    ///
    /// # Panics
    /// If `off > self.len()`.
    fn phys_at(&self, off: usize) -> u64 {
        assert!(off <= self.len(), "ena: phys_at past end of region");
        self.phys() + off as u64
    }

    /// Post-write visibility hook (cache sync). A no-op default: the kernel
    /// target is DMA-coherent, and the model has no cache to synchronize.
    fn flush(&self, _off: usize, _len: usize) {}
}

impl DmaMem for [u32] {
    fn len(&self) -> usize {
        self.len() * 4
    }
    fn phys(&self) -> u64 {
        0
    }
    fn get32(&self, off: usize) -> u32 {
        self[off / 4]
    }
    fn set32(&mut self, off: usize, v: u32) {
        self[off / 4] = v;
    }
    fn read_bytes(&self, off: usize, dst: &mut [u8]) {
        for (i, b) in dst.iter_mut().enumerate() {
            let w = self[(off + i) / 4];
            *b = (w >> (((off + i) % 4) * 8)) as u8;
        }
    }
    fn write_bytes(&mut self, off: usize, src: &[u8]) {
        for (i, b) in src.iter().enumerate() {
            let idx = (off + i) / 4;
            let shift = ((off + i) % 4) * 8;
            self[idx] = (self[idx] & !(0xff << shift)) | (u32::from(*b) << shift);
        }
    }
    fn phys_at(&self, _off: usize) -> u64 {
        0
    }
}

/// The nine regions a bring-up needs, with the two ring depths derived from
/// them. One interface, one queue pair — the first-milestone shape from
/// `docs/archive/AWS_ENA_DRIVER.md`.
///
/// The driver learns every depth from the regions (`len()` / entry size), so
/// the glue's `const` generics are the single source of truth for sizing.
pub trait Mems {
    type Aq: DmaMem;
    type Acq: DmaMem;
    type Aenq: DmaMem;
    type TxSq: DmaMem;
    type TxCq: DmaMem;
    type RxSq: DmaMem;
    type RxCq: DmaMem;
    type RxBufs: DmaMem;
    type TxBufs: DmaMem;

    /// The nine regions. `&mut self` because submission writes go through
    /// them; read paths reborrow shared.
    fn aq(&mut self) -> &mut Self::Aq;
    fn acq(&mut self) -> &mut Self::Acq;
    fn aenq(&mut self) -> &mut Self::Aenq;
    fn tx_sq(&mut self) -> &mut Self::TxSq;
    fn tx_cq(&mut self) -> &mut Self::TxCq;
    fn rx_sq(&mut self) -> &mut Self::RxSq;
    fn rx_cq(&mut self) -> &mut Self::RxCq;
    fn rx_bufs(&mut self) -> &mut Self::RxBufs;
    fn tx_bufs(&mut self) -> &mut Self::TxBufs;

    /// Bytes per receive buffer slot (one slot per descriptor). The driver
    /// posts descriptors of exactly this length and refuses frames that would
    /// not fit.
    fn rx_buf_len(&mut self) -> usize {
        self.rx_bufs().len() / self.rx_depth()
    }

    /// Bytes per transmit buffer slot.
    fn tx_buf_len(&mut self) -> usize {
        self.tx_bufs().len() / self.tx_depth()
    }

    /// Receive ring depth: descriptors, not bytes.
    fn rx_depth(&self) -> usize;
    /// Transmit ring depth: descriptors, not bytes.
    fn tx_depth(&self) -> usize;

    /// Bus address of receive buffer `slot`'s byte 0.
    fn rx_buf_phys(&self, slot: usize) -> u64;
    /// Bus address of transmit buffer `slot`'s byte 0.
    fn tx_buf_phys(&self, slot: usize) -> u64;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The slice impl is what the model could fall back on; exercise its
    /// byte-level packing so sub-word accessors stay honest.
    #[test]
    fn u32_slice_packs_bytes_little_endian() {
        let mut v = [0u32; 4];
        v.write_bytes(0, &[0x44, 0x33, 0x22, 0x11]);
        assert_eq!(v.get32(0), 0x1122_3344);
        v.set32(4, 0xdead_f00d);
        let mut out = [0u8; 4];
        v.read_bytes(4, &mut out);
        assert_eq!(out, [0x0d, 0xf0, 0xad, 0xde]);
        v.write_bytes(9, &[0xaa]);
        assert_eq!(v[2] >> 8 & 0xff, 0xaa);
    }
}
