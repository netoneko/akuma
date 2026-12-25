//! Stage W3: frames out through TX ring 0, and what the card says about them.
//!
//! A frame on the PCIe card is **cut-through** (`MT_TX_TYPE_CT`): the ring
//! descriptor points at a 64-byte TX word block — the 32-byte TXD
//! (`mt7925_mac_write_txwi`) and the 32-byte hardware TXP
//! (`mt76_connac_write_hw_txp`) — and the TXP points at the frame itself. The
//! WFDMA copies the block when it consumes the descriptor, but the MAC fetches
//! the frame later, so a frame's buffer stays the card's until a TX-free
//! notification (`PKT_TYPE_TXRX_NOTIFY`, [`tx_free`]) returns its token.
//!
//! The frame goes in as 802.11 (`MT_HDR_FORMAT_802_11`). The card assigns the
//! sequence number, and for a frame marked [`Txd::protect`] adds the CCMP
//! header and MIC with the key in the peer's WTBL entry (`join::key`) — the
//! frame carries neither.

/// Bytes of the TXD.
pub const TXD_LEN: usize = 32;
/// Bytes of the TXD plus the hardware TXP: what the ring descriptor covers.
pub const TXWI_LEN: usize = 64;

/// `MT_LMAC_ALTX0`: management frames (`MT_TXQ_PSD` and up).
const Q_ALTX0: u32 = 0x10;
/// The BE access category's LMAC queue (`mt76_connac_lmac_mapping(BE)`).
const Q_BE: u32 = 1;
/// `MT_TXD_LEN_LAST`, `MT_MSDU_ID_VALID`.
const TXP_LEN_LAST: u16 = 1 << 15;
const MSDU_ID_VALID: u16 = 1 << 15;
/// `MT_PACKET_ID_FIRST`: PIDs below this ask for no TX status.
pub const PID_FIRST: u8 = 3;

/// One frame's TXD, the choices `mt7925_mac_write_txwi` makes from the skb.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Txd {
    /// The WTBL entry the frame is for.
    pub wcid: u16,
    /// Send at the BSS's basic rate (`MT_TXD1_FIXED_RATE`), with this rate
    /// table index — management, group-addressed and EAPOL frames.
    pub fixed_rate: Option<u8>,
    /// Encrypt with the entry's key (`MT_TXD3_PROTECT_FRAME`).
    pub protect: bool,
    /// Ask for a TX status with this PID (at least [`PID_FIRST`]), or none.
    pub pid: Option<u8>,
    /// Suppress aggregation if HT is up but this TID has no agreement.
    /// Fixed-rate and TX-status frames always set BA_DISABLE as in mt7925/mac.c.
    pub disable_ba: bool,
}

fn put32(o: &mut [u8], i: usize, v: u32) {
    o[4 * i..4 * i + 4].copy_from_slice(&v.to_le_bytes());
}

/// The TX word block for `frame` (802.11, from its header).
///
/// `token` names it in the TX-free notification, `frame_addr` is where the
/// card reads it. `None` if the frame is shorter than its header or longer than a TXP
/// pointer's 12-bit length.
#[must_use]
pub fn txwi(frame: &[u8], d: &Txd, token: u16, frame_addr: u32) -> Option<[u8; TXWI_LEN]> {
    let fc = u16::from_le_bytes([*frame.first()?, *frame.get(1)?]);
    let ty = u32::from(fc >> 2) & 3;
    let st = u32::from(fc >> 4) & 0xf;
    let mgmt = ty == 0;
    let data = ty == 2;
    let qos = data && st & 8 != 0;
    let hdrlen = if qos { 26 } else { 24 };
    if frame.len() < hdrlen || frame.len() > 0xfff {
        return None;
    }
    let multicast = frame[4] & 1 != 0;
    // mt7925/mac.c mt7925_mac_write_txwi_80211 and mt76_connac3_mac.h:
    // only an ADDBA request gets MT_TX_ADDBA in the management TID field.
    let tid = if qos {
        u32::from(frame[24] & 7)
    } else if mgmt && st == 13 && frame.get(24..26) == Some(&[3, 0]) {
        2
    } else {
        0 // MT_TX_NORMAL
    };
    let mut o = [0u8; TXWI_LEN];
    let q = if mgmt { Q_ALTX0 } else { Q_BE };
    // DW0: TX_BYTES, PKT_FMT = CT (0), Q_IDX.
    put32(&mut o, 0, (frame.len() as u32 + TXD_LEN as u32) | (q << 25));
    // DW1: WLAN_IDX, HDR_FORMAT = 802.11, HDR_INFO, TID, FIXED_RATE.
    let fixed = d.fixed_rate.is_some() || !data || multicast;
    let mut w1 = u32::from(d.wcid & 0xfff) | (2 << 14) | ((hdrlen as u32 / 2) << 16) | (tid << 21);
    if fixed {
        w1 |= 1 << 31;
    }
    put32(&mut o, 1, w1);
    // DW2: frame type and subtype.
    put32(&mut o, 2, (ty << 4) | st);
    // DW3: REM_TX_COUNT 15, PROTECT_FRAME, BCM, BA_DISABLE.
    let mut w3 = 15 << 11;
    if d.disable_ba {
        w3 |= 1 << 28;
    }
    if d.protect {
        w3 |= 1 << 1;
    }
    if multicast {
        w3 |= 1 << 4;
    }
    // DW5: PID, TX_STATUS_HOST.
    let mut w5 = 0;
    if let Some(pid) = d.pid.filter(|p| *p >= PID_FIRST) {
        w5 = u32::from(pid) | (1 << 10);
        w3 |= 1 << 28;
    }
    // DW6: DAS, MSDU_CNT 1, DIS_MAT (not an MLD), TX_RATE when fixed.
    let mut w6 = (1 << 2) | (1 << 4) | (1 << 3);
    if fixed {
        w6 |= u32::from(d.fixed_rate.unwrap_or(crate::join::Band::G5.basic_rates_idx()) & 0x3f) << 16;
        w3 |= 1 << 28;
    }
    put32(&mut o, 3, w3);
    put32(&mut o, 5, w5);
    put32(&mut o, 6, w6);
    // The hardware TXP: msdu_id[0], then ptr[0].buf0/len0 (the last buffer).
    let txp = &mut o[TXD_LEN..];
    txp[0..2].copy_from_slice(&(token | MSDU_ID_VALID).to_le_bytes());
    txp[8..12].copy_from_slice(&frame_addr.to_le_bytes());
    txp[12..14].copy_from_slice(&((frame.len() as u16 & 0xfff) | TXP_LEN_LAST).to_le_bytes());
    Some(o)
}

