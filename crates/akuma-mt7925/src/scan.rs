//! Stage W2: from running firmware to a scan.
//!
//! The UNI command bodies mt76 sends between `mt7925_run_firmware` and the
//! first `SCAN_REQ`, the scan request itself, and the two things a scan sends
//! back: 802.11 frames on the event queue and `SCAN_DONE`.
//!
//! Each builder writes one command body (what follows the 48-byte UNI header)
//! into `out` and returns its length, `None` if `out` is too short. They are
//! the MT7925 arm of their mt76 namesakes with mt76's struct field names in the
//! comments, and the tests check them byte for byte against what Linux sent on
//! yoga7 (the W0 join run), the MAC address replaced.
//!
//! # What the firmware sends back
//!
//! A scan's beacons and probe responses come up the **event** ring, not the
//! data ring: an RX descriptor of `PKT_TYPE_RX_EVENT` with `PKT_FLAG` 1, which
//! `mt7925_queue_rx_skb` turns into `PKT_TYPE_NORMAL_MCU` and hands to
//! `mt7925_mac_fill_rx` as an ordinary received frame. [`frame`] does the part
//! of `mt7925_mac_fill_rx` that finds the 802.11 header (the optional
//! descriptor groups, the header padding) and the channel. `SCAN_DONE` is an
//! ordinary UNI event, eid [`EID_SCAN_DONE`].

use crate::mcu::{EVT_HDR, tlv};

/// `MCU_UNI_EVENT_SCAN_DONE`.
pub const EID_SCAN_DONE: u8 = 0x0e;
/// `MCU_UNI_EVENT_RESULT` carries the answered command id at payload byte 0
/// and the status at byte 4; see [`result_status`].
pub const EID_RESULT: u8 = crate::mcu::eid::UNI_RESULT;

/// A channel, as the scan and domain commands number bands: 1 = 2.4 GHz, 2 =
/// 5 GHz, 3 = 6 GHz.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Channel {
    pub band: u8,
    pub num: u8,
    /// `ieee80211_channel.flags` as Linux's regulatory code left them under
    /// the world domain `00` (`IEEE80211_CHAN_NO_IR`, `_RADAR`, `_NO_HT40*`,
    /// ...): `SET_DOMAIN_INFO` passes them to the firmware as they are.
    pub flags: u32,
}

const fn c(band: u8, num: u8, flags: u32) -> Channel {
    Channel { band, num, flags }
}

/// Every channel Linux enabled on yoga7 (world domain), in its order — the
/// list `mt7925_mcu_set_channel_domain` sent and the scan request scanned.
pub const CHANNELS: [Channel; 39] = [
    c(1, 1, 0x801a0),
    c(1, 2, 0x801a0),
    c(1, 3, 0x801a0),
    c(1, 4, 0x801a0),
    c(1, 5, 0x80180),
    c(1, 6, 0x80180),
    c(1, 7, 0x80180),
    c(1, 8, 0x80180),
    c(1, 9, 0x80180),
    c(1, 10, 0x80190),
    c(1, 11, 0x80190),
    c(1, 12, 0x80112),
    c(1, 13, 0x80112),
    c(1, 14, 0x801f2),
    c(2, 36, 0x80022),
    c(2, 40, 0x80002),
    c(2, 44, 0x80002),
    c(2, 48, 0x80002),
    c(2, 52, 0x8000a),
    c(2, 56, 0x8000a),
    c(2, 60, 0x8000a),
    c(2, 64, 0x8001a),
    c(2, 100, 0x8002a),
    c(2, 104, 0x8000a),
    c(2, 108, 0x8000a),
    c(2, 112, 0x8000a),
    c(2, 116, 0x8000a),
    c(2, 120, 0x8000a),
    c(2, 124, 0x8000a),
    c(2, 128, 0x8000a),
    c(2, 132, 0x8000a),
    c(2, 136, 0x8000a),
    c(2, 140, 0x8000a),
    c(2, 144, 0x8001a),
    c(2, 149, 0x80122),
    c(2, 153, 0x80102),
    c(2, 157, 0x80102),
    c(2, 161, 0x80102),
    c(2, 165, 0x80112),
];

