//! Stage W3/W4: the UNI records a station join sends — `BSS_INFO_UPDATE`,
//! `STA_REC_UPDATE`, `ROC` and the key — as mt76 builds them for a station
//! interface `idx` 0, and the join's order.
//!
//! Before auth use the legacy records. After association use the confirmed
//! HT20 subset for both connected and keyed records, following mt7925/mcu.c
//! and the two distinct PHY encodings in mt76_connac_mcu.{c,h}.
//!
//! | step | records |
//! |---|---|
//! | before authentication | [`bss_info`] `Phase::Prepare`, [`sta_rec`] `StaState::None` |
//! | each management exchange | [`roc_acquire`], answered by event [`EID_ROC`]; then [`roc_abort`] |
//! | associated | [`bss_info`] `Phase::Connected`, [`sta_rec`] `StaState::Assoc` with the AID, [`bmc_hdr_trans`], [`bcnft`] |
//! | 4-way handshake done | [`bss_info`] `Phase::Keyed`, [`key`] pairwise then group |

use crate::mcu::tlv;
use akuma_ieee80211::ba::Agreement;
use akuma_ieee80211::beacon::Ht20;

/// `MCU_UNI_EVENT_ROC`: the channel is ours (`UNI_EVENT_ROC_GRANT`).
pub const EID_ROC: u8 = 0x27;

/// The interface's own WTBL entry (its broadcast/multicast "station"):
/// `MT792x_WTBL_RESERVED - idx`.
pub const BMC_WCID: u16 = crate::scan::vif_wcid(0);
/// The access point's WTBL entry: the first free one, as `mt76_wcid_alloc`
/// hands it out on a fresh card.
pub const AP_WCID: u16 = 1;

/// The band a channel is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Band {
    G2,
    G5,
}

impl Band {
    #[must_use]
    pub const fn of(channel: u8) -> Self {
        if channel <= 14 { Self::G2 } else { Self::G5 }
    }
    /// The scan/ROC/RLM numbering: 1 = 2.4 GHz, 2 = 5 GHz.
    #[must_use]
    pub const fn num(self) -> u8 {
        match self {
            Self::G2 => 1,
            Self::G5 => 2,
        }
    }
    /// `mt76_connac_get_phy_mode` for a legacy station: B|G or A.
    const fn phymode(self) -> u8 {
        match self {
            Self::G2 => 0x06,
            Self::G5 => 0x01,
        }
    }
    /// `PHY_TYPE_ERP_INDEX` / `PHY_TYPE_OFDM_INDEX`.
    const fn nonht_basic_phy(self) -> u16 {
        match self {
            Self::G2 => 1,
            Self::G5 => 3,
        }
    }
    /// `mt76_connac_get_phy_mode_v2`: `PHY_TYPE_BIT_HR_DSSS | _ERP` or `_OFDM`.
    const fn phy_type(self) -> u8 {
        match self {
            Self::G2 => 0x03,
            Self::G5 => 0x08,
        }
    }
    /// `HR_DSSS_ERP_BASIC_RATE` / `OFDM_BASIC_RATE`.
    const fn bmc_basic_rate(self) -> u16 {
        match self {
            Self::G2 => 0x000f,
            Self::G5 => (1 << 6) | (1 << 8) | (1 << 10),
        }
    }
    /// `basic_rates_idx`: `MT792x_BASIC_RATES_TBL` (+ 4 off 2.4 GHz).
    #[must_use]
    pub const fn basic_rates_idx(self) -> u8 {
        match self {
            Self::G2 => 11,
            Self::G5 => 15,
        }
    }
    /// The access point's legacy rates as `RA_LEGACY_CCK | RA_LEGACY_OFDM`,
    /// all of them (a legacy station's `supp_rates`).
    const fn ra_legacy(self) -> u16 {
        match self {
            Self::G2 => 0x3fcf,
            Self::G5 => 0x3fc0,
        }
    }
}

