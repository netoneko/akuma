//! The frames a station sends and answers while joining and afterwards:
//! open-system authentication, association, and data frames with LLC/SNAP
//! (and room for a CCMP header the card fills in).

use crate::Addr;
use crate::beacon::Ht20;
use crate::frame::{FC_PROTECTED, FC_TO_DS, Fc, HDR_LEN, Hdr, TYPE_DATA, TYPE_MGMT, mgmt};

/// The RSN element this station sends.
///
/// Version 1, group CCMP, pairwise CCMP, AKM PSK, capabilities 0 (no PMF: the network this was built for offers
/// PMF but does not require it, and without it no management frame needs a
/// key). Message 2 of the 4-way handshake must repeat these exact bytes.
pub const RSN_IE: [u8; 22] = [
    48, 20, 1, 0, 0x00, 0x0f, 0xac, 4, 1, 0, 0x00, 0x0f, 0xac, 4, 1, 0, 0x00, 0x0f, 0xac, 2, 0, 0,
];

/// Every element of the association request after the SSID.
///
/// What Linux's rtw89 + mac80211 sent from this very card (RTL8852CE) when it joined a
/// 2.4 GHz WPA2 network, recorded on ryzen 2026-10-06 (`w0-trace.sh JOIN=1`),
/// with the RSN capabilities cleared as [`RSN_IE`] says. In order: supported
/// rates (1, 2, 5.5, 11, 6, 9, 12, 18), extended rates (24, 36, 48, 54),
/// power capability, RSN, HT capabilities, extended capabilities, RM enabled
/// capabilities, supported operating classes, WMM information. These are the
/// chip's capabilities, not anything about a network.
#[rustfmt::skip]
pub const ASSOC_TAIL_2G: [u8; 122] = [
    0x01, 0x08, 0x02, 0x04, 0x0b, 0x16, 0x0c, 0x12, 0x18, 0x24,
    0x32, 0x04, 0x30, 0x48, 0x60, 0x6c,
    0x21, 0x02, 0x00, 0x14,
    0x30, 0x14, 0x01, 0x00, 0x00, 0x0f, 0xac, 0x04, 0x01, 0x00, 0x00, 0x0f, 0xac, 0x04, 0x01, 0x00, 0x00, 0x0f, 0xac, 0x02, 0x00, 0x00,
    0x2d, 0x1a, 0xef, 0x19, 0x03, 0xff, 0xff, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2c, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x7f, 0x0b, 0x04, 0x00, 0x4a, 0x02, 0x01, 0x40, 0x40, 0x40, 0x00, 0x01, 0x20,
    0x46, 0x05, 0x70, 0x00, 0x00, 0x00, 0x00,
    0x3b, 0x15, 0x51, 0x51, 0x52, 0x53, 0x54, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x7b, 0x7c, 0x7d, 0x7e, 0x7f, 0x80, 0x81, 0x82,
    0xdd, 0x07, 0x00, 0x50, 0xf2, 0x02, 0x00, 0x01, 0x00,
];

/// The elements after the SSID for a **legacy** 5 GHz station.
///
/// No HT, VHT or HE: the eight OFDM rates, power capability, [`RSN_IE`], WMM
/// information. Also the base of the MT7925 HT20 request. The rates and power capability are the
/// ones Linux's mt7925 sent from that card.
#[rustfmt::skip]
pub const ASSOC_TAIL_5G_LEGACY: [u8; 45] = [
    0x01, 0x08, 0x0c, 0x12, 0x18, 0x24, 0x30, 0x48, 0x60, 0x6c,
    0x21, 0x02, 0x00, 0x14,
    0x30, 0x14, 0x01, 0x00, 0x00, 0x0f, 0xac, 0x04, 0x01, 0x00, 0x00, 0x0f, 0xac, 0x04, 0x01, 0x00, 0x00, 0x0f, 0xac, 0x02, 0x00, 0x00,
    0xdd, 0x07, 0x00, 0x50, 0xf2, 0x02, 0x00, 0x01, 0x00,
];

