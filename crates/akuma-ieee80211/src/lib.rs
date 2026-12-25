//! 802.11 frames for Akuma's in-kernel wifi station.
//!
//! The rtw89 driver (`crates/akuma-kernel-amd64/src/rtw89.rs`) moves frames; this crate decides
//! what they say. It is the station half of what Linux splits between
//! mac80211 and wpa_supplicant, cut down to one case: a station joining one
//! access point, open or WPA2-PSK (CCMP), on a 2.4 or 5 GHz channel.
//!
//! | module | |
//! |---|---|
//! | [`frame`] | frame control, the management header, information elements |
//! | [`beacon`] | beacon and probe response SSID, channel, RSN and HT20 negotiation |
//! | [`ba`] | immediate Block Ack actions, BAR, session state and receive reordering |
//! | [`ccmp`] | receive replay protection: the CCMP packet number, per key and TID |
//! | [`sta`] | authentication, association, data frames (LLC/SNAP, CCMP header) |
//!
//! `no_std`, no allocation, no dependencies, `forbid(unsafe_code)`.

#![no_std]
#![forbid(unsafe_code)]

pub mod ba;
pub mod beacon;
pub mod ccmp;
pub mod frame;
pub mod sta;

/// A MAC address.
pub type Addr = [u8; 6];

/// The broadcast address.
pub const BROADCAST: Addr = [0xff; 6];

/// FNV-1a, how the drivers log an SSID: as a hash, not a name — the logs are
/// read off the laptops' disks, and the neighbours' network names are theirs.
#[must_use]
pub fn fnv1a(b: &[u8]) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for &x in b {
        h = (h ^ u32::from(x)).wrapping_mul(0x0100_0193);
    }
    h
}
