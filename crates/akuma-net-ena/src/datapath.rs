//! The IO datapath: transmit/receive descriptors and their completions.
//!
//! Layouts follow `ena_eth_io_defs.h` (revision
//! `77facd6719172a5f39ea5c810b126a8b40b7e4fe`). Every descriptor and every
//! completion is 16 bytes — four little-endian words. The first-milestone
//! datapath is deliberately narrow: one buffer per packet, no meta
//! descriptors (meta is only needed for offloads we do not negotiate), no
//! TSO, no checksum offload — the stack computes checksums in software.
//!
//! The phase bit is the queue's clock: the device flips it every pass over the
//! ring, so "phase matches" — never "slot not empty" — is the validity test.


/// Bytes per descriptor / completion.
pub const DESC_BYTES: usize = 16;
pub const DESC_WORDS: usize = DESC_BYTES / 4;

// --- tx descriptor word 0 (len_ctrl) ---
pub const TX_LEN_MASK: u32 = 0xffff;
pub const TX_REQ_ID_HI_SHIFT: u32 = 16; // req_id[15:10]
pub const TX_REQ_ID_HI_MASK: u32 = 0x3f << 16;
pub const TX_META_DESC: u32 = 1 << 23;
pub const TX_PHASE: u32 = 1 << 24;
pub const TX_FIRST: u32 = 1 << 26;
pub const TX_LAST: u32 = 1 << 27;
/// Completion requested for this packet (valid on the first descriptor).
pub const TX_COMP_REQ: u32 = 1 << 28;

// --- tx descriptor word 1 (meta_ctrl) ---
pub const TX_REQ_ID_LO_SHIFT: u32 = 22; // req_id[9:0]
pub const TX_REQ_ID_LO_MASK: u32 = 0x3ff << 22;
/// Ask the controller NOT to append the 802.3 FCS. The stack hands over
/// complete frames without FCS, and an appended 4-byte CRC would be read back
/// on the peer as part of the frame — so this driver always sets it.
pub const TX_ETHERNET_FCS_DIS: u32 = 1 << 15;

// --- rx descriptor word 0 (bytes 0-3) ---
pub const RX_PHASE: u8 = 1 << 0;
pub const RX_FIRST: u8 = 1 << 2;
pub const RX_LAST: u8 = 1 << 3;
/// Completion requested for this descriptor.
pub const RX_COMP_REQ: u8 = 1 << 4;
/// Must-be-one: the spec reserves bit 5 as MBO.
pub const RX_RESERVED5_MBO: u8 = 1 << 5;

// --- rx completion word 0 (status) ---
pub const RXC_PHASE: u32 = 1 << 24;
pub const RXC_FIRST: u32 = 1 << 26;
pub const RXC_LAST: u32 = 1 << 27;
/// 1 = a buffer descriptor (not metadata) completed.
pub const RXC_BUFFER: u32 = 1 << 30;
/// L4 checksum was verified (valid or not).
pub const RXC_L4_CSUM_CHECKED: u32 = 1 << 16;
/// L3 checksum error (or not verified) — only for IPv4.
pub const RXC_L3_CSUM_ERR: u32 = 1 << 13;
/// L4 checksum error (or not verified).
pub const RXC_L4_CSUM_ERR: u32 = 1 << 14;

// --- tx completion word 0: req_id:16 | status:8 | flags(phase):8 ---
pub const TXC_PHASE: u32 = 1 << 24;