/// [`ASSOC_TAIL_5G_LEGACY`]'s 2.4 GHz counterpart (802.11b/g): the rates and
/// extended rates of [`ASSOC_TAIL_2G`], power capability, RSN, WMM.
#[rustfmt::skip]
pub const ASSOC_TAIL_2G_LEGACY: [u8; 51] = [
    0x01, 0x08, 0x02, 0x04, 0x0b, 0x16, 0x0c, 0x12, 0x18, 0x24,
    0x32, 0x04, 0x30, 0x48, 0x60, 0x6c,
    0x21, 0x02, 0x00, 0x14,
    0x30, 0x14, 0x01, 0x00, 0x00, 0x0f, 0xac, 0x04, 0x01, 0x00, 0x00, 0x0f, 0xac, 0x04, 0x01, 0x00, 0x00, 0x0f, 0xac, 0x02, 0x00, 0x00,
    0xdd, 0x07, 0x00, 0x50, 0xf2, 0x02, 0x00, 0x01, 0x00,
];

/// The capability field Linux sent with [`ASSOC_TAIL_2G`]: ESS, privacy,
/// short preamble, short slot time, radio measurement.
pub const ASSOC_CAPABILITY: u16 = 0x1431;
/// Beacon intervals between wake-ups Linux announced.
pub const LISTEN_INTERVAL: u16 = 5;

fn mgmt_hdr(out: &mut [u8], subtype: u8, bssid: &Addr, sta: &Addr) {
    Hdr { fc: Fc::new(TYPE_MGMT, subtype), duration: 0, addr1: *bssid, addr2: *sta, addr3: *bssid, seq_ctrl: 0 }
        .write(out);
}

/// Open-system authentication, transaction 1. `None` if `out` is too small.
pub fn auth_request(out: &mut [u8], bssid: &Addr, sta: &Addr) -> Option<usize> {
    let f = out.get_mut(..HDR_LEN + 6)?;
    mgmt_hdr(f, mgmt::AUTH, bssid, sta);
    f[HDR_LEN..].copy_from_slice(&[0, 0, 1, 0, 0, 0]);
    Some(f.len())
}

/// Reason 3: the station is leaving (deauthenticating) the network.
pub const REASON_LEAVING: u16 = 3;

/// A deauthentication from `sta` to the access point, with `reason` (normally [`REASON_LEAVING`]).
///
/// Sent before a station rejoins or lets go, so the access point drops the old
/// association instead of holding it until it times the station out. `None` if
/// `out` is too small.
pub fn deauth(out: &mut [u8], bssid: &Addr, sta: &Addr, reason: u16) -> Option<usize> {
    let f = out.get_mut(..HDR_LEN + 2)?;
    mgmt_hdr(f, mgmt::DEAUTH, bssid, sta);
    f[HDR_LEN..].copy_from_slice(&reason.to_le_bytes());
    Some(f.len())
}

/// An association request: capability, listen interval, the SSID, then
/// `tail` (normally [`ASSOC_TAIL_2G`]).
pub fn assoc_request(out: &mut [u8], bssid: &Addr, sta: &Addr, ssid: &[u8], tail: &[u8]) -> Option<usize> {
    if ssid.len() > 32 {
        return None;
    }
    let len = HDR_LEN + 4 + 2 + ssid.len() + tail.len();
    let f = out.get_mut(..len)?;
    mgmt_hdr(f, mgmt::ASSOC_REQ, bssid, sta);
    f[24..26].copy_from_slice(&ASSOC_CAPABILITY.to_le_bytes());
    f[26..28].copy_from_slice(&LISTEN_INTERVAL.to_le_bytes());
    f[28] = 0;
    f[29] = ssid.len() as u8;
    f[30..30 + ssid.len()].copy_from_slice(ssid);
    f[30 + ssid.len()..].copy_from_slice(tail);
    Some(len)
}

/// WPA2/WMM association on either band. Insert HT Capabilities before the
/// vendor WMM element. Keep the RSN element identical to handshake message 2.
pub fn assoc_wmm(
    out: &mut [u8],
    bssid: &Addr,
    sta: &Addr,
    ssid: &[u8],
    five_ghz: bool,
    ht: Option<Ht20>,
) -> Option<usize> {
    let tail: &[u8] = if five_ghz { &ASSOC_TAIL_5G_LEGACY } else { &ASSOC_TAIL_2G_LEGACY };
    let n = assoc_request(out, bssid, sta, ssid, tail)?;
    let cap: u16 = if five_ghz { 0x0011 } else { 0x0431 };
    out[24..26].copy_from_slice(&cap.to_le_bytes());
    let Some(ht) = ht else { return Some(n) };
    let f = out.get_mut(..n + 28)?;
    let at = n - 9;
    f.copy_within(at..n, at + 28);
    let ie = &mut f[at..at + 28];
    ie.fill(0);
    ie[..2].copy_from_slice(&[crate::frame::eid::HT_CAP, 26]);
    ie[2..4].copy_from_slice(&Ht20::LOCAL_CAP.to_le_bytes());
    // mt76 mac80211.c advertises 64 KiB and one mask byte per stream.
    // Akuma uses 2 us spacing on both bands (one of the settings in
    // mt7925/init.c), TX set equal to RX.
    ie[4] = 3 | (4 << 2);
    ie[5..7].copy_from_slice(&ht.rx_mcs().to_le_bytes());
    ie[17] = 1;
    Some(f.len())
}