/// `rx_pkt_type` of a buffer on either RX ring.
#[must_use]
pub fn pkt_type(buf: &[u8]) -> Option<u8> {
    Some((u32::from_le_bytes(buf.get(..4)?.try_into().ok()?) >> 27) as u8)
}

/// `PKT_TYPE_TXS`, `PKT_TYPE_TXRX_NOTIFY`.
pub const PKT_TYPE_TXS: u8 = 0;
pub const PKT_TYPE_TXRX_NOTIFY: u8 = 6;

/// The tokens a TX-free notification returns (`mt7925_mac_tx_free`), each
/// passed to `f`. Returns how many; 0 for anything else or a version below 4.
pub fn tx_free(buf: &[u8], mut f: impl FnMut(u16)) -> usize {
    let dw = |i: usize| buf.get(4 * i..4 * i + 4).map(|d| u32::from_le_bytes([d[0], d[1], d[2], d[3]]));
    let (Some(d0), Some(d1)) = (dw(0), dw(1)) else { return 0 };
    if (d0 >> 27) as u8 != PKT_TYPE_TXRX_NOTIFY || (d1 >> 16) & 0xf < 4 {
        return 0;
    }
    let total = ((d0 >> 16) & 0x3ff) as usize;
    let mut count = 0;
    let mut i = 2;
    while count < total {
        let Some(info) = dw(i) else { break };
        i += 1;
        if info & (3 << 30) != 0 {
            continue; // a wcid pair, or a header with retry counts
        }
        for k in 0..2 {
            let msdu = (info >> (15 * k)) & 0x7fff;
            if msdu == 0x7fff {
                continue;
            }
            count += 1;
            f(msdu as u16);
        }
    }
    count
}

/// One TX status (`mt7925_mac_add_txs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    pub pid: u8,
    pub wcid: u16,
    /// `MT_TXS0_ACK_ERROR_MASK` clear: the peer acknowledged it.
    pub acked: bool,
    /// MAC-assigned sequence number (MT_TXS1_SEQNO, mt76_connac3_mac.h).
    pub seq: u16,
}

