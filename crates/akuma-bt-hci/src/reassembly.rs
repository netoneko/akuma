//! Whole HCI packets from a stream of USB transfers.
//!
//! The driver keeps one max-packet-sized transfer per TD in flight on the
//! interrupt and bulk IN endpoints, so every completion is at most one USB
//! packet. A packet is reassembled from its own header's length field — not
//! from transfer boundaries, which do not mark the end of a packet whose length
//! is an exact multiple of the endpoint's packet size.
//!
//! A **short** transfer (fewer bytes than the endpoint's max packet size) ends
//! the USB transfer the device sent; a packet still incomplete at that point
//! was truncated, and is dropped so the next transfer starts a fresh packet.
//! That rule is also how the reassembler recovers if it ever loses sync.

/// What a reassembler collects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Events: 2-byte header, length in byte 1.
    Event,
    /// ACL data: 4-byte header, little-endian length in bytes 2..4.
    Acl,
}

impl Kind {
    const fn header(self) -> usize {
        match self {
            Self::Event => crate::h4::EVENT_HEADER,
            Self::Acl => crate::h4::ACL_HEADER,
        }
    }

    fn payload_len(self, hdr: &[u8]) -> usize {
        match self {
            Self::Event => usize::from(hdr[1]),
            Self::Acl => usize::from(u16::from_le_bytes([hdr[2], hdr[3]])),
        }
    }

    /// The H4 type byte for packets of this kind.
    #[must_use]
    pub const fn h4_type(self) -> u8 {
        match self {
            Self::Event => crate::h4::EVENT,
            Self::Acl => crate::h4::ACL,
        }
    }
}

/// Counters for what was thrown away.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Drops {
    /// Packets cut short by the end of their transfer.
    pub truncated: u32,
    /// Packets whose header claimed more than the buffer holds.
    pub oversize: u32,
}

/// Reassembles one kind of packet into a fixed `N`-byte buffer.
#[derive(Debug, Clone)]
pub struct Reassembler<const N: usize> {
    kind: Kind,
    buf: [u8; N],
    have: usize,
    /// Bytes of an oversize packet still to discard.
    skip: usize,
    pub drops: Drops,
}

impl<const N: usize> Reassembler<N> {
    /// An empty reassembler for `kind`.
    #[must_use]
    pub const fn new(kind: Kind) -> Self {
        Self { kind, buf: [0; N], have: 0, skip: 0, drops: Drops { truncated: 0, oversize: 0 } }
    }

    /// Forget any partial packet (after an endpoint error or reset).
    pub const fn reset(&mut self) {
        self.have = 0;
        self.skip = 0;
    }

    /// Feed one completed transfer. `short` is whether it ended the device's
    /// USB transfer (fewer bytes than the endpoint's max packet size).
    /// `emit` gets each whole packet, header first, no type byte.
    pub fn feed(&mut self, mut data: &[u8], short: bool, mut emit: impl FnMut(&[u8])) {
        while !data.is_empty() {
            if self.skip > 0 {
                let n = self.skip.min(data.len());
                self.skip -= n;
                data = &data[n..];
                continue;
            }
            let hdr = self.kind.header();
            if self.have < hdr {
                let n = (hdr - self.have).min(data.len());
                self.buf[self.have..self.have + n].copy_from_slice(&data[..n]);
                self.have += n;
                data = &data[n..];
                if self.have < hdr {
                    break;
                }
                let total = hdr + self.kind.payload_len(&self.buf[..hdr]);
                if total > N {
                    self.drops.oversize += 1;
                    self.skip = total - hdr;
                    self.have = 0;
                    continue;
                }
            }
            let total = hdr + self.kind.payload_len(&self.buf[..hdr]);
            let n = (total - self.have).min(data.len());
            self.buf[self.have..self.have + n].copy_from_slice(&data[..n]);
            self.have += n;
            data = &data[n..];
            if self.have == total {
                emit(&self.buf[..total]);
                self.have = 0;
            }
        }
        if short && (self.have > 0 || self.skip > 0) {
            if self.have > 0 {
                self.drops.truncated += 1;
            }
            self.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    fn collect<const N: usize>(r: &mut Reassembler<N>, chunks: &[(&[u8], bool)]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        for (c, s) in chunks {
            r.feed(c, *s, |p| out.push(p.to_vec()));
        }
        out
    }

    #[test]
    fn an_event_split_over_16_byte_packets() {
        let mut ev = [0u8; 20];
        ev[0] = 0x0e;
        ev[1] = 18;
        for (i, b) in ev[2..].iter_mut().enumerate() {
            *b = i as u8;
        }
        let mut r = Reassembler::<260>::new(Kind::Event);
        let got = collect(&mut r, &[(&ev[..16], false), (&ev[16..], true)]);
        assert_eq!(got, [ev.to_vec()]);
    }

    #[test]
    fn an_exact_multiple_of_the_packet_size_needs_no_short_packet() {
        // 16 bytes exactly: the transfer is full, no ZLP, the packet is whole.
        let mut ev = [0u8; 16];
        ev[0] = 0x0e;
        ev[1] = 14;
        let next = [0x0f, 4, 0, 1, 3, 0x0c];
        let mut r = Reassembler::<260>::new(Kind::Event);
        let got = collect(&mut r, &[(&ev, false), (&next, true)]);
        assert_eq!(got, [ev.to_vec(), next.to_vec()]);
    }

    #[test]
    fn a_truncated_packet_is_dropped_and_sync_recovers() {
        let mut r = Reassembler::<260>::new(Kind::Event);
        let got = collect(&mut r, &[(&[0x0e, 10, 1, 2], true), (&[0x0f, 1, 0], true)]);
        assert_eq!(got, [[0x0f, 1, 0].to_vec()]);
        assert_eq!(r.drops.truncated, 1);
    }

    #[test]
    fn acl_uses_its_16_bit_length() {
        let mut p = [0u8; 4 + 300];
        p[0] = 0x01;
        p[1] = 0x20;
        p[2..4].copy_from_slice(&300u16.to_le_bytes());
        let mut r = Reassembler::<1028>::new(Kind::Acl);
        let mut chunks = Vec::new();
        for c in p.chunks(64) {
            chunks.push((c, c.len() < 64));
        }
        assert_eq!(collect(&mut r, &chunks), [p.to_vec()]);
    }

    #[test]
    fn an_oversize_acl_is_skipped_whole() {
        let mut big = [0u8; 4 + 100];
        big[2..4].copy_from_slice(&100u16.to_le_bytes());
        let small = [1, 0, 1, 0, 0xaa];
        let mut r = Reassembler::<64>::new(Kind::Acl);
        let got = collect(&mut r, &[(&big[..64], false), (&big[64..], true), (&small, true)]);
        assert_eq!(got, [small.to_vec()]);
        assert_eq!(r.drops.oversize, 1);
        assert_eq!(r.drops.truncated, 0);
    }

    #[test]
    fn a_header_split_across_transfers() {
        let mut r = Reassembler::<1028>::new(Kind::Acl);
        let got = collect(&mut r, &[(&[1, 0, 2], false), (&[0, 7, 8], true)]);
        assert_eq!(got, [[1, 0, 2, 0, 7, 8].to_vec()]);
    }

    #[test]
    fn a_zero_length_short_transfer_is_harmless() {
        let mut r = Reassembler::<260>::new(Kind::Event);
        let got = collect(&mut r, &[(&[], true), (&[0x0e, 0], true)]);
        assert_eq!(got, [[0x0e, 0].to_vec()]);
        assert_eq!(r.drops, Drops::default());
    }
}