/// Reassociation adds the current AP address after the listen interval.
/// A fresh join after deauthentication uses [`assoc_wmm`] instead.
pub fn reassoc_wmm(
    out: &mut [u8],
    bssid: &Addr,
    sta: &Addr,
    current: &Addr,
    ssid: &[u8],
    five_ghz: bool,
    ht: Option<Ht20>,
) -> Option<usize> {
    let n = assoc_wmm(out, bssid, sta, ssid, five_ghz, ht)?;
    let f = out.get_mut(..n + 6)?;
    f[0] = mgmt::REASSOC_REQ << 4;
    f.copy_within(28..n, 34);
    f[28..34].copy_from_slice(current);
    Some(f.len())
}

/// What an authentication frame says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Auth {
    pub from: Addr,
    pub to: Addr,
    pub algorithm: u16,
    pub transaction: u16,
    pub status: u16,
}

impl Auth {
    #[must_use]
    pub fn parse(f: &[u8]) -> Option<Self> {
        let h = Hdr::parse(f)?;
        if h.fc.ty() != TYPE_MGMT || h.fc.subtype() != mgmt::AUTH || f.len() < HDR_LEN + 6 {
            return None;
        }
        let w = |at: usize| u16::from_le_bytes([f[at], f[at + 1]]);
        Some(Self { from: h.addr2, to: h.addr1, algorithm: w(24), transaction: w(26), status: w(28) })
    }
}

/// What an association response says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AssocResp {
    pub from: Addr,
    pub to: Addr,
    pub capability: u16,
    pub status: u16,
    /// The association id, bits 15:14 cleared.
    pub aid: u16,
}

impl AssocResp {
    #[must_use]
    pub fn parse(f: &[u8]) -> Option<Self> {
        let h = Hdr::parse(f)?;
        if h.fc.ty() != TYPE_MGMT
            || !matches!(h.fc.subtype(), mgmt::ASSOC_RESP | mgmt::REASSOC_RESP)
            || f.len() < HDR_LEN + 6
        {
            return None;
        }
        let w = |at: usize| u16::from_le_bytes([f[at], f[at + 1]]);
        Some(Self { from: h.addr2, to: h.addr1, capability: w(24), status: w(26), aid: w(28) & 0x3fff })
    }
}

/// A deauthentication or disassociation: who sent it and why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Goodbye {
    pub from: Addr,
    pub to: Addr,
    pub deauth: bool,
    pub reason: u16,
}

impl Goodbye {
    /// An AP may send a group-addressed leave to all its stations, for
    /// example when shutting down. Do not wait for beacon loss in that case.
    #[must_use]
    pub fn applies_to(&self, ap: &Addr, station: &Addr) -> bool {
        self.from == *ap && (self.to == *station || self.to == [0xff; 6])
    }

    #[must_use]
    pub fn parse(f: &[u8]) -> Option<Self> {
        let h = Hdr::parse(f)?;
        let deauth = match h.fc.subtype() {
            mgmt::DEAUTH => true,
            mgmt::DISASSOC => false,
            _ => return None,
        };
        if h.fc.ty() != TYPE_MGMT || f.len() < HDR_LEN + 2 {
            return None;
        }
        Some(Self { from: h.addr2, to: h.addr1, deauth, reason: u16::from_le_bytes([f[24], f[25]]) })
    }
}