/// The TX statuses in a `PKT_TYPE_TXS` buffer, each passed to `f`.
pub fn tx_status(buf: &[u8], mut f: impl FnMut(Status)) {
    let dw = |i: usize| buf.get(4 * i..4 * i + 4).map(|d| u32::from_le_bytes([d[0], d[1], d[2], d[3]]));
    if dw(0).map(|d| (d >> 27) as u8) != Some(PKT_TYPE_TXS) {
        return;
    }
    let len = (dw(0).unwrap_or(0) & 0xffff) as usize;
    // mt7925/mac.c has two TXS paths: 4 header + 12 words per
    // status (RX check), or 2 + 8 (queued skb). Lengths are disjoint.
    if len > buf.len() || !len.is_multiple_of(4) {
        return;
    }
    let end = len / 4;
    let (mut r, stride) = if end % 12 == 4 {
        (4, 12)
    } else if end % 8 == 2 {
        (2, 8)
    } else {
        return;
    };
    while r + stride <= end {
        let (Some(s0), Some(s1), Some(s2), Some(s3)) = (dw(r), dw(r + 1), dw(r + 2), dw(r + 3)) else { break };
        r += stride;
        let pid = (s3 >> 24) as u8;
        if pid < PID_FIRST || (s0 >> 23) & 3 > 1 {
            continue;
        }
        f(Status { pid, wcid: ((s2 >> 16) & 0xfff) as u16, acked: s0 & (7 << 16) == 0, seq: (s1 >> 20) as u16 });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dw(b: &[u8], i: usize) -> u32 {
        u32::from_le_bytes(b[4 * i..4 * i + 4].try_into().unwrap())
    }

    #[test]
    fn auth_frame_txwi() {
        let mut f = [0u8; 30];
        f[0] = 0xb0; // auth
        let w = txwi(
            &f,
            &Txd { wcid: 1, disable_ba: false, fixed_rate: Some(15), protect: false, pid: Some(5) },
            7,
            0x1234_0040,
        )
        .unwrap();
        assert_eq!(dw(&w, 0), 0x3e | (0x10 << 25));
        assert_eq!(dw(&w, 1), 1 | (2 << 14) | (0xc << 16) | (1 << 31));
        assert_eq!(dw(&w, 2), 0x0b);
        assert_eq!(dw(&w, 3), (15 << 11) | (1 << 28));
        assert_eq!(dw(&w, 5), 5 | (1 << 10));
        assert_eq!(dw(&w, 6), 0x1c | (15 << 16));
        assert_eq!(&w[32..34], &(7u16 | 0x8000).to_le_bytes());
        assert_eq!(dw(&w, 10), 0x1234_0040);
        assert_eq!(&w[44..46], &(0x1eu16 | 0x8000).to_le_bytes());
    }

    #[test]
    fn addba_request_only_uses_special_management_tid() {
        let mut f = [0; 33];
        f[0] = 0xd0;
        f[24] = 3;
        let d = Txd { wcid: 1, disable_ba: false, fixed_rate: Some(15), protect: false, pid: None };
        for (code, tid) in [(0, 2), (1, 0), (2, 0)] {
            f[25] = code;
            let w = txwi(&f, &d, 0, 0).unwrap();
            assert_eq!((dw(&w, 1) >> 21) & 7, tid);
            assert_ne!(dw(&w, 3) & (1 << 28), 0);
        }
    }

    #[test]
    fn tx_status_reports_the_hardware_sequence() {
        for (start, stride) in [(2, 8), (4, 12)] {
            let mut b = [0; 112];
            let len = (start + 2 * stride) * 4;
            put32(&mut b, 0, len as u32);
            put32(&mut b, start + 1, 0xfff1_0000);
            put32(&mut b, start + 2, 1 << 16);
            put32(&mut b, start + 3, 7 << 24);
            // Trailing record with no host status PID must not hide ours.
            let mut got = None;
            tx_status(&b[..len], |s| got = Some(s));
            assert_eq!(got, Some(Status { pid: 7, wcid: 1, acked: true, seq: 4095 }));
            tx_status(&b[..len - 1], |_| panic!());
            put32(&mut b, start, 2 << 23);
            tx_status(&b, |_| panic!());
        }
    }

    #[test]
    fn protected_qos_data_txwi() {
        let mut f = [0u8; 100];
        f[0] = 0x88; // QoS data
        f[1] = 0x01; // to DS
        f[24] = 0;
        let mut desc = Txd { wcid: 1, disable_ba: true, fixed_rate: None, protect: true, pid: None };
        assert_ne!(dw(&txwi(&f, &desc, 0, 0).unwrap(), 3) & (1 << 28), 0);
        desc.disable_ba = false;
        let w = txwi(&f, &desc, 0, 0).unwrap();
        assert_eq!(dw(&w, 0), 0x84 | (1 << 25));
        assert_eq!(dw(&w, 1), 1 | (2 << 14) | (0xd << 16));
        assert_eq!(dw(&w, 2), 0x28);
        assert_eq!(dw(&w, 3), (15 << 11) | 2);
        assert_eq!(dw(&w, 6), 0x1c);
    }

    #[test]
    fn tx_free_walks_pairs_headers_and_ids() {
        let mut b = [0u8; 24];
        b[0..4].copy_from_slice(&((6u32 << 27) | (3 << 16) | 0x18).to_le_bytes());
        b[4..8].copy_from_slice(&(5u32 << 16).to_le_bytes());
        b[8..12].copy_from_slice(&((1u32 << 31) | (1 << 12)).to_le_bytes());
        b[12..16].copy_from_slice(&(1u32 << 30).to_le_bytes());
        b[16..20].copy_from_slice(&(4u32 | (9 << 15)).to_le_bytes());
        b[20..24].copy_from_slice(&(2u32 | (0x7fff << 15)).to_le_bytes());
        let mut got = [0u16; 4];
        let mut n = 0;
        assert_eq!(tx_free(&b, |t| { got[n] = t; n += 1 }), 3);
        assert_eq!(&got[..3], &[4, 9, 2]);
    }
}