/// A transmit descriptor: one whole frame in one buffer.
///
/// `req_id` is the 16-bit request id echoed back in the completion; this
/// driver sets it to the buffer slot so the reclaim path can sanity-check
/// ring/descriptor coherence. `header_length` stays 0 (a normal, host-memory
/// queue rule; only LLQ and large-send packets may set it).
#[must_use]
pub const fn tx_desc(length: u16, req_id: u16, phase: bool, addr: u64) -> [u32; DESC_WORDS] {
    let w0 = length as u32
        | (((req_id >> 10) as u32) << TX_REQ_ID_HI_SHIFT) & TX_REQ_ID_HI_MASK
        | if phase { TX_PHASE } else { 0 }
        | TX_FIRST
        | TX_LAST
        | TX_COMP_REQ;
    let w1 = TX_ETHERNET_FCS_DIS
        | (((req_id & 0x3ff) as u32) << TX_REQ_ID_LO_SHIFT) & TX_REQ_ID_LO_MASK;
    [
        w0,
        w1,
        addr as u32,
        // bits[15:0] = addr[47:32]; header_length (bits[31:24]) stays 0 — a
        // normal host-memory queue rule, only LLQ/TSO may set it.
        ((addr >> 32) & 0xffff) as u32,
    ]
}

/// A receive descriptor posting buffer slot `req_id` of `length` bytes.
///
/// The buffer address is `addr`; `first`/`last`/`comp_req` are always set —
/// every frame this driver receives is exactly one descriptor.
#[must_use]
pub const fn rx_desc(length: u16, req_id: u16, phase: bool, addr: u64) -> [u32; DESC_WORDS] {
    let ctrl: u8 = if phase { RX_PHASE } else { 0 }
        | RX_FIRST
        | RX_LAST
        | RX_COMP_REQ
        | RX_RESERVED5_MBO;
    [
        length as u32 | ((ctrl as u32) << 16),
        req_id as u32,
        addr as u32,
        ((addr >> 32) & 0xffff) as u32,
    ]
}

/// One parsed transmit completion.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TxComp {
    pub req_id: u16,
    /// `status` byte: 0 = ok.
    pub status: u8,
    pub phase: bool,
    /// `sq_head_idx` from the device, for diagnostics.
    pub sq_head_idx: u16,
}

impl TxComp {
    /// Read the completion at `slot`, if its phase bit matches `phase`.
    pub fn read(mem: &dyn crate::mem::DmaMem, slot: usize, phase: bool) -> Option<Self> {
        let base = slot * DESC_BYTES;
        let w0 = mem.get32(base);
        if w0 & TXC_PHASE != u32::from(phase) << 24 {
            return None;
        }
        Some(Self {
            req_id: (w0 & 0xffff) as u16,
            status: ((w0 >> 16) & 0xff) as u8,
            phase,
            sq_head_idx: (mem.get32(base + 4) >> 16) as u16,
        })
    }
}

/// One parsed receive completion (`ena_eth_io_rx_cdesc_base`, 4-word format).
// The five bools are the CQE's own flag bits — a bitmask here would be less
// readable than the fields they mirror.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RxComp {
    pub length: u16,
    pub req_id: u16,
    pub phase: bool,
    pub first: bool,
    pub last: bool,
    pub buffer: bool,
    /// Offset of the packet within the posted buffer (0 for this driver's
    /// configuration; honored so a device that says otherwise stays correct).
    pub offset: u8,
    pub l3_csum_err: bool,
    pub l4_csum_err: bool,
    pub l4_csum_checked: bool,
}