/// LLC/SNAP before an Ethernet type (RFC 1042).
pub const SNAP: [u8; 6] = [0xaa, 0xaa, 0x03, 0x00, 0x00, 0x00];
pub const ETHERTYPE_EAPOL: u16 = 0x888e;
pub const ETHERTYPE_IPV4: u16 = 0x0800;
pub const ETHERTYPE_ARP: u16 = 0x0806;
/// Bytes of a QoS data header (the 24-byte header plus QoS control).
pub const QOS_HDR_LEN: usize = 26;
/// Bytes of a CCMP header.
pub const CCMP_HDR_LEN: usize = 8;
/// Bytes of a CCMP MIC.
pub const CCMP_MIC_LEN: usize = 8;

/// How a data frame is to be protected: `None` in the clear (EAPOL before
/// the keys), or CCMP with this packet number and key id. The card computes
/// the MIC and encrypts; the frame carries the CCMP header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ccmp {
    pub pn: u64,
    pub keyid: u8,
}

/// A to-DS QoS data frame from `sta` to `da` through the access point
/// `bssid`: header, CCMP header if protected, LLC/SNAP, `ethertype`,
/// `payload`. Returns the length (without the MIC, which the card appends).
#[allow(clippy::too_many_arguments)]
pub fn data_frame(
    out: &mut [u8],
    bssid: &Addr,
    sta: &Addr,
    da: &Addr,
    tid: u8,
    seq: u16,
    ccmp: Option<Ccmp>,
    ethertype: u16,
    payload: &[u8],
) -> Option<usize> {
    let sec = if ccmp.is_some() { CCMP_HDR_LEN } else { 0 };
    let len = QOS_HDR_LEN + sec + 8 + payload.len();
    let f = out.get_mut(..len)?;
    let mut fc = Fc::new(TYPE_DATA, 8).with(FC_TO_DS);
    if ccmp.is_some() {
        fc = fc.with(FC_PROTECTED);
    }
    Hdr { fc, duration: 0, addr1: *bssid, addr2: *sta, addr3: *da, seq_ctrl: (seq & 0xfff) << 4 }.write(f);
    f[24] = tid & 7;
    f[25] = 0;
    let mut at = QOS_HDR_LEN;
    if let Some(c) = ccmp {
        let pn = c.pn.to_le_bytes();
        f[at..at + 8].copy_from_slice(&[pn[0], pn[1], 0, 0x20 | ((c.keyid & 3) << 6), pn[2], pn[3], pn[4], pn[5]]);
        at += CCMP_HDR_LEN;
    }
    f[at..at + 6].copy_from_slice(&SNAP);
    f[at + 6..at + 8].copy_from_slice(&ethertype.to_be_bytes());
    f[at + 8..].copy_from_slice(payload);
    Some(len)
}

/// A received data frame, as Ethernet would see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Data<'a> {
    pub da: Addr,
    pub sa: Addr,
    pub bssid: Addr,
    pub protected: bool,
    pub ethertype: u16,
    pub payload: &'a [u8],
}

impl<'a> Data<'a> {
    /// A from-DS data frame (access point to station), with or without QoS
    /// and HT control. `fcs`: the frame ends in its 4-byte FCS. A protected
    /// frame is taken as already decrypted by the card, with its CCMP header
    /// and MIC still in place (what rtw89 delivers). `None` for null frames,
    /// A-MSDUs, frames without LLC/SNAP, and anything not from-DS.
    #[must_use]
    pub fn parse(f: &'a [u8], fcs: bool) -> Option<Self> {
        let f = if fcs { f.get(..f.len().checked_sub(4)?)? } else { f };
        Self::parse_body(f, false)
    }

    /// MT7925 hardware already stripped the CCMP header and MIC. Preserve
    /// the Protected bit for the caller's key and replay checks.
    #[must_use]
    pub fn parse_stripped(f: &'a [u8]) -> Option<Self> {
        Self::parse_body(f, true)
    }

    fn parse_body(f: &'a [u8], stripped: bool) -> Option<Self> {
        let h = Hdr::parse(f)?;
        if h.fc.ty() != TYPE_DATA || h.fc.to_ds() || !h.fc.from_ds() {
            return None;
        }
        let st = h.fc.subtype();
        if st & 4 != 0 {
            return None; // no data (null, QoS null)
        }
        let mut at = HDR_LEN;
        if st & 8 != 0 {
            if *f.get(24)? & 0x80 != 0 {
                return None; // A-MSDU
            }
            at += 2;
            if h.fc.0 & (1 << 15) != 0 {
                at += 4; // HT control
            }
        }
        let protected = h.fc.protected();
        let mut end = f.len();
        if protected && !stripped {
            at += CCMP_HDR_LEN;
            end = end.checked_sub(CCMP_MIC_LEN)?;
        }
        let body = f.get(at..end)?;
        if body.len() < 8 || body[..6] != SNAP {
            return None;
        }
        Some(Self {
            da: h.addr1,
            sa: h.addr3,
            bssid: h.addr2,
            protected,
            ethertype: u16::from_be_bytes([body[6], body[7]]),
            payload: &body[8..],
        })
    }
}

