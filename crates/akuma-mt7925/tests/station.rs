use akuma_mt7925::station::{Reconnect, Wanted};
use akuma_wifi::status::{Bss, Error};
use akuma_wifi::{Security, Ssid};

fn ap(name: &[u8], id: u8, chan: u16, signal: i8, security: Security) -> Bss {
    Bss { ssid: Ssid::new(name).unwrap(), bssid: [2, 0, 0, 0, 0, id], chan, signal, security }
}

fn station(home: Bss, pinned: bool) -> Reconnect {
    let mut station = Reconnect::default();
    station.connect(Wanted { ssid: home.ssid, bssid: pinned.then_some(home.bssid), psk: Some([42; 32]), prefer_5ghz: true });
    station
}

#[test]
fn rejoin_follows_a_moved_ap_on_a_new_channel() {
    let home = ap(b"home", 1, 44, -42, Security::Wpa2Psk);
    let moved = Bss { chan: 60, ..home };
    let mut station = station(home, false);
    assert_eq!(station.select_ap(&[home]), Some(home));
    station.connected();
    station.link_lost(0);
    assert!(station.due(0));
    assert_eq!(station.failed(0, Error::Timeout, Some(home)), Some(1000));
    assert_eq!(station.select_ap(&[moved]), Some(moved));
    station.connected();
    assert_eq!(station.wanted().unwrap().ssid, home.ssid);
    assert!(!station.due(u64::MAX));
}

#[test]
fn retry_visits_alternate_bssids_before_returning_to_the_preferred_one() {
    let home = ap(b"home", 1, 44, -42, Security::Wpa2Psk);
    let second = ap(b"home", 2, 36, -58, Security::Wpa2Psk);
    let third = ap(b"home", 3, 6, -37, Security::Wpa2Psk);
    let unrelated = ap(b"guest", 4, 36, -25, Security::Wpa2Psk);
    let open = ap(b"home", 5, 36, -30, Security::Open);
    let scan = [third, second, open, unrelated, home];
    let mut station = station(home, false);
    let mut now = 0;
    for (candidate, delay) in [(home, 1000), (second, 2000), (third, 4000)] {
        assert_eq!(station.select_ap(&scan), Some(candidate));
        assert_eq!(station.failed(now, Error::Timeout, Some(candidate)), Some(delay));
        now += delay * 1000;
        assert!(station.due(now));
    }
    assert_eq!(station.select_ap(&scan), Some(home));
    assert_eq!(station.select_ap(&[third, open]), Some(third));
    assert_eq!(station.select_ap(&[open]), Some(open));
}

#[test]
fn a_pin_follows_its_bssid_but_never_uses_a_different_one() {
    let home = ap(b"home", 1, 44, -42, Security::Wpa2Psk);
    let moved = Bss { chan: 6, ..home };
    let other = ap(b"home", 2, 36, -20, Security::Wpa2Psk);
    let mut station = station(home, true);
    assert_eq!(station.select_ap(&[other, home]), Some(home));
    assert_eq!(station.failed(0, Error::Timeout, Some(home)), Some(1000));
    assert_eq!(station.select_ap(&[other]), None);
    assert_eq!(station.select_ap(&[other, moved]), Some(moved));
    station.connected();
    station.link_lost(5);
    assert_eq!(station.wanted().unwrap().bssid, Some(home.bssid));
    assert_eq!(station.select_ap(&[other, moved]), Some(moved));
}

#[test]
fn link_loss_retries_then_recovers_and_resets_backoff() {
    let home = ap(b"home", 1, 44, -42, Security::Wpa2Psk);
    let mut station = station(home, false);
    let mut now = 5_000_000;
    assert!(!station.due(now));
    station.connected();
    station.link_lost(now);
    assert!(station.due(now));
    for (failure, delay) in [
        (Error::NotFound, 1000), (Error::Timeout, 2000), (Error::NotFound, 4000),
        (Error::Timeout, 8000), (Error::Timeout, 16000), (Error::NotFound, 30000),
        (Error::NotFound, 30000),
    ] {
        assert_eq!(station.failed(now, failure, None), Some(delay));
        now += delay * 1000;
        assert!(!station.due(now - 1));
        assert!(station.due(now));
    }
    assert_eq!(station.select_ap(&[home]), Some(home));
    station.connected();
    assert!(!station.due(now + 60_000_000));
    station.link_lost(now);
    assert_eq!(station.failed(now, Error::Timeout, Some(home)), Some(1000));
}

#[test]
fn terminal_failure_and_manual_disconnect_cancel_driver_retry() {
    let home = ap(b"home", 1, 44, -42, Security::Wpa2Psk);
    for terminal in [Error::AuthFailed, Error::Unsupported] {
        let mut station = station(home, false);
        assert_eq!(station.failed(0, Error::Timeout, Some(home)), Some(1000));
        assert_eq!(station.failed(1_000_000, terminal, Some(home)), None);
        assert!(station.wanted().is_none());
        assert!(!station.due(u64::MAX));
    }
    let mut station = station(home, false);
    station.link_lost(5);
    station.disconnect();
    assert!(station.wanted().is_none());
    assert_eq!(station.select_ap(&[home]), None);
    assert!(!station.due(u64::MAX));
    station.link_lost(10);
    assert!(!station.due(u64::MAX));
}

#[test]
fn five_ghz_outranks_a_stronger_2ghz_ap_unless_turned_off() {
    let five = ap(b"home", 1, 56, -70, Security::Wpa2Psk);
    let two = ap(b"home", 2, 11, -40, Security::Wpa2Psk);
    let mut station = station(five, false);
    assert_eq!(station.select_ap(&[two, five]), Some(five));
    station.connect(Wanted { ssid: five.ssid, bssid: None, psk: Some([42; 32]), prefer_5ghz: false });
    assert_eq!(station.select_ap(&[two, five]), Some(two), "band=any: signal alone");
}

#[test]
fn rescan_for_5ghz_only_when_none_was_seen() {
    let five = ap(b"home", 1, 56, -70, Security::Wpa2Psk);
    let two = ap(b"home", 2, 11, -40, Security::Wpa2Psk);
    let other5 = ap(b"guest", 3, 36, -30, Security::Wpa2Psk);
    let sta = station(five, false);
    assert!(sta.wants_5ghz_rescan(&[two, other5], Some(&two)), "only 2.4 GHz of this SSID seen");
    assert!(!sta.wants_5ghz_rescan(&[two, five], Some(&two)), "5 GHz seen (e.g. it already failed)");
    assert!(!sta.wants_5ghz_rescan(&[five], Some(&five)));
    assert!(!sta.wants_5ghz_rescan(&[], None), "nothing picked: the not-found path");
    let mut off = Reconnect::default();
    off.connect(Wanted { ssid: two.ssid, bssid: None, psk: None, prefer_5ghz: false });
    assert!(!off.wants_5ghz_rescan(&[two], Some(&two)), "preference off");
    let pinned = station(two, true);
    assert!(!pinned.wants_5ghz_rescan(&[two], Some(&two)), "a BSSID pin decides the AP");
    assert!(!Reconnect::default().wants_5ghz_rescan(&[two], Some(&two)), "nothing wanted");
}
