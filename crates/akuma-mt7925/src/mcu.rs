//! MCU commands and events: `mt7925_mcu_fill_message`'s two headers, the
//! sequence counter, and `struct mt7925_mcu_rxd`.
//!
//! A command is a 32-byte hardware TX descriptor (`txd[8]`) followed by a
//! command header and the body:
//!
//! - **legacy** (`struct mt76_connac2_mcu_txd`, 64 bytes of header): the
//!   download commands — `PATCH_SEM_CONTROL`, `PATCH_START_REQ`,
//!   `TARGET_ADDRESS_LEN_REQ`, `PATCH_FINISH_REQ`, `FW_START_REQ`.
//! - **UNI** (`struct mt76_connac2_mcu_uni_txd`, 48 bytes): everything after
//!   the firmware runs.
//! - `FW_SCATTER` (a firmware chunk) has **no** header at all, but still
//!   takes a sequence number — which is why the recorded sequence numbers
//!   jump (1, 2, 13, 8, ...): the chunks in between consumed them.
//!
//! An event is a 32-byte RX descriptor, then `len`, `pkt_type_id`, `eid`,
//! `seq`, `option`, `ext_eid`, `s2d_index`, and the payload at byte 44.

/// Bytes of a legacy and a UNI command header, TXD included.
pub const LEGACY_HDR: usize = 64;
pub const UNI_HDR: usize = 48;
/// Bytes of an event header (`struct mt7925_mcu_rxd`, without `tlv[]`).
pub const EVT_HDR: usize = 44;

/// Legacy command ids (`MCU_CMD_*`).
pub mod cid {
    pub const TARGET_ADDRESS_LEN_REQ: u8 = 0x01;
    pub const FW_START_REQ: u8 = 0x02;
    pub const PATCH_START_REQ: u8 = 0x05;
    pub const PATCH_FINISH_REQ: u8 = 0x07;
    pub const PATCH_SEM_CONTROL: u8 = 0x10;
}

/// UNI command ids (`MCU_UNI_CMD_*`).
pub mod uni {
    pub const DEV_INFO_UPDATE: u16 = 0x01;
    pub const BSS_INFO_UPDATE: u16 = 0x02;
    pub const STA_REC_UPDATE: u16 = 0x03;
    pub const SUSPEND: u16 = 0x05;
    pub const OFFLOAD: u16 = 0x06;
    pub const HIF_CTRL: u16 = 0x07;
    pub const BAND_CONFIG: u16 = 0x08;
    pub const WSYS_CONFIG: u16 = 0x0b;
    pub const CHIP_CONFIG: u16 = 0x0e;
    pub const POWER_CTRL: u16 = 0x0f;
    pub const SET_DOMAIN_INFO: u16 = 0x15;
    pub const SCAN_REQ: u16 = 0x16;
    pub const ROC: u16 = 0x27;
    pub const SET_POWER_LIMIT: u16 = 0x2c;
    pub const EFUSE_CTRL: u16 = 0x2d;
}

/// What a command is, for framing (`cmd`'s `__MCU_CMD_FIELD_*` bits).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd {
    /// `MCU_CMD(x)`: legacy header, `set_query = MCU_Q_NA`.
    Legacy(u8),
    /// `MCU_UNI_CMD(x)` (set) or `MCU_WM_UNI_CMD_QUERY(x)` (query).
    Uni { id: u16, query: bool },
    /// `MCU_CMD(FW_SCATTER)`: no header, ring 16.
    Scatter,
}

// `MT_TXD0_*`, `MT_TXD1_HDR_FORMAT` (connac3, bits 15:14), and the values
// `mt7925_mcu_fill_message` puts in them.
const TXD0_PKT_FMT_CMD: u32 = 2 << 23;
const TXD0_Q_IDX_MCU_RX_Q0: u32 = 0x20 << 25;
const TXD1_HDR_FORMAT_CMD: u32 = 1 << 14;
/// `MCU_PQ_ID(MT_TX_PORT_IDX_MCU, MT_TX_MCU_PORT_RX_Q0)`.
/// (`(1 << 15) | (0x20 << 10)`: both terms are bit 15 — the trace's `0x8000`.)
const PQ_ID: u16 = 0x8000;
const MCU_PKT_ID: u8 = 0xa0;
const MCU_Q_NA: u8 = 3;
// `MCU_CMD_ACK`, `MCU_CMD_UNI`, `MCU_CMD_SET`.
const OPT_ACK: u8 = 1 << 0;
const OPT_UNI: u8 = 1 << 1;
const OPT_SET: u8 = 1 << 2;