/// The access point, as the join knows it from its beacon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ap {
    pub bssid: [u8; 6],
    pub channel: u8,
    pub beacon_interval: u16,
    /// `link_conf->basic_rates`: bit `i` = the band's `i`th legacy rate
    /// (2.4 GHz: 1, 2, 5.5, 11, 6, ... 54; 5 GHz: 6, 9, ... 54).
    pub basic_rates: u16,
    pub ht: Option<Ht20>,
}

impl Ap {
    #[must_use]
    pub const fn band(&self) -> Band {
        Band::of(self.channel)
    }
}

/// Which `mt7925_mcu_add_bss_info` this is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Before authentication (`enable` 0, no cipher).
    Prepare,
    /// Associated (`enable` 1: RLM added), no cipher yet.
    Connected { dtim: u8 },
    /// The pairwise key is set: the SEC TLV says WPA2-PSK/CCMP.
    Keyed { dtim: u8 },
}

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

/// `mt7925_mcu_add_bss_info` for the station on own-MAC 0: BASIC, SEC,
/// RATE, QOS, MLD, IFS_TIME, and when associated RLM (20 MHz). `mac` is the
/// station's address.
pub fn bss_info(out: &mut [u8], ap: &Ap, mac: &[u8; 6], phase: Phase) -> Option<usize> {
    let rlm = !matches!(phase, Phase::Prepare);
    let len = 4 + 32 + 8 + 16 + 8 + 20 + 20 + if rlm { 16 } else { 0 };
    let o = put(out, len)?;
    let band = ap.band();
    let (dtim, cipher) = match phase {
        Phase::Prepare => (0, false),
        Phase::Connected { dtim } => (dtim, false),
        Phase::Keyed { dtim } => (dtim, true),
    };
    o[0] = 0; // hdr.bss_idx
    le16(o, 2, if rlm { 7 } else { 6 }); // the TLV count `mt76_connac_mcu_add_tlv` keeps
    let mut at = 4;
    // UNI_BSS_INFO_BASIC
    tlv(&mut o[at..], 0, 32);
    o[at + 4] = 1; // active
    o[at + 5] = 0; // omac_idx
    o[at + 6] = 0; // hw_bss_idx
    o[at + 7] = if rlm { 0 } else { 0xff }; // band_idx: assigned once on the channel
    le32(o, at + 8, 0x0001_0001); // conn_type = CONNECTION_INFRA_STA
    o[at + 12] = u8::from(!rlm); // conn_state = !enable
    o[at + 13] = 0; // wmm_idx
    o[at + 14..at + 20].copy_from_slice(&ap.bssid);
    le16(o, at + 20, BMC_WCID); // bmc_tx_wlan_idx
    le16(o, at + 22, ap.beacon_interval);
    o[at + 24] = dtim;
    o[at + 25] = band.phymode();
    if rlm && ap.ht.is_some() {
        o[at + 25] |= if band == Band::G2 { 1 << 3 } else { 1 << 4 }; // GN / AN
    }
    le16(o, at + 26, AP_WCID); // sta_idx
    le16(o, at + 28, band.nonht_basic_phy());
    at += 32;
    // UNI_BSS_INFO_SEC
    tlv(&mut o[at..], 16, 8);
    if cipher {
        o[at + 4] = 7; // MODE_WPA2_PSK
        o[at + 5] = 6;
        o[at + 6] = 4; // CONNAC3_CIPHER_AES_CCMP
    } else {
        o[at + 4] = 0; // MODE_OPEN
        o[at + 5] = 1;
    }
    at += 8;
    // UNI_BSS_INFO_RATE
    tlv(&mut o[at..], 11, 16);
    le16(o, at + 6, band.bmc_basic_rate());
    o[at + 12] = u8::from(band == Band::G2); // short_preamble
    o[at + 13] = band.basic_rates_idx(); // bc_fixed_rate
    o[at + 14] = band.basic_rates_idx(); // mc_fixed_rate
    at += 16;
    // UNI_BSS_INFO_QBSS
    tlv(&mut o[at..], 15, 8);
    o[at + 4] = u8::from(rlm); // qos: WMM, once associated
    at += 8;
    // UNI_BSS_INFO_MLD
    tlv(&mut o[at..], 26, 20);
    o[at + 4] = 0xff; // group_mld_id
    o[at + 5] = 32; // own_mld_id = idx + 32
    o[at + 6..at + 12].copy_from_slice(mac);
    o[at + 12] = 0xff; // remap_idx
    o[at + 13] = 0xff; // link_id
    at += 20;
    // UNI_BSS_INFO_IFS_TIME
    tlv(&mut o[at..], 23, 20);
    o[at + 4] = 1; // slot_valid
    le16(o, at + 8, 20); // slot_time: the short slot follows in [`ifs`]
    at += 20;
    if rlm {
        // UNI_BSS_INFO_RLM, 20 MHz
        tlv(&mut o[at..], 2, 16);
        o[at + 4] = ap.channel; // control_channel
        o[at + 5] = ap.channel; // center_chan
        o[at + 7] = 0; // bw = CMD_CBW_20MHZ
        let streams = ap.ht.map_or(2, |ht| ht.nss);
        o[at + 8] = streams; // tx_streams
        o[at + 9] = streams; // rx_streams
        o[at + 12] = band.num();
    }
    Some(len)
}