/// One MSDU out of an A-MSDU, as Ethernet would see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Msdu<'a> {
    pub da: Addr,
    pub sa: Addr,
    pub ethertype: u16,
    pub payload: &'a [u8],
}

/// A from-DS QoS data frame whose QoS control says **A-MSDU** (bit 7).
///
/// Several MSDUs in one frame (802.11-2020 9.3.2.2). The station advertises
/// A-MSDU reception in its HT capabilities (the association elements are
/// Linux's), so an access point may bundle frames to it whenever it has more
/// than one queued.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Amsdu<'a> {
    pub bssid: Addr,
    pub protected: bool,
    /// The subframes, back to back: `DA(6) SA(6) length(2, big-endian)` then
    /// the MSDU (LLC/SNAP, ethertype, payload), padded to 4 bytes but the last.
    body: &'a [u8],
}

impl<'a> Amsdu<'a> {
    /// `fcs` and protection as for [`Data::parse`]. `None` for anything that
    /// is not a from-DS QoS data frame with the A-MSDU bit.
    #[must_use]
    pub fn parse(f: &'a [u8], fcs: bool) -> Option<Self> {
        let f = if fcs { f.get(..f.len().checked_sub(4)?)? } else { f };
        Self::parse_body(f, false)
    }

    /// MT7925 hardware already stripped the CCMP header and MIC. Preserve
    /// the Protected bit for the caller's key and replay checks.
    #[must_use]
    pub fn parse_stripped(f: &'a [u8]) -> Option<Self> {
        Self::parse_body(f, true)
    }

    fn parse_body(f: &'a [u8], stripped: bool) -> Option<Self> {
        let h = Hdr::parse(f)?;
        if h.fc.ty() != TYPE_DATA || h.fc.to_ds() || !h.fc.from_ds() {
            return None;
        }
        let st = h.fc.subtype();
        if st & 4 != 0 || st & 8 == 0 || *f.get(24)? & 0x80 == 0 {
            return None;
        }
        let mut at = QOS_HDR_LEN;
        if h.fc.0 & (1 << 15) != 0 {
            at += 4; // HT control
        }
        let protected = h.fc.protected();
        let mut end = f.len();
        if protected && !stripped {
            at += CCMP_HDR_LEN;
            end = end.checked_sub(CCMP_MIC_LEN)?;
        }
        Some(Self { bssid: h.addr2, protected, body: f.get(at..end)? })
    }