fn put(out: &mut [u8], len: usize) -> Option<&mut [u8]> {
    let o = out.get_mut(..len)?;
    o.fill(0);
    Some(o)
}

fn le16(o: &mut [u8], at: usize, v: u16) {
    o[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

fn le32(o: &mut [u8], at: usize, v: u32) {
    o[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// `mt7925_mcu_set_eeprom`: `EFUSE_CTRL` / `UNI_EFUSE_BUFFER_MODE`, the
/// calibration taken from the card's own efuse (`EE_MODE_EFUSE`, whole).
pub fn efuse_buffer_mode(out: &mut [u8]) -> Option<usize> {
    let o = put(out, 12)?;
    tlv(&mut o[4..], 2, 8); // UNI_EFUSE_BUFFER_MODE, sizeof(req) - 4
    o[8] = 0; // buffer_mode = EE_MODE_EFUSE
    o[9] = 1; // format = EE_FORMAT_WHOLE
    Some(12)
}

/// `mt7925_mcu_set_channel_domain` for `channels`: `SET_DOMAIN_INFO`,
/// country `00`, 2.4 GHz 20/40, 5 and 6 GHz up to 160 MHz.
pub fn channel_domain(out: &mut [u8], channels: &[Channel]) -> Option<usize> {
    let len = 16 + channels.len() * 8;
    let o = put(out, len)?;
    o[0] = b'0'; // alpha2
    o[1] = b'0';
    o[4] = 0; // bw_2g = BW_20_40M
    o[5] = 3; // bw_5g = BW_20_40_80_160M
    o[6] = 3; // bw_6g
    tlv(&mut o[8..], 2, (len - 8) as u16);
    for (band, at) in [(1u8, 12), (2, 13), (3, 14)] {
        o[at] = channels.iter().filter(|c| c.band == band).count() as u8; // n_2ch, n_5ch, n_6ch
    }
    for (i, ch) in channels.iter().enumerate() {
        let at = 16 + i * 8;
        le16(o, at, u16::from(ch.num)); // hw_value
        le32(o, at + 4, ch.flags);
    }
    Some(len)
}

/// `mt7925_mcu_set_rts_thresh(phy, 0x92b)`, as `__mt7925_start` sends it:
/// `BAND_CONFIG` / `UNI_BAND_CONFIG_RTS_THRESHOLD`, band 0.
pub fn rts_thresh(out: &mut [u8], thresh: u32) -> Option<usize> {
    let o = put(out, 16)?;
    tlv(&mut o[4..], 0x08, 12);
    le32(o, 8, thresh); // len_thresh
    le32(o, 12, 2); // pkt_thresh
    Some(16)
}

/// `MT792x_WTBL_RESERVED - idx`: the WTBL entry of interface `idx`, its own
/// broadcast/multicast station.
#[must_use]
pub const fn vif_wcid(idx: u8) -> u16 {
    19 - idx as u16
}

/// The first half of `mt76_connac_mcu_uni_add_dev(enable)`: `DEV_INFO_UPDATE`
/// / `DEV_INFO_ACTIVE` for own-MAC index `omac`, band "any" (`0xff`).
pub fn dev_info(out: &mut [u8], omac: u8, mac: &[u8; 6]) -> Option<usize> {
    let o = put(out, 16)?;
    o[0] = omac; // hdr.omac_idx
    o[1] = 0xff; // hdr.band_idx
    tlv(&mut o[4..], 0, 12); // DEV_INFO_ACTIVE, sizeof(req_tlv)
    o[8] = 1; // active
    o[9] = 0; // link_idx
    o[10..16].copy_from_slice(mac);
    Some(16)
}

/// The second half: `BSS_INFO_UPDATE` / `UNI_BSS_INFO_BASIC` for a station
/// interface `idx` (`CONNECTION_INFRA_STA`), not yet connected (no BSSID).
pub fn bss_basic(out: &mut [u8], idx: u8) -> Option<usize> {
    let o = put(out, 36)?;
    o[0] = idx; // hdr.bss_idx
    tlv(&mut o[4..], 0, 32); // UNI_BSS_INFO_BASIC, sizeof(mt76_connac_bss_basic_tlv)
    o[8] = 1; // active
    o[9] = idx; // omac_idx
    o[10] = idx; // hw_bss_idx
    o[11] = 0xff; // band_idx
    le32(o, 12, 0x0001_0001); // conn_type = CONNECTION_INFRA_STA
    o[16] = 1; // conn_state
    o[17] = idx % 4; // wmm_idx
    // bssid[6] at 18: zero until association.
    le16(o, 24, vif_wcid(idx)); // bmc_tx_wlan_idx
    le16(o, 30, vif_wcid(idx)); // sta_idx
    Some(36)
}

// `struct scan_*_tlv` sizes, header included.
const SCAN_REQ_LEN: usize = 20;
const SCAN_SSID_LEN: usize = 8 + 10 * 36; // MT7925_RNR_SCAN_MAX_BSSIDS ssids
const SCAN_BSSID_LEN: usize = 16;
const SCAN_CHANNEL_LEN: usize = 8 + 64 * 2;
const SCAN_MISC_LEN: usize = 12;
/// Passive dwell exceeds a 100-TU (102.4 ms) beacon interval with RF margin.
/// Applies to every listed channel: DFS channels must remain passive.
pub const PASSIVE_DWELL_MS: u16 = 120;
pub const SCAN_MARGIN_MS: u16 = 1000;

/// A whole passive scan request body.
pub const SCAN_LEN: usize = 4 + SCAN_REQ_LEN + SCAN_SSID_LEN + SCAN_BSSID_LEN + SCAN_CHANNEL_LEN + SCAN_MISC_LEN;

/// `mt7925_mcu_hw_scan` for a **passive** scan (no SSIDs, so no probe
/// requests and no IE TLV) of `channels` (at most 64) on interface `idx`.
/// `seq` is the 7-bit scan number, independent of the MCU command sequence.
pub fn scan_req(out: &mut [u8], idx: u8, seq: u8, channels: &[Channel]) -> Option<usize> {
    if channels.len() > 64 {
        return None;
    }
    let o = put(out, SCAN_LEN)?;
    o[0] = (seq & 0x7f) | 0x80; // seq_num | band_idx (0xff) << 7
    o[1] = idx; // bss_idx
    let mut at = 4;
    tlv(&mut o[at..], 1, SCAN_REQ_LEN as u16); // UNI_SCAN_REQ
    o[at + 4] = 0; // scan_type: passive
    o[at + 5] = 0; // probe_req_num
    o[at + 6] = 1 << 5; // scan_func = SCAN_FUNC_SPLIT_SCAN
    le16(o, at + 8, PASSIVE_DWELL_MS); // channel_min_dwell_time
    le16(o, at + 10, PASSIVE_DWELL_MS); // channel_dwell_time
    le16(o, at + 12, channels.len() as u16 * PASSIVE_DWELL_MS + SCAN_MARGIN_MS); // timeout_value
    at += SCAN_REQ_LEN;
    tlv(&mut o[at..], 10, SCAN_SSID_LEN as u16); // UNI_SCAN_SSID
    o[at + 4] = 1; // ssid_type = BIT(0), wildcard
    at += SCAN_SSID_LEN;
    tlv(&mut o[at..], 11, SCAN_BSSID_LEN as u16); // UNI_SCAN_BSSID
    o[at + 4..at + 10].fill(0xff); // bssid = sreq->bssid, broadcast
    at += SCAN_BSSID_LEN;
    tlv(&mut o[at..], 12, SCAN_CHANNEL_LEN as u16); // UNI_SCAN_CHANNEL
    o[at + 4] = if channels.is_empty() { 0 } else { 4 }; // channel_type: specified
    o[at + 5] = channels.len() as u8;
    for (i, ch) in channels.iter().enumerate() {
        o[at + 8 + 2 * i] = ch.band;
        o[at + 9 + 2 * i] = ch.num;
    }
    at += SCAN_CHANNEL_LEN;
    tlv(&mut o[at..], 14, SCAN_MISC_LEN as u16); // UNI_SCAN_MISC
    Some(SCAN_LEN)
}

/// `MCU_UNI_EVENT_RESULT`'s `(cid, status)`, from a whole event.
#[must_use]
pub fn result_status(evt: &[u8]) -> Option<(u16, u32)> {
    let p = evt.get(EVT_HDR..EVT_HDR + 8)?;
    Some((u16::from(p[0]), u32::from_le_bytes([p[4], p[5], p[6], p[7]])))
}

/// First payload byte of a `SCAN_DONE` event, used by the bring-up smoke test.
#[must_use]
pub fn scan_done(evt: &[u8]) -> Option<u8> {
    (evt.get(36) == Some(&EID_SCAN_DONE)).then(|| evt.get(EVT_HDR).copied()).flatten()
}

/// The hardware scan completion TLV. The same event ID also carries
/// channel information and scheduled scan results.
#[must_use]
pub fn hw_scan_done(evt: &[u8]) -> bool {
    if crate::mcu::unsolicited_event(evt).is_none_or(|header| header.eid != EID_SCAN_DONE) {
        return false;
    }
    // FreeBSD mt7925_scan_work skips four bytes after the MCU RX descriptor.
    let Some(mut tlvs) = evt.get(EVT_HDR + 4..) else { return false };
    while let Some(&[tag_lo, tag_hi, len_lo, len_hi]) = tlvs.first_chunk::<4>() {
        let len = usize::from(u16::from_le_bytes([len_lo, len_hi]));
        if len < 4 || len > tlvs.len() {
            return false;
        }
        if u16::from_le_bytes([tag_lo, tag_hi]) == 0 {
            return true; // UNI_EVENT_SCAN_DONE_BASIC
        }
        tlvs = &tlvs[len..];
    }
    false
}

/// `UNI_SCAN_CANCEL` uses the seven-bit scan number and the BSS index.
#[must_use]
pub fn cancel_request(idx: u8, seq: u8) -> [u8; 12] {
    let mut body = [0; 12];
    body[0] = seq & 0x7f;
    body[1] = idx;
    tlv(&mut body[4..], 2, 8);
    body
}

/// A prior scan may still produce an untagged completion after a timeout.
#[derive(Default)]
pub enum CompletionFence {
    #[default]
    Clear,
    Waiting,
    Ambiguous,
}

impl CompletionFence {
    /// Call just before sending a scan, after draining any prior completion.
    /// Once two scans may have outstanding events, a later BASIC event
    /// cannot establish which scan completed.
    pub fn begin(&mut self, drained: bool) -> bool {
        match self {
            Self::Clear => true,
            Self::Waiting if drained => {
                *self = Self::Clear;
                true
            }
            _ => {
                *self = Self::Ambiguous;
                false
            }
        }
    }

    pub fn missed(&mut self) {
        if matches!(self, Self::Clear) {
            *self = Self::Waiting;
        }
    }
}

// The RX descriptor (connac3): `MT_RXD0_*`, `MT_RXD1_NORMAL_GROUP_*`,
// `MT_RXD2_NORMAL_HDR_OFFSET`, `MT_RXD3_NORMAL_CH_FREQ`.
const RXD0_PKT_TYPE_SHIFT: u32 = 27;
const RXD0_PKT_FLAG_SHIFT: u32 = 16;
const PKT_TYPE_NORMAL: u32 = 2;
const PKT_TYPE_RX_EVENT: u32 = 7;
const RXD1_GROUP_1: u32 = 1 << 16;
const RXD1_GROUP_2: u32 = 1 << 17;
const RXD1_GROUP_3: u32 = 1 << 18;
const RXD1_GROUP_4: u32 = 1 << 19;
const RXD1_GROUP_5: u32 = 1 << 20;
/// `MT_RXD3_NORMAL_FCS_ERR`. DW1 bits 27-28 are the band index, which is
/// what this constant used to read.
const RXD3_FCS_ERR: u32 = 1 << 24;
const RXD2_HDR_TRANS: u32 = 1 << 7;
/// `MT_RXD1_NORMAL_KEY_ID`, `_CM`, `_CLM`, `_ICV_ERR`, `MT_RXD2_NORMAL_SEC_MODE`.
const RXD1_KEY_ID_SHIFT: u32 = 21;
const RXD1_CM: u32 = 1 << 23;
const RXD1_CLM: u32 = 1 << 24;
const RXD1_ICV_ERR: u32 = 1 << 25;
const RXD2_SEC_MODE_SHIFT: u32 = 16;

/// A received 802.11 frame, located.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame<'a> {
    /// The 802.11 header onwards, without an FCS.
    pub body: &'a [u8],
    /// The channel it arrived on (`MT_RXD3_NORMAL_CH_FREQ`; above 180 is a
    /// 6 GHz index, as `mt792x_get_status_freq_info` decodes it).
    pub channel: u8,
    /// Chain 0's RCPI from the P-RXV group, 0 if absent: dBm = (rcpi - 220) / 2.
    pub rcpi: u8,
    /// The card decrypted it with a key it holds: the CCMP header and MIC are
    /// **gone** from `body` (the Protected bit is still set), and this is
    /// what the header said. `None` for a frame the card did not decrypt.
    pub decrypted: Option<Decrypted>,
    /// RXD2_NORMAL_NON_AMPDU clear (mt7925/mac.c, mt76_connac3_mac.h).
    pub ampdu: bool,
}

/// What the stripped CCMP header of a decrypted frame said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decrypted {
    pub keyid: u8,
    /// The 48-bit packet number, from descriptor group 1 (`status->iv`).
    pub pn: u64,
}

fn dw(b: &[u8], i: usize) -> Option<u32> {
    b.get(4 * i..4 * i + 4).map(|d| u32::from_le_bytes([d[0], d[1], d[2], d[3]]))
}

/// The 802.11 frame in an event-ring (or data-ring) buffer.
///
/// As `mt7925_mac_fill_rx` finds it: `None` for anything but a normal frame (an
/// MCU event, a TX status), a frame with a bad FCS, one the hardware
/// translated to an Ethernet header, or one that failed decryption (an ICV or
/// MIC error). A cipher mismatch -- an unencrypted frame on a keyed link --
/// comes back with `decrypted: None`, for the caller to judge.
#[must_use]
pub fn frame(buf: &[u8]) -> Option<Frame<'_>> {
    let (d0, d1, d2, d3) = (dw(buf, 0)?, dw(buf, 1)?, dw(buf, 2)?, dw(buf, 3)?);
    let ty = d0 >> RXD0_PKT_TYPE_SHIFT;
    let flag = (d0 >> RXD0_PKT_FLAG_SHIFT) & 0xf;
    let normal = ty == PKT_TYPE_NORMAL || (ty == PKT_TYPE_RX_EVENT && flag == 1);
    if !normal || d3 & RXD3_FCS_ERR != 0 || d2 & RXD2_HDR_TRANS != 0 {
        return None;
    }
    let sec_mode = (d2 >> RXD2_SEC_MODE_SHIFT) & 0x1f;
    // An ICV or MIC failure is a frame that claimed protection and failed it.
    if d1 & RXD1_ICV_ERR != 0 {
        return None;
    }
    // A cipher mismatch is **not** an error: the link has a key, and this frame
    // was not encrypted with it. That is every unprotected management frame
    // from the AP once the pairwise key is in -- the Block Ack action frames
    // among them, which this drop hid, so no agreement ever started. Pass it
    // on undecrypted, as `mt7925_mac_fill_rx` does (it marks a frame decrypted
    // only without CM/CLM); the station refuses undecrypted *data* itself.
    let mismatch = d1 & (RXD1_CM | RXD1_CLM) != 0;
    let sec_mode = if mismatch { 0 } else { sec_mode };
    let len = (d0 & 0xffff) as usize; // reject truncated MPDUs
    let mut at = 32;
    if d1 & RXD1_GROUP_4 != 0 {
        at += 16;
    }
    let mut decrypted = None;
    if d1 & RXD1_GROUP_1 != 0 {
        if sec_mode != 0 {
            let iv = buf.get(at..at + 6)?;
            let pn = iv.iter().rev().fold(0u64, |a, b| a << 8 | u64::from(*b));
            decrypted = Some(Decrypted { keyid: ((d1 >> RXD1_KEY_ID_SHIFT) & 3) as u8, pn });
        }
        at += 16;
    } else if sec_mode != 0 {
        return None; // decrypted, but no packet number to check replay with
    }
    if d1 & RXD1_GROUP_2 != 0 {
        at += 16;
    }
    let mut rcpi = 0;
    if d1 & RXD1_GROUP_3 != 0 {
        rcpi = *buf.get(at + 12)?; // P-RXV dword 3, `MT_PRXV_RCPI0`
        at += 16;
        if d1 & RXD1_GROUP_5 != 0 {
            at += 96;
        }
    }
    let remove_pad = ((d2 >> 13) & 7) as usize;
    at += 2 * remove_pad;
    let body = buf.get(at..len)?;
    // A compressed single-TID BAR is only 20 bytes without FCS.
    let min = if body.first() == Some(&0x84) { 20 } else { 24 };
    (body.len() >= min).then_some(Frame {
        body,
        channel: ((d3 >> 8) & 0xff) as u8,
        rcpi,
        decrypted,
        ampdu: d1 & RXD1_GROUP_2 != 0 && d2 & (1 << 30) == 0,
    })
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    fn hex(s: &str) -> Vec<u8> {
        let d: Vec<u8> = s.bytes().filter(u8::is_ascii_hexdigit).collect();
        d.chunks(2).map(|p| u8::from_str_radix(core::str::from_utf8(p).unwrap(), 16).unwrap()).collect()
    }

    const MAC: [u8; 6] = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];

    #[test]
    fn efuse_matches_the_trace() {
        let mut b = [0xaa; 32];
        assert_eq!(efuse_buffer_mode(&mut b), Some(12));
        assert_eq!(&b[..12], &hex("00000000 02000800 00010000")[..]);
    }

    #[test]
    fn rts_matches_the_trace() {
        let mut b = [0u8; 16];
        rts_thresh(&mut b, 0x92b).unwrap();
        assert_eq!(&b[..], &hex("00000000 08000c00 2b090000 02000000")[..]);
    }

    #[test]
    fn dev_and_bss_match_the_trace() {
        let mut b = [0u8; 36];
        dev_info(&mut b, 0, &MAC).unwrap();
        assert_eq!(&b[..16], &hex("00ff0000 00000c00 0100 021122334455")[..]);
        bss_basic(&mut b, 0).unwrap();
        assert_eq!(
            &b[..],
            &hex("00000000 00002000 010000ff 01000100 01000000 00000000 13000000 00001300 00000000")[..]
        );
    }

    #[test]
    fn domain_matches_the_trace() {
        let mut b = [0u8; 400];
        assert_eq!(channel_domain(&mut b, &CHANNELS), Some(328));
        assert_eq!(&b[..24], &hex("30300000 00030300 02004001 0e190000 01000000 a0010800")[..]);
        // ch 165, last
        assert_eq!(&b[320..328], &hex("a5000000 12010800")[..]);
    }

    /// Linux's request was active (two SSID probes and an IE TLV); this one is
    /// passive, with explicit passive dwell and timeout budgets.
    #[test]
    fn scan_request_layout() {
        let mut b = [0u8; SCAN_LEN];
        assert_eq!(scan_req(&mut b, 0, 1, &CHANNELS), Some(556));
        assert_eq!(&b[..12], &hex("81000000 01001400 00002000")[..]);
        assert_eq!(&b[24..32], &hex("0a007001 01000000")[..]);
        assert_eq!(&b[0x188..0x198], &hex("0b001000 ffffffffffff 000000000000")[..]);
        assert_eq!(&b[0x198..0x1a8], &hex("0c008800 04270000 01010102 01030104")[..]);
        assert_eq!(&b[0x1a0 + 2 * 38..0x1a0 + 2 * 39], &[2, 165]);
        assert_eq!(&b[544..548], &hex("0e000c00")[..]);
        assert_eq!(scan_req(&mut b, 0, 1, &[CHANNELS[0]; 65]), None);
    }

    #[test]
    fn passive_plan_covers_dfs_for_a_whole_beacon_interval() {
        let mut b = [0u8; SCAN_LEN];
        scan_req(&mut b, 0, 1, &CHANNELS).unwrap();
        assert_eq!(b[8], 0, "passive: no probes on DFS");
        assert_eq!(u16::from_le_bytes([b[12], b[13]]), PASSIVE_DWELL_MS);
        assert_eq!(u16::from_le_bytes([b[14], b[15]]), PASSIVE_DWELL_MS);
        assert!(u32::from(PASSIVE_DWELL_MS) * 1000 > 100 * 1024);
        let timeout = u16::from_le_bytes([b[16], b[17]]);
        assert_eq!(usize::from(timeout), CHANNELS.len() * usize::from(PASSIVE_DWELL_MS) + usize::from(SCAN_MARGIN_MS));
        assert!(timeout < 8000, "station completion wait must cover the plan");
        for ch in [56, 60] {
            assert!(b[416..416 + 2 * CHANNELS.len()].as_chunks::<2>().0.contains(&[2, ch]));
        }
    }

    #[test]
    fn result_and_done() {
        let mut e = [0u8; 56];
        e[36] = EID_RESULT;
        e[44] = 0x2c;
        e[48..52].copy_from_slice(&0xc000_0001u32.to_le_bytes());
        assert_eq!(result_status(&e), Some((0x2c, 0xc000_0001)));
        assert_eq!(scan_done(&e), None);
        e[36] = EID_SCAN_DONE;
        e[44] = 0x81;
        assert_eq!(scan_done(&e), Some(0x81));
    }

    #[test]
    fn only_well_formed_basic_tlv_completes_hardware_scan() {
        let mut e = [0u8; EVT_HDR + 16];
        e[..4].copy_from_slice(&(PKT_TYPE_RX_EVENT << RXD0_PKT_TYPE_SHIFT).to_le_bytes());
        e[36] = EID_SCAN_DONE;
        e[38] = 1 << 2;
        e[44] = 0x81;
        e[48..].copy_from_slice(&[2, 0, 4, 0, 3, 0, 4, 0, 0, 0, 4, 0]);
        assert!(!hw_scan_done(&e[..56]));
        assert!(hw_scan_done(&e));
        assert!(!hw_scan_done(&e[..59]));
        e[58] = 0;
        assert!(!hw_scan_done(&e));
        e[58] = 5;
        assert!(!hw_scan_done(&e));
        e[58] = 4;
        e[..4].copy_from_slice(&((PKT_TYPE_RX_EVENT << RXD0_PKT_TYPE_SHIFT) | (1 << RXD0_PKT_FLAG_SHIFT)).to_le_bytes());
        assert!(!hw_scan_done(&e));
        e[..4].copy_from_slice(&(PKT_TYPE_RX_EVENT << RXD0_PKT_TYPE_SHIFT).to_le_bytes());
        e[36] = EID_RESULT;
        assert!(!hw_scan_done(&e));
    }

    #[test]
    fn an_untagged_completion_cannot_make_a_later_scan_fresh() {
        let mut fence = CompletionFence::default();
        assert!(fence.begin(false));
        fence.missed();
        assert!(!fence.begin(false));
        assert!(!fence.begin(true));
    }

    #[test]
    fn draining_the_only_outstanding_completion_before_submission_recovers_freshness() {
        let mut fence = CompletionFence::default();
        assert!(fence.begin(false));
        fence.missed();
        assert!(fence.begin(true));
        assert!(fence.begin(false));
        assert_eq!(cancel_request(0, 0x81), [1, 0, 0, 0, 2, 0, 8, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn bar_is_shorter_than_a_data_header() {
        let mut b = [0; 52];
        b[..4].copy_from_slice(&((2u32 << 27) | 0x34).to_le_bytes());
        b[32] = 0x84;
        assert_eq!(frame(&b).unwrap().body.len(), 20);
        assert!(frame(&b[..51]).is_none());
        b[32] = 0x88;
        assert!(frame(&b).is_none());
    }

    #[test]
    fn ampdu_indication_requires_timestamp_group() {
        let mut b = [0; 74];
        b[..4].copy_from_slice(&((2u32 << 27) | 0x4a).to_le_bytes());
        b[48] = 0x88;
        assert!(!frame(&b).unwrap().ampdu);
        b[4..8].copy_from_slice(&RXD1_GROUP_2.to_le_bytes());
        assert!(frame(&b).unwrap().ampdu);
        b[11] = 0x40;
        assert!(!frame(&b).unwrap().ampdu);
    }

    /// After the pairwise key is in, the hardware tags the AP's unprotected
    /// action frames (ADDBA) with the link's cipher and a cipher mismatch.
    /// They must come through undecrypted, not vanish; an ICV failure must not.
    #[test]
    fn a_cipher_mismatch_is_cleartext_and_an_icv_error_is_dropped() {
        let mut b = [0; 32 + 16 + 33];
        b[..4].copy_from_slice(&((2u32 << 27) | (32 + 16 + 33)).to_le_bytes());
        b[8..12].copy_from_slice(&(8u32 << RXD2_SEC_MODE_SHIFT).to_le_bytes()); // CCMP
        b[48] = 0xd0;
        b[72] = 3; // Block Ack category
        let d1 = |bits: u32| (RXD1_GROUP_1 | bits).to_le_bytes();
        b[4..8].copy_from_slice(&d1(0));
        assert!(frame(&b).unwrap().decrypted.is_some(), "a decrypted frame keeps its PN");
        for flag in [RXD1_CM, RXD1_CLM] {
            b[4..8].copy_from_slice(&d1(flag));
            let f = frame(&b).expect("a cipher-mismatch frame is delivered");
            assert!(f.decrypted.is_none());
            assert_eq!(f.body[0], 0xd0);
        }
        b[4..8].copy_from_slice(&d1(RXD1_ICV_ERR));
        assert!(frame(&b).is_none());
        // DW1 bit 27 is the band index, not an FCS error; DW3 bit 24 is.
        b[4..8].copy_from_slice(&d1(1 << 27));
        assert!(frame(&b).is_some());
        b[12..16].copy_from_slice(&RXD3_FCS_ERR.to_le_bytes());
        assert!(frame(&b).is_none());
    }

    /// A probe response from the W0 join run, as the event ring delivered
    /// it: RXD type 7 flag 1, groups 1-3, header padding 4 (two words). The
    /// neighbour's addresses and name are replaced; the layout is Linux's.
    #[test]
    fn scan_frame_is_found() {
        let words: [u32; 22] = [
            0, 0x8007_0fff, 0x6000_8c0f, 0x0041_0102, 0x81f0_0004, 0x0000_5000, 0, 0xc004_0000, // RXD
            0, 0, 0, 0, // group 1
            0x0036_afce, 0x5a64_74fd, 0, 0, // group 2
            0, 0xffff_544a, 0x0000_0040, 0xffff_564c, // group 3 (P-RXV)
            0, 0, // header padding
        ];
        let mut b: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        b.extend_from_slice(&hex("50003a01 021122334455 020000000001 020000000001 70e7"));
        // timestamp, interval 100, capability, SSID "x", DS 1
        b.extend_from_slice(&hex("0000000000000000 6400 1111 000178 030101"));
        let len = b.len() as u32;
        b[0..4].copy_from_slice(&(len | (7 << 27) | (1 << 16)).to_le_bytes());
        let f = frame(&b).unwrap();
        assert_eq!(f.channel, 1);
        assert_eq!(f.rcpi, 0x4c);
        assert_eq!(&f.body[..4], &[0x50, 0x00, 0x3a, 0x01]);
        assert_eq!(f.body.len(), 24 + 12 + 3 + 3);
        // An MCU event (flag 0) is not a frame.
        b[0..4].copy_from_slice(&(len | (7 << 27)).to_le_bytes());
        assert_eq!(frame(&b), None);
    }
}