/// `UNI_BSS_INFO_IFS_TIME` on its own, as `bss_info_changed` sends it once
/// associated: the short slot (9 us) off 2.4 GHz.
pub fn ifs(out: &mut [u8], band: Band) -> Option<usize> {
    let o = put(out, 24)?;
    le16(o, 2, 1);
    tlv(&mut o[4..], 23, 20);
    o[8] = 1; // slot_valid
    le16(o, 12, if band == Band::G5 { 9 } else { 20 });
    Some(24)
}

/// Toggle `MT_WF_RFCR_DROP_OTHER_BEACON` on the card's only PHY (band index 0).
/// The BCNFT BSS record itself is programmed during association.
#[must_use]
pub fn beacon_rx_filter(enable: bool) -> [u8; 72] {
    let mut body = [0; 72];
    tlv(&mut body[4..], 0x0c, 68); // UNI_BAND_CONFIG_SET_MAC80211_RX_FILTER
    body[8] = 1; // bitmap update
    body[16..20].copy_from_slice(&(1u32 << 11).to_le_bytes());
    body[20] = if enable { 1 } else { 2 }; // FIF_BIT_SET / FIF_BIT_CLR
    body
}

/// `UNI_BSS_INFO_BCNFT`: beacon filtering on (`mt7925_mcu_uni_bss_bcnft`).
pub fn bcnft(out: &mut [u8], ap: &Ap, dtim: u8) -> Option<usize> {
    let o = put(out, 16)?;
    le16(o, 2, 1);
    tlv(&mut o[4..], 22, 12);
    le16(o, 8, ap.beacon_interval); // bcn_interval
    o[10] = dtim; // dtim_period
    Some(16)
}

/// Where the station record is in the join (`enum mt76_sta_info_state`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StaState {
    /// Before authentication.
    None,
    /// Associated, with this AID.
    Assoc { aid: u16 },
}

fn sta_hdr(o: &mut [u8], wcid: u16, ntlv: u16, muar: u8) {
    o[0] = 0; // bss_idx
    o[1] = wcid as u8; // wlan_idx_lo
    le16(o, 2, ntlv);
    o[4] = 1; // is_tlv_append
    o[5] = muar; // muar_idx
    o[6] = (wcid >> 8) as u8; // wlan_idx_hi
}