impl RxComp {
    /// Read the completion at `slot`, if its phase bit matches `phase`.
    pub fn read(mem: &dyn crate::mem::DmaMem, slot: usize, phase: bool) -> Option<Self> {
        let base = slot * DESC_BYTES;
        let w0 = mem.get32(base);
        if w0 & RXC_PHASE != u32::from(phase) << 24 {
            return None;
        }
        let w1 = mem.get32(base + 4);
        let w3 = mem.get32(base + 12);
        Some(Self {
            length: (w1 & 0xffff) as u16,
            req_id: (w1 >> 16) as u16,
            phase,
            first: w0 & RXC_FIRST != 0,
            last: w0 & RXC_LAST != 0,
            buffer: w0 & RXC_BUFFER != 0,
            offset: ((w3 >> 16) & 0xff) as u8,
            l3_csum_err: w0 & RXC_L3_CSUM_ERR != 0,
            l4_csum_err: w0 & RXC_L4_CSUM_ERR != 0,
            l4_csum_checked: w0 & RXC_L4_CSUM_CHECKED != 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::DmaMem;

    struct Words([u32; DESC_WORDS]);
    impl DmaMem for Words {
        fn len(&self) -> usize {
            DESC_BYTES
        }
        fn phys(&self) -> u64 {
            0
        }
        fn get32(&self, off: usize) -> u32 {
            self.0[off / 4]
        }
        fn set32(&mut self, off: usize, v: u32) {
            self.0[off / 4] = v;
        }
        fn read_bytes(&self, _off: usize, _dst: &mut [u8]) {
            unimplemented!()
        }
        fn write_bytes(&mut self, _off: usize, _src: &[u8]) {
            unimplemented!()
        }
    }

    #[test]
    fn tx_desc_carries_length_req_id_flags_and_address() {
        let d = tx_desc(1514, 0xabcd, true, 0x1_2345_6780);
        // len 1514 | req_id_hi (abcd>>10 = 0x2a) << 16 | phase | first | last | comp_req
        assert_eq!(d[0], 1514 | 0x2a << 16 | TX_PHASE | TX_FIRST | TX_LAST | TX_COMP_REQ);
        // FCS disabled | req_id_lo (abcd & 0x3ff = 0x3cd) << 22
        assert_eq!(d[1], TX_ETHERNET_FCS_DIS | 0x3cd << 22);
        assert_eq!(d[2], 0x2345_6780);
        // addr[47:32] in the low halfword
        assert_eq!(d[3], 0x0001);
        let d2 = tx_desc(60, 3, false, 0x9000);
        assert_eq!(d2[0] & TX_PHASE, 0);
    }

    #[test]
    fn rx_desc_carries_ctrl_byte_and_request_id() {
        let d = rx_desc(2048, 7, true, 0x1_8000_0000);
        // length | ctrl byte: phase | first | last | comp_req | MBO bit 5
        assert_eq!(d[0], 2048 | ((RX_PHASE | RX_FIRST | RX_LAST | RX_COMP_REQ | RX_RESERVED5_MBO) as u32) << 16);
        assert_eq!(d[1], 7);
        assert_eq!(d[2], 0x8000_0000);
        assert_eq!(d[3], 0x0001);
    }

    #[test]
    fn tx_comp_reads_req_id_and_phase() {
        let mut m = Words([0; DESC_WORDS]);
        m.set32(0, 5 | 0 << 16 | TXC_PHASE);
        let c = TxComp::read(&m, 0, true).expect("phase matches");
        assert_eq!(c.req_id, 5);
        assert_eq!(c.status, 0);
        assert!(TxComp::read(&m, 0, false).is_none());
    }

    #[test]
    fn rx_comp_reads_length_req_id_and_offset() {
        let mut m = Words([0; DESC_WORDS]);
        // status: phase | first | last | buffer
        m.set32(0, RXC_PHASE | RXC_FIRST | RXC_LAST | RXC_BUFFER | RXC_L4_CSUM_CHECKED);
        m.set32(4, 342 | 11 << 16);
        m.set32(12, 0); // offset 0
        let c = RxComp::read(&m, 0, true).expect("phase matches");
        assert_eq!((c.length, c.req_id), (342, 11));
        assert!(c.first && c.last && c.buffer && c.l4_csum_checked && !c.l3_csum_err);
        assert_eq!(c.offset, 0);
        assert!(RxComp::read(&m, 0, false).is_none());
    }

    #[test]
    fn rx_comp_offset_field_is_byte_18() {
        let mut m = Words([0; DESC_WORDS]);
        m.set32(0, RXC_PHASE | RXC_BUFFER);
        m.set32(4, 100);
        m.set32(12, 2 << 16); // offset = 2
        assert_eq!(RxComp::read(&m, 0, true).unwrap().offset, 2);
    }
}