/// The sequence counter (`mdev->mcu.msg_seq`): 1..=15, never 0.
#[derive(Clone, Copy, Debug, Default)]
pub struct Seq(u32);

impl Seq {
    #[must_use]
    pub const fn new() -> Self {
        Self(0)
    }
}

impl Seq {
    /// The next sequence number, as `mt7925_mcu_fill_message` takes it.
    pub fn take(&mut self) -> u8 {
        self.0 = self.0.wrapping_add(1);
        let mut s = (self.0 & 0xf) as u8;
        if s == 0 {
            self.0 = self.0.wrapping_add(1);
            s = (self.0 & 0xf) as u8;
        }
        s
    }
}

/// Header length of `cmd`.
#[must_use]
pub const fn header_len(cmd: Cmd) -> usize {
    match cmd {
        Cmd::Legacy(_) => LEGACY_HDR,
        Cmd::Uni { .. } => UNI_HDR,
        Cmd::Scatter => 0,
    }
}

/// Write `cmd`'s header for a body of `body_len` bytes into `out` (which
/// must be [`header_len`] long). The body follows the header in the buffer.
pub fn write_header(out: &mut [u8], cmd: Cmd, seq: u8, body_len: usize) {
    let total = header_len(cmd) + body_len;
    out.fill(0);
    if matches!(cmd, Cmd::Scatter) {
        return;
    }
    let dw0 = (total as u32 & 0xffff) | TXD0_PKT_FMT_CMD | TXD0_Q_IDX_MCU_RX_Q0;
    out[0..4].copy_from_slice(&dw0.to_le_bytes());
    out[4..8].copy_from_slice(&TXD1_HDR_FORMAT_CMD.to_le_bytes());
    out[32..34].copy_from_slice(&((total - 32) as u16).to_le_bytes());
    match cmd {
        Cmd::Legacy(id) => {
            out[34..36].copy_from_slice(&PQ_ID.to_le_bytes());
            out[36] = id;
            out[37] = MCU_PKT_ID;
            out[38] = MCU_Q_NA;
            out[39] = seq;
            // uc_d2b0_rev, ext_cid, s2d_index (H2N), ext_cid_ack: all 0.
        }
        Cmd::Uni { id, query } => {
            out[34..36].copy_from_slice(&id.to_le_bytes());
            out[37] = MCU_PKT_ID;
            out[39] = seq;
            let mut opt = if query { OPT_ACK | OPT_UNI } else { OPT_ACK | OPT_UNI | OPT_SET };
            if id == uni::HIF_CTRL || id == uni::CHIP_CONFIG {
                opt &= !OPT_ACK;
            }
            out[43] = opt;
        }
        Cmd::Scatter => {}
    }
}

/// A received event, by its header fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    pub eid: u8,
    pub seq: u8,
    pub option: u8,
    pub ext_eid: u8,
}

/// `MCU_UNI_EVENT_*` ids this driver looks at.
pub mod eid {
    /// The generic answer to a UNI command (`MCU_UNI_EVENT_RESULT`).
    pub const UNI_RESULT: u8 = 0x01;
    /// The NIC capability answer.
    pub const UNI_CHIP_CONFIG: u8 = 0x43;
}

/// Parse an event's header.
#[must_use]
pub fn parse_event(buf: &[u8]) -> Option<Event> {
    if buf.len() < EVT_HDR {
        return None;
    }
    Some(Event { eid: buf[36], seq: buf[37], option: buf[38], ext_eid: buf[40] })
}