/// `mt7925_mcu_sta_update` for the access point (WTBL [`AP_WCID`]), following
/// mt7925/mcu.c: BASIC, PHY, optional HT, RA, STATE, HDR_TRANS (receive header translation
/// **off**, so frames arrive as 802.11).
pub fn sta_rec(out: &mut [u8], ap: &Ap, state: StaState) -> Option<usize> {
    let ht = if state == StaState::None { None } else { ap.ht };
    let len = 8 + 20 + 12 + 16 + 16 + 8 + if ht.is_some() { 8 } else { 0 };
    let o = put(out, len)?;
    let band = ap.band();
    sta_hdr(o, AP_WCID, 5 + u16::from(ht.is_some()), 0);
    let mut at = 8;
    // STA_REC_BASIC
    tlv(&mut o[at..], 0, 20);
    le32(o, at + 4, 0x0001_0002); // conn_type = CONNECTION_INFRA_AP
    o[at + 8] = 1; // conn_state = CONN_STATE_CONNECT
    let (qos, aid, extra) = match state {
        StaState::None => (0, 0, 3), // EXTRA_INFO_VER | EXTRA_INFO_NEW
        StaState::Assoc { aid } => (1, aid, 1),
    };
    o[at + 9] = qos;
    le16(o, at + 10, aid);
    o[at + 12..at + 18].copy_from_slice(&ap.bssid);
    le16(o, at + 18, extra);
    at += 20;
    // STA_REC_PHY
    tlv(&mut o[at..], 0x15, 12);
    le16(o, at + 4, ap.basic_rates);
    o[at + 6] = band.phy_type();
    if let Some(ht) = ht {
        o[at + 6] |= 1 << 4; // PHY_TYPE_BIT_HT
        o[at + 7] = ht.ampdu;
        o[at + 10] = ht.ampdu & 3; // max_ampdu_len exponent
        at += 12;
        tlv(&mut o[at..], 9, 8); // STA_REC_HT
        le16(o, at + 4, ht.peer_cap);
        at += 8;
    } else {
        at += 12;
    }
    // STA_REC_RA
    tlv(&mut o[at..], 0x01, 16);
    le16(o, at + 4, band.ra_legacy());
    if let Some(ht) = ht {
        le16(o, at + 6, ht.tx_mcs); // low 16 of the 10-byte rx_mcs_bitmask
    }
    at += 16;
    // STA_REC_STATE
    tlv(&mut o[at..], 0x07, 16);
    o[at + 4] = match state {
        StaState::None => 0,
        StaState::Assoc { .. } => 2,
    };
    at += 16;
    // STA_REC_HDR_TRANS
    tlv(&mut o[at..], 0x2b, 8);
    o[at + 4] = 0; // from_ds
    o[at + 5] = 1; // to_ds
    o[at + 6] = 1; // dis_rx_hdr_tran
    Some(len)
}

/// mt7925/mcu.c mt7925_mcu_sta_ba, sta_rec_ba_uni in mt7925/mcu.h.
/// One AP STA_REC_UPDATE per direction and TID. No A-MSDU or RRO offload.
#[must_use]
pub fn sta_ba(a: Agreement, tx: bool, enable: bool) -> Option<[u8; 24]> {
    if a.tid >= 8 || a.ssn >= 4096 || !(1..=akuma_ieee80211::ba::WINDOW).contains(&a.size) {
        return None;
    }
    let mut o = [0; 24];
    sta_hdr(&mut o, AP_WCID, 1, 0);
    tlv(&mut o[8..], 6, 16); // STA_REC_BA, mt76_connac_mcu.h
    o[12] = a.tid;
    o[13] = if tx { 1 } else { 2 }; // ORIGINATOR / RECIPIENT
    o[15] = u8::from(enable) << a.tid;
    le16(&mut o, 16, a.ssn);
    le16(&mut o, 18, a.size);
    Some(o)
}

/// The interface's own entry's HDR_TRANS, as Linux sends it once associated
/// (WTBL [`BMC_WCID`], MUAR 0x0e).
pub fn bmc_hdr_trans(out: &mut [u8]) -> Option<usize> {
    let o = put(out, 16)?;
    sta_hdr(o, BMC_WCID, 1, 0x0e);
    tlv(&mut o[8..], 0x2b, 8);
    o[13] = 1; // to_ds
    o[14] = 1; // dis_rx_hdr_tran
    Some(16)
}