    /// The MSDUs in order. A malformed subframe ends the walk; the ones before
    /// it are still yielded. Subframes without LLC/SNAP are skipped.
    pub fn subframes(&self) -> impl Iterator<Item = Msdu<'a>> + 'a {
        let mut rest = self.body;
        core::iter::from_fn(move || {
            loop {
                if rest.len() < 14 {
                    return None;
                }
                let mut da = [0u8; 6];
                let mut sa = [0u8; 6];
                da.copy_from_slice(&rest[..6]);
                sa.copy_from_slice(&rest[6..12]);
                let len = usize::from(u16::from_be_bytes([rest[12], rest[13]]));
                let msdu = rest.get(14..14 + len)?;
                let padded = (14 + len + 3) & !3;
                rest = rest.get(padded..).unwrap_or(&[]);
                if msdu.len() >= 8 && msdu[..6] == SNAP {
                    return Some(Msdu {
                        da,
                        sa,
                        ethertype: u16::from_be_bytes([msdu[6], msdu[7]]),
                        payload: &msdu[8..],
                    });
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::Ies;
    extern crate std;

    const AP: Addr = [0x02, 1, 2, 3, 4, 5];
    const ME: Addr = [0x02, 9, 8, 7, 6, 5];

    #[test]
    fn ht20_association_and_legacy_fallback() {
        let mut ies = [0u8; 52];
        ies[..7].copy_from_slice(&[45, 26, 0xff, 0xff, 0xf6, 0xff, 0x3f]);
        ies[28..32].copy_from_slice(&[61, 22, 60, 5]);
        let ht = Ht20::negotiate(&ies, 60, 2).unwrap();
        assert_eq!((ht.tx_mcs, ht.peer_cap, ht.ampdu), (0x3fff, 0x2c, 0x16));
        assert_eq!(Ht20::negotiate(&ies, 60, 1).unwrap().tx_mcs, 255);
        assert!(Ht20::negotiate(&ies, 60, 0).is_none());
        assert!(Ht20::negotiate(&ies, 36, 2).is_none());
        for n in 0..ies.len() {
            assert!(Ht20::negotiate(&ies[..n], 60, 2).is_none());
        }
        assert!(ht.confirm(&[], 60).is_none());
        let mut reply = ies;
        reply[2] = 0x0c;
        reply[4] = 1;
        reply[6] = 0xf0;
        let confirmed = ht.confirm(&reply, 60).unwrap();
        assert_eq!((confirmed.tx_mcs, confirmed.peer_cap, confirmed.ampdu), (0x30ff, 0x0c, 0x15));
        ies[37] = 1; // basic MCS 8
        assert!(Ht20::negotiate(&ies, 60, 1).is_none());
        ies[2] = 0;
        assert_eq!(Ht20::negotiate(&ies, 60, 2).unwrap().tx_mcs, 255);
        ies[5] = 0;
        assert!(Ht20::negotiate(&ies, 60, 2).is_none());
        let mut f = [0xaa; 160];
        for five in [true, false] {
            let tail: &[u8] = if five { &ASSOC_TAIL_5G_LEGACY } else { &ASSOC_TAIL_2G_LEGACY };
            let n = assoc_wmm(&mut f, &AP, &ME, b"x", five, None).unwrap();
            assert_eq!(&f[31..n], tail);
            assert!(assoc_wmm(&mut f[..n + 27], &AP, &ME, b"x", five, Some(ht)).is_none());
            let len = assoc_wmm(&mut f, &AP, &ME, b"x", five, Some(ht)).unwrap();
            assert_eq!(len, n + 28);
            assert_eq!(&f[n - 31..n - 9], &RSN_IE);
            assert_eq!(&f[n - 9..n - 2], &[45, 26, 0x2c, 0, 19, 255, 255]);
            assert_eq!(f[n + 8], 1);
            assert_eq!(&f[len - 9..len], &tail[tail.len() - 9..]);
            let mut re = [0; 160];
            assert_eq!(reassoc_wmm(&mut re, &AP, &ME, &AP, b"x", five, Some(ht)), Some(len + 6));
            assert_eq!(re[0], 0x20);
            assert_eq!(&re[28..34], &AP);
            assert_eq!(&re[34..len + 6], &f[28..len]);
        }
    }

    /// An A-MSDU of two MSDUs (the first padded to 4), as an access point
    /// sends it: from-DS QoS data with the A-MSDU bit, CCMP header and MIC
    /// still in place (the card decrypts, Linux strips nothing), FCS last.
    #[test]
    fn amsdu_yields_each_msdu_and_data_parse_refuses_it() {
        let mut f = std::vec::Vec::new();
        f.extend_from_slice(&[0x88, 0x42, 0, 0]); // QoS data, from-DS, protected
        f.extend_from_slice(&ME); // addr1
        f.extend_from_slice(&AP); // addr2 = BSSID
        f.extend_from_slice(&AP); // addr3
        f.extend_from_slice(&[0, 0]); // seq
        f.extend_from_slice(&[0x80, 0]); // QoS: A-MSDU present
        f.extend_from_slice(&[0xaa; 8]); // CCMP header
        let sub = |f: &mut std::vec::Vec<u8>, da: &Addr, et: u16, payload: &[u8], last: bool| {
            f.extend_from_slice(da);
            f.extend_from_slice(&AP);
            f.extend_from_slice(&((8 + payload.len()) as u16).to_be_bytes());
            f.extend_from_slice(&SNAP);
            f.extend_from_slice(&et.to_be_bytes());
            f.extend_from_slice(payload);
            while !last && f.len() % 4 != 2 {
                f.push(0); // pad to 4 from the subframe's start (body starts at 34, 34 % 4 = 2)
            }
        };
        sub(&mut f, &ME, ETHERTYPE_IPV4, &[1, 2, 3], false);
        sub(&mut f, &[0xff; 6], ETHERTYPE_ARP, &[9; 28], true);
        f.extend_from_slice(&[0xbb; 8]); // MIC
        f.extend_from_slice(&[0xcc; 4]); // FCS
        assert!(Data::parse(&f, true).is_none(), "Data::parse leaves A-MSDUs to Amsdu");
        let a = Amsdu::parse(&f, true).unwrap();
        assert!(a.protected);
        assert_eq!(a.bssid, AP);
        let got: std::vec::Vec<Msdu<'_>> = a.subframes().collect();
        assert_eq!(got.len(), 2);
        assert_eq!((got[0].da, got[0].ethertype, got[0].payload), (ME, ETHERTYPE_IPV4, &[1u8, 2, 3][..]));
        assert_eq!((got[1].da, got[1].ethertype, got[1].payload.len()), ([0xff; 6], ETHERTYPE_ARP, 28));
        // A plain QoS data frame is not an A-MSDU.
        f[24] = 0;
        assert!(Amsdu::parse(&f, true).is_none());
    }

    #[test]
    fn auth_request_is_linuxs_30_bytes() {
        let mut b = [0u8; 64];
        let n = auth_request(&mut b, &AP, &ME).unwrap();
        assert_eq!(n, 30);
        assert_eq!(&b[..2], &[0xb0, 0]);
        assert_eq!(&b[24..30], &[0, 0, 1, 0, 0, 0]);
        let a = Auth::parse(&b[..n]).unwrap();
        assert_eq!((a.from, a.to, a.transaction), (ME, AP, 1));
    }

    #[test]
    fn legacy_tails_are_whole_elements_with_our_rsn() {
        for tail in [&ASSOC_TAIL_5G_LEGACY[..], &ASSOC_TAIL_2G_LEGACY[..]] {
            let (mut at, mut rsn) = (0, false);
            while at < tail.len() {
                let len = usize::from(tail[at + 1]);
                if tail[at] == 48 {
                    assert_eq!(&tail[at..at + 2 + len], &RSN_IE[..]);
                    rsn = true;
                }
                assert!(![45, 191, 255].contains(&tail[at]), "no HT/VHT/HE element");
                at += 2 + len;
            }
            assert_eq!(at, tail.len());
            assert!(rsn);
        }
    }

    #[test]
    fn assoc_request_carries_ssid_then_the_tail() {
        let mut b = [0u8; 256];
        let n = assoc_request(&mut b, &AP, &ME, b"home", &ASSOC_TAIL_2G).unwrap();
        // Same length as Linux's request for a 6-byte SSID (158) less 2.
        assert_eq!(n, 24 + 4 + 2 + 4 + 122);
        let ids: [u8; 10] = {
            let mut it = Ies(&b[28..n]);
            core::array::from_fn(|_| it.next().map_or(0xff, |e| e.id))
        };
        assert_eq!(ids, [0, 1, 50, 33, 48, 45, 127, 70, 59, 221]);
        let rsn = Ies(&b[28..n]).find(|e| e.id == 48).unwrap();
        assert_eq!(rsn.data, &RSN_IE[2..]);
        assert!(assoc_request(&mut b, &AP, &ME, &[0; 33], &ASSOC_TAIL_2G).is_none());
    }

    #[test]
    fn assoc_response_aid_drops_the_top_bits() {
        let mut f = [0u8; 40];
        f[0] = 0x10;
        f[4..10].copy_from_slice(&ME);
        f[10..16].copy_from_slice(&AP);
        f[24..26].copy_from_slice(&0x1411u16.to_le_bytes());
        f[28..30].copy_from_slice(&(0xc000u16 | 7).to_le_bytes());
        let r = AssocResp::parse(&f).unwrap();
        assert_eq!((r.from, r.status, r.aid), (AP, 0, 7));
    }

    #[test]
    fn eapol_data_frame_matches_linuxs_layout() {
        // Message 2 of the recorded join: 155 bytes = 26 + 8 + 121.
        let mut b = [0u8; 256];
        let n = data_frame(&mut b, &AP, &ME, &AP, 7, 0, None, ETHERTYPE_EAPOL, &[0; 121]).unwrap();
        assert_eq!(n, 155);
        assert_eq!(&b[..2], &[0x88, 0x01]);
        assert_eq!(&b[26..34], &[0xaa, 0xaa, 3, 0, 0, 0, 0x88, 0x8e]);
    }

    #[test]
    fn protected_frame_carries_the_ccmp_header() {
        let mut b = [0u8; 128];
        let n = data_frame(&mut b, &AP, &ME, &AP, 0, 5, Some(Ccmp { pn: 0x0102_0304_0506, keyid: 0 }), ETHERTYPE_IPV4, &[1; 10])
            .unwrap();
        assert_eq!(n, 26 + 8 + 8 + 10);
        assert_eq!(b[1] & 0x41, 0x41, "to-DS and protected");
        assert_eq!(&b[26..34], &[0x06, 0x05, 0, 0x20, 0x04, 0x03, 0x02, 0x01]);
        assert_eq!(u16::from_le_bytes([b[22], b[23]]), 5 << 4);
    }

    #[test]
    fn received_frames_parse_with_and_without_protection() {
        // From-DS QoS data in the clear, with FCS: EAPOL message 1.
        let mut f = [0u8; 160];
        f[0] = 0x88;
        f[1] = 0x02;
        f[4..10].copy_from_slice(&ME);
        f[10..16].copy_from_slice(&AP);
        f[16..22].copy_from_slice(&AP);
        f[26..32].copy_from_slice(&SNAP);
        f[32..34].copy_from_slice(&[0x88, 0x8e]);
        let d = Data::parse(&f[..34 + 99 + 4], true).unwrap();
        assert_eq!((d.ethertype, d.payload.len(), d.protected, d.sa), (ETHERTYPE_EAPOL, 99, false, AP));
        // Protected: CCMP header after the QoS header, MIC before the FCS.
        f[1] = 0x42;
        f[26..34].fill(0);
        f[34..40].copy_from_slice(&SNAP);
        f[40..42].copy_from_slice(&[0x08, 0x06]);
        let d = Data::parse(&f[..42 + 28 + 8 + 4], true).unwrap();
        assert_eq!((d.ethertype, d.payload.len(), d.protected), (ETHERTYPE_ARP, 28, true));
        // To-DS (our own frame reflected) is not ours to take.
        f[1] = 0x41;
        assert!(Data::parse(&f[..80], true).is_none());
        // QoS null.
        f[0] = 0xc8;
        f[1] = 0x02;
        assert!(Data::parse(&f[..30], true).is_none());
    }

    #[test]
    fn deauth_round_trips() {
        const STA: Addr = [2, 0, 0, 0, 0, 1];
        let mut f = [0u8; 26];
        assert_eq!(deauth(&mut f, &AP, &STA, REASON_LEAVING), Some(26));
        assert_eq!(&f[..2], &[0xc0, 0x00]);
        let g = Goodbye::parse(&f).unwrap();
        assert!(g.deauth);
        assert_eq!((g.from, g.to, g.reason), (STA, AP, REASON_LEAVING));
        assert_eq!(deauth(&mut [0u8; 25], &AP, &STA, 3), None);
    }

    #[test]
    fn deauth_reason() {
        let mut f = [0u8; 26];
        f[0] = 0xc0;
        f[10..16].copy_from_slice(&AP);
        f[24] = 15;
        let g = Goodbye::parse(&f).unwrap();
        assert!(g.deauth);
        assert_eq!((g.from, g.reason), (AP, 15));
    }
}

#[cfg(test)]
mod goodbye_delivery_tests {
    use super::Goodbye;
    #[test]
    fn ap_leave_reaches_the_station_by_unicast_or_broadcast_only() {
        let ap = [2, 0, 0, 0, 0, 1];
        let station = [2, 0, 0, 0, 0, 2];
        for deauth in [false, true] {
            let mut g = Goodbye { from: ap, to: station, deauth, reason: 3 };
            assert!(g.applies_to(&ap, &station));
            g.to = [0xff; 6];
            assert!(g.applies_to(&ap, &station), "broadcast leave must not await beacon loss");
            g.to = [2, 0, 0, 0, 0, 3];
            assert!(!g.applies_to(&ap, &station));
            g.to = [0xff; 6];
            g.from = [2, 0, 0, 0, 0, 4];
            assert!(!g.applies_to(&ap, &station), "another AP is not our link");
        }
    }
}