/// The MT7925 sends unsolicited UNI messages as MCU packets, rather than
/// the normal 802.11 frames that also arrive on the event ring.
#[must_use]
pub fn unsolicited_event(buf: &[u8]) -> Option<Event> {
    const RX_EVENT: u32 = 7;
    const NORMAL_MCU_FRAME: u32 = 1;
    const UNSOLICITED: u8 = 1 << 2;
    let word = u32::from_le_bytes(*buf.first_chunk()?);
    if word >> 27 != RX_EVENT || (word >> 16) & 0xf == NORMAL_MCU_FRAME {
        return None;
    }
    parse_event(buf).filter(|event| event.option & UNSOLICITED != 0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BeaconLoss {
    pub bss_index: u8,
    pub reason: u8,
}

/// Decode the station index and raw reason from `mt7925_uni_beacon_loss_event`.
#[must_use]
pub fn beacon_loss(buf: &[u8]) -> Option<BeaconLoss> {
    const BSS_BEACON_LOSS: u8 = 0x0c;
    let event = unsolicited_event(buf)?;
    if event.eid != BSS_BEACON_LOSS {
        return None;
    }
    let payload = buf.get(EVT_HDR..)?;
    let &[bss_index, _, _, _, _, _, len_lo, len_hi, reason, _, _, _] = payload.first_chunk()?;
    let len = usize::from(u16::from_le_bytes([len_lo, len_hi]));
    (len >= 8 && len <= payload.len() - 4).then_some(BeaconLoss { bss_index, reason })
}

/// `mt7925_mcu_parse_response`'s status for `PATCH_SEM_CONTROL` and
/// `PATCH_FINISH_REQ`: the byte at `sizeof(rxd) - 4`.
#[must_use]
pub fn legacy_status(buf: &[u8]) -> Option<u8> {
    buf.get(EVT_HDR - 4).copied()
}

/// `PATCH_SEM_CONTROL`'s answers.
pub const PATCH_IS_DL: u8 = 1;
pub const PATCH_NOT_DL_SEM_SUCCESS: u8 = 2;
pub const PATCH_REL_SEM_SUCCESS: u8 = 3;

/// The 4-byte `tag`/`len` header of a UNI TLV.
pub fn tlv(out: &mut [u8], tag: u16, len: u16) {
    out[0..2].copy_from_slice(&tag.to_le_bytes());
    out[2..4].copy_from_slice(&len.to_le_bytes());
}

/// Walk the TLVs of `buf` (each `len` bytes long, header included), calling
/// `f(tag, value)` for each. Stops at the first malformed one.
pub fn each_tlv(mut buf: &[u8], mut f: impl FnMut(u16, &[u8])) {
    while buf.len() >= 4 {
        let tag = u16::from_le_bytes([buf[0], buf[1]]);
        let len = u16::from_le_bytes([buf[2], buf[3]]) as usize;
        if len < 4 || len > buf.len() {
            return;
        }
        f(tag, &buf[4..len]);
        buf = &buf[len..];
    }
}

/// What `mt7925_mcu_get_nic_capability` keeps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NicCap {
    /// MT_NIC_CAP_PHY, mt7925/mcu.c mt7925_mcu_parse_phy_cap.
    pub nss: u8,
    pub mac: [u8; 6],
    pub has_6ghz: bool,
    pub chip_cap: u64,
    /// Elements the header announced, and how many were walked.
    pub elements: u16,
    pub walked: u16,
}

/// `MT_NIC_CAP_*`.
const NIC_CAP_PHY: u16 = 8;
const NIC_CAP_MAC_ADDR: u16 = 7;
const NIC_CAP_6G: u16 = 0x18;
const NIC_CAP_CHIP_CAP: u16 = 0x20;

/// Parse the payload (after [`EVT_HDR`]) of the `CHIP_CONFIG` answer:
/// `n_element`, two reserved bytes, then the TLVs.
#[must_use]
pub fn parse_nic_cap(payload: &[u8]) -> Option<NicCap> {
    if payload.len() < 4 {
        return None;
    }
    let mut cap = NicCap { elements: u16::from_le_bytes([payload[0], payload[1]]), ..NicCap::default() };
    let mut left = cap.elements;
    each_tlv(&payload[4..], |tag, v| {
        if left == 0 {
            return;
        }
        left -= 1;
        cap.walked += 1;
        match tag {
            NIC_CAP_PHY if v.len() >= 5 => cap.nss = v[4],
            NIC_CAP_MAC_ADDR if v.len() >= 6 => cap.mac.copy_from_slice(&v[..6]),
            NIC_CAP_6G if !v.is_empty() => cap.has_6ghz = v[0] != 0,
            NIC_CAP_CHIP_CAP if v.len() >= 8 => cap.chip_cap = u64::from_le_bytes(v[..8].try_into().unwrap_or([0; 8])),
            _ => {}
        }
    });
    Some(cap)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    fn hex(s: &str) -> [u8; 64] {
        let d: std::vec::Vec<u8> = s.bytes().filter(u8::is_ascii_hexdigit).collect();
        core::array::from_fn(|i| u8::from_str_radix(core::str::from_utf8(&d[2 * i..2 * i + 2]).unwrap(), 16).unwrap())
    }

    #[test]
    fn sequence_skips_zero_and_counts_scatters() {
        let mut s = Seq::default();
        let got: [u8; 17] = core::array::from_fn(|_| s.take());
        assert_eq!(got, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 1, 2]);
    }

    /// The first command of the W0 load run, byte for byte: PATCH_SEM_CONTROL
    /// (get), seq 1, 68 bytes.
    #[test]
    fn legacy_header_matches_the_trace() {
        let mut h = [0u8; LEGACY_HDR];
        write_header(&mut h, Cmd::Legacy(cid::PATCH_SEM_CONTROL), 1, 4);
        let want = hex(
            "44000041 00400000 00000000 00000000 00000000 00000000 00000000 00000000 \
             24000080 10a00301 00000000 00000000 00000000 00000000 00000000 00000000",
        );
        assert_eq!(h, want);
    }

    /// The NIC-capability query of the same run: UNI CHIP_CONFIG, seq 9,
    /// option 6 (CHIP_CONFIG drops the ACK bit), 56 bytes.
    #[test]
    fn uni_header_matches_the_trace() {
        let mut h = [0u8; UNI_HDR];
        write_header(&mut h, Cmd::Uni { id: uni::CHIP_CONFIG, query: false }, 9, 8);
        assert_eq!(&h[..8], &[0x38, 0, 0, 0x41, 0, 0x40, 0, 0]);
        assert_eq!(&h[32..48], &[0x18, 0, 0x0e, 0, 0, 0xa0, 0, 9, 0, 0, 0, 6, 0, 0, 0, 0]);
        let mut q = [0u8; UNI_HDR];
        write_header(&mut q, Cmd::Uni { id: uni::EFUSE_CTRL, query: true }, 10, 32);
        assert_eq!(q[43], 3, "a query is ACK|UNI");
        write_header(&mut q, Cmd::Uni { id: uni::WSYS_CONFIG, query: false }, 5, 12);
        assert_eq!(q[43], 7, "a set is ACK|UNI|SET");
    }

    #[test]
    fn event_header_and_legacy_status() {
        // The PATCH_SEM_CONTROL answer: eid 4, seq 1, status 2 (semaphore got).
        let mut e = [0u8; EVT_HDR];
        e[32..44].copy_from_slice(&[0x0c, 0, 7, 0, 4, 1, 0, 0, 2, 0, 0, 0]);
        assert_eq!(parse_event(&e), Some(Event { eid: 4, seq: 1, option: 0, ext_eid: 2 }));
        assert_eq!(legacy_status(&e), Some(PATCH_NOT_DL_SEM_SUCCESS));
        assert_eq!(parse_event(&e[..40]), None);
    }

    #[test]
    fn phy_nss_is_bounded_by_the_tlv() {
        let mut p = [1, 0, 0, 0, 8, 0, 12, 0, 1, 1, 1, 3, 2, 0, 0, 0];
        assert_eq!(parse_nic_cap(&p).unwrap().nss, 2);
        p[6] = 8;
        assert_eq!(parse_nic_cap(&p).unwrap().nss, 0);
    }

    #[test]
    fn nic_cap_finds_the_mac() {
        let mut p = [0u8; 4 + 8 + 12 + 8 + 12];
        p[0] = 3; // three elements
        tlv(&mut p[4..], 0, 8); // TX_RESOURCE, 4 bytes of value
        tlv(&mut p[12..], 7, 12);
        p[16..22].copy_from_slice(&[0x02, 0x11, 0x22, 0x33, 0x44, 0x55]);
        tlv(&mut p[24..], 0x18, 8);
        p[28] = 1;
        let c = parse_nic_cap(&p).unwrap();
        assert_eq!(c.mac, [0x02, 0x11, 0x22, 0x33, 0x44, 0x55]);
        assert!(c.has_6ghz);
        assert_eq!((c.elements, c.walked), (3, 3));
    }

    #[test]
    fn malformed_tlvs_stop_the_walk() {
        let mut p = [0u8; 16];
        tlv(&mut p, 1, 2); // shorter than its own header
        let mut n = 0;
        each_tlv(&p, |_, _| n += 1);
        assert_eq!(n, 0);
        tlv(&mut p, 1, 400); // longer than the buffer
        each_tlv(&p, |_, _| n += 1);
        assert_eq!(n, 0);
    }
}