/// `mt7925_mcu_set_roc`: the channel for `ms` for one join step (`tokenid`
/// counts the requests; `MT7925_ROC_REQ_JOIN`).
pub fn roc_acquire(out: &mut [u8], channel: u8, token: u8, ms: u32) -> Option<usize> {
    let o = put(out, 28)?;
    tlv(&mut o[4..], 0, 24); // UNI_ROC_ACQUIRE
    o[8] = 0; // bss_idx
    o[9] = token;
    o[10] = channel; // control_channel
    o[11] = 0; // sco
    o[12] = Band::of(channel).num();
    o[13] = 0; // bw = CMD_CBW_20MHZ
    o[14] = channel; // center_chan
    o[16] = 0; // bw_from_ap
    o[17] = channel; // center_chan_from_ap
    o[19] = 0; // reqtype = MT7925_ROC_REQ_JOIN
    le32(o, 20, ms); // maxinterval
    o[24] = 0xff; // dbdcband: auto
    Some(28)
}

/// `mt7925_mcu_abort_roc` for `token`.
pub fn roc_abort(out: &mut [u8], token: u8) -> Option<usize> {
    let o = put(out, 16)?;
    tlv(&mut o[4..], 1, 12); // UNI_ROC_ABORT
    o[8] = 0; // bss_idx
    o[9] = token;
    o[10] = 0xff; // dbdcband
    Some(16)
}

/// The two keys a WPA2 station installs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// The pairwise TK, for the access point's entry; key id 0, the TX key.
    Pairwise,
    /// The group key, for the interface's own entry, with its key id.
    Group { keyid: u8 },
}

/// `mt7925_mcu_add_key` (`STA_REC_KEY_V3`, CCMP-128) for `which`, `tk` the
/// 16-byte temporal key.
pub fn key(out: &mut [u8], bssid: &[u8; 6], which: Key, tk: &[u8; 16]) -> Option<usize> {
    let len = 8 + 72;
    let o = put(out, len)?;
    // The interface's own entry has no peer behind it: MUAR 0x0e, as
    // `__mt76_connac_mcu_alloc_sta_req` gives every such entry.
    let (wcid, keyid, sta, muar) = match which {
        Key::Pairwise => (AP_WCID, 0, true, 0),
        Key::Group { keyid } => (BMC_WCID, keyid, false, 0x0e),
    };
    sta_hdr(o, wcid, 1, muar);
    let at = 8;
    tlv(&mut o[at..], 0x27, 72);
    o[at + 4] = 1; // add
    o[at + 5] = u8::from(sta); // tx_key
    o[at + 6] = u8::from(sta); // key_type: pairwise
    o[at + 7] = 0; // is_authenticator
    o[at + 8..at + 14].copy_from_slice(bssid); // peer_addr
    o[at + 14] = 0; // bss_idx
    o[at + 15] = 4; // cipher_id = CONNAC3_CIPHER_AES_CCMP
    o[at + 16] = keyid;
    o[at + 17] = 16; // key_len
    o[at + 18] = wcid as u8; // wlan_idx
    o[at + 19] = 1; // mgmt_prot
    o[at + 20..at + 36].copy_from_slice(tk);
    Some(len)
}

/// `basic_rates` for [`Ap`] from a beacon's Supported Rates elements: the
/// rates with the basic bit (0x80), in the band's rate order.
#[must_use]
pub fn basic_rates(band: Band, rates: &[u8]) -> u16 {
    // 500 kb/s units, in `mt76_rates` order (CCK then OFDM).
    const ALL: [u8; 12] = [2, 4, 11, 22, 12, 18, 24, 36, 48, 72, 96, 108];
    let table = match band {
        Band::G2 => &ALL[..],
        Band::G5 => &ALL[4..],
    };
    let mut m = 0;
    for r in rates.iter().filter(|r| *r & 0x80 != 0) {
        if let Some(i) = table.iter().position(|t| *t == r & 0x7f) {
            m |= 1 << i;
        }
    }
    m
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

    const BSS: [u8; 6] = [0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0xee];
    const STA: [u8; 6] = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
    #[test]
    fn beacon_filter_sets_and_clears_only_the_other_beacon_bit() {
        let enabled = beacon_rx_filter(true);
        let mut expected = [0; 72];
        expected[..21].copy_from_slice(&[
            0, 0, 0, 0, 0x0c, 0, 68, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 0, 1,
        ]);
        assert_eq!(enabled, expected);
        expected[20] = 2;
        assert_eq!(beacon_rx_filter(false), expected);
    }

    const AP60: Ap = Ap { bssid: BSS, channel: 60, beacon_interval: 100, basic_rates: 0x15, ht: None };

    #[test]
    fn ba_records_are_per_direction_and_tid() {
        let a = Agreement { tid: 7, ssn: 0xabc, size: 32, timeout: 99 };
        let rx = sta_ba(a, false, true).unwrap();
        assert_eq!(&rx[..12], &[0, 1, 1, 0, 1, 0, 0, 0, 6, 0, 16, 0]);
        assert_eq!(&rx[12..], &[7, 2, 0, 128, 0xbc, 10, 32, 0, 0, 0, 0, 0]);
        assert_eq!(&sta_ba(a, true, false).unwrap()[12..16], &[7, 1, 0, 0]);
        assert_eq!(&sta_ba(Agreement { tid: 0, ..a }, true, true).unwrap()[12..16], &[0, 1, 0, 1]);
        assert!(sta_ba(Agreement { tid: 8, ..a }, true, true).is_none());
        assert!(sta_ba(Agreement { size: 65, ..a }, false, true).is_none());
    }

    #[test]
    fn ht_only_after_auth_on_both_bands() {
        let ht = Ht20 { nss: 1, peer_cap: 0x2c, ampdu: 0x12, tx_mcs: 0x7f };
        let mut b = [0xaa; 128];
        for (channel, mode, phy) in [(6, 0x0e, 0x13), (60, 0x11, 0x18)] {
            let ap = Ap { channel, ht: Some(ht), ..AP60 };
            bss_info(&mut b, &ap, &STA, Phase::Prepare).unwrap();
            assert_eq!(b[29], ap.band().phymode());
            for phase in [Phase::Connected { dtim: 2 }, Phase::Keyed { dtim: 2 }] {
                bss_info(&mut b, &ap, &STA, phase).unwrap();
                assert_eq!(b[29], mode);
                assert_eq!(&b[112..118], &[channel, channel, 0, 0, 1, 1]);
            }
            assert_eq!(sta_rec(&mut b, &ap, StaState::None), Some(80));
            assert_eq!(b[34], ap.band().phy_type());
            assert_eq!(sta_rec(&mut b, &ap, StaState::Assoc { aid: 8 }), Some(88));
            assert_eq!(b[2], 6);
            assert_eq!(&b[34..40], &[phy, 0x12, 0, 0, 2, 0]);
            assert_eq!(&b[40..52], &[9, 0, 8, 0, 0x2c, 0, 0, 0, 1, 0, 16, 0]);
            assert_eq!(&b[54..64], &[0x7f, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            assert_eq!(b[68], 2);
            assert_eq!(b[86], 1);
        }
    }

    /// Linux's pre-authentication BSS_INFO, addresses replaced.
    #[test]
    fn bss_prepare_matches_linux() {
        let mut b = [0u8; 160];
        let n = bss_info(&mut b, &AP60, &STA, Phase::Prepare).unwrap();
        let want = hex(
            "00000600 \
             00002000 010000ff 01000100 0100 02aabbccddee 1300 6400 00 01 0100 0300 0000 \
             10000800 00010000 \
             0b001000 00004005 00000000 000f0f00 \
             0f000800 00000000 \
             1a001400 ff20 021122334455 ffff 000000000000 \
             17001400 01000000 14000000 00000000 00000000",
        );
        assert_eq!(&b[..n], &want[..]);
    }

    /// Linux's connected BSS_INFO has HE and color TLVs and an 80 MHz RLM; a
    /// legacy station's differs from it there and in the phy mode only.
    #[test]
    fn bss_connected_layout() {
        let mut b = [0u8; 160];
        let n = bss_info(&mut b, &AP60, &STA, Phase::Keyed { dtim: 1 }).unwrap();
        assert_eq!(n, 124);
        assert_eq!(&b[4..12], &hex("00002000 01000000")[..]);
        assert_eq!(b[4 + 12], 0, "conn_state = !enable");
        assert_eq!(&b[36..44], &hex("10000800 07060400")[..]);
        assert_eq!(&b[108..124], &hex("02001000 3c3c0000 02020000 02000000")[..]);
    }

    #[test]
    fn sta_rec_matches_linux_before_auth() {
        let mut b = [0u8; 96];
        let n = sta_rec(&mut b, &AP60, StaState::None).unwrap();
        let want = hex(
            "00010500 01000000 \
             00001400 02000100 01000000 02aabbccddee 0300 \
             15000c00 1500 08 00 00000000 \
             01001000 c03f 00000000000000000000 \
             07001000 00000000 00000000 00000000 \
             2b000800 00010100",
        );
        assert_eq!(&b[..n], &want[..]);
    }

    #[test]
    fn roc_matches_linux_shape() {
        let mut b = [0u8; 28];
        roc_acquire(&mut b, 60, 1, 1000).unwrap();
        // Linux asked for the AP's 80 MHz channel width too; this is 20 MHz.
        assert_eq!(&b[..], &hex("00000000 00001800 00013c00 02003c00 003c0000 e8030000 ff000000")[..]);
        let mut a = [0u8; 16];
        roc_abort(&mut a, 1).unwrap();
        assert_eq!(&a[..], &hex("00000000 01000c00 0001ff00 00000000")[..]);
    }

    #[test]
    fn bmc_and_bcnft_match_linux() {
        let mut b = [0u8; 16];
        bmc_hdr_trans(&mut b).unwrap();
        assert_eq!(&b[..], &hex("00130100 010e0000 2b000800 00010100")[..]);
        bcnft(&mut b, &AP60, 1).unwrap();
        assert_eq!(&b[..], &hex("00000100 16000c00 64000100 00000000")[..]);
    }

    #[test]
    fn ifs_matches_linux() {
        let mut b = [0u8; 24];
        ifs(&mut b, Band::G5).unwrap();
        assert_eq!(&b[..], &hex("00000100 17001400 01000000 09000000 00000000 00000000")[..]);
    }

    #[test]
    fn key_layout() {
        let mut b = [0u8; 80];
        let tk = [0x5a; 16];
        key(&mut b, &BSS, Key::Group { keyid: 2 }, &tk).unwrap();
        assert_eq!(&b[..8], &hex("00130100 010e0000")[..]);
        assert_eq!(&b[8..28], &hex("27004800 01000000 02aabbccddee 00 04 02 10 13 01")[..]);
        assert_eq!(&b[28..44], &tk);
        key(&mut b, &BSS, Key::Pairwise, &tk).unwrap();
        assert_eq!(&b[..8], &hex("00010100 01000000")[..]);
        assert_eq!(&b[12..16], &hex("01010100")[..]);
    }

    #[test]
    fn basic_rate_bits() {
        // 5 GHz: 6(B) 9 12(B) 18 24(B) 36 48 54
        assert_eq!(basic_rates(Band::G5, &[0x8c, 0x12, 0x98, 0x24, 0xb0, 0x48, 0x60, 0x6c]), 0x15);
        // 2.4 GHz: 1(B) 2(B) 5.5(B) 11(B) 6 ...
        assert_eq!(basic_rates(Band::G2, &[0x82, 0x84, 0x8b, 0x96, 0x0c]), 0x0f);
    }
}
