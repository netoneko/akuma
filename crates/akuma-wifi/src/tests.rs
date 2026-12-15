extern crate std;

use crate::cmd::{self, CmdError, Command};
use crate::sim::{SIM_WPA2_PSK, SimRadio};
use crate::status::{Error, Link, Status};
use crate::{IfName, Security, Ssid, hex};

fn wlan0() -> IfName {
    IfName::new(b"wlan0").unwrap()
}

fn line(c: &Command) -> std::vec::Vec<u8> {
    let mut buf = [0u8; 256];
    let n = cmd::write(c, &mut buf).unwrap();
    buf[..n].to_vec()
}

// ---------------------------------------------------------------- hex

#[test]
fn hex_round_trips_and_refuses() {
    let mut e = [0u8; 8];
    assert_eq!(hex::encode(&[0x00, 0xab, 0xff], &mut e), Some(6));
    assert_eq!(&e[..6], b"00abff");
    let mut d = [0u8; 3];
    assert_eq!(hex::decode(b"00ABff", &mut d), Some(3));
    assert_eq!(d, [0x00, 0xab, 0xff]);
    assert_eq!(hex::decode(b"abc", &mut d), None, "odd length");
    assert_eq!(hex::decode(b"zz", &mut d), None, "not hex");
    assert_eq!(hex::decode(b"0011223344", &mut d), None, "short destination");
    assert_eq!(hex::encode(&[1, 2, 3], &mut [0u8; 5]), None, "short destination");
    let mut m = [0u8; 17];
    hex::encode_mac(&[0x02, 0, 0, 0xaa, 0xbb, 0xcc], &mut m).unwrap();
    assert_eq!(&m, b"02:00:00:aa:bb:cc");
    assert_eq!(hex::decode_mac(b"02:00:00:AA:bb:cc"), Some([0x02, 0, 0, 0xaa, 0xbb, 0xcc]));
    assert_eq!(hex::decode_mac(b"02:00:00:aa:bb"), None);
    assert_eq!(hex::decode_mac(b"02-00-00-aa-bb-cc"), None);
}

// ---------------------------------------------------------------- cmd

#[test]
fn commands_round_trip_through_their_text() {
    let ssid = Ssid::new("sim\u{2603}".as_bytes()).unwrap();
    for c in [
        Command::Scan { iface: wlan0() },
        Command::Disconnect { iface: wlan0() },
        Command::Connect { iface: wlan0(), ssid, psk: None, bssid: None, prefer_5ghz: true },
        Command::Connect { iface: wlan0(), ssid, psk: Some(SIM_WPA2_PSK), bssid: Some([2, 0, 0, 0, 0, 2]), prefer_5ghz: true },
        Command::Connect { iface: wlan0(), ssid, psk: None, bssid: None, prefer_5ghz: false },
        Command::Connect { iface: wlan0(), ssid, psk: None, bssid: Some([2, 0, 0, 0, 0, 2]), prefer_5ghz: false },
    ] {
        assert_eq!(cmd::parse(&line(&c)), Ok(c), "{}", std::string::String::from_utf8_lossy(&line(&c)));
    }
}

#[test]
fn connect_line_is_what_the_doc_says() {
    let c = Command::Connect { iface: wlan0(), ssid: Ssid::new(b"ab").unwrap(), psk: None, bssid: None, prefer_5ghz: true };
    assert_eq!(line(&c), b"connect wlan0 6162 -\n", "the 5 GHz preference is the default and goes unwritten");
    let any = Command::Connect { iface: wlan0(), ssid: Ssid::new(b"ab").unwrap(), psk: None, bssid: None, prefer_5ghz: false };
    assert_eq!(line(&any), b"connect wlan0 6162 - band=any\n");
}

#[test]
fn connect_band_word_in_either_order() {
    let pin = Some([2, 0, 0, 0, 0, 2]);
    let want = |bssid, prefer_5ghz| {
        Ok(Command::Connect { iface: wlan0(), ssid: Ssid::new(b"a").unwrap(), psk: None, bssid, prefer_5ghz })
    };
    assert_eq!(cmd::parse(b"connect wlan0 61 - band=any 02:00:00:00:00:02"), want(pin, false));
    assert_eq!(cmd::parse(b"connect wlan0 61 - 02:00:00:00:00:02 band=5ghz"), want(pin, true));
    assert_eq!(cmd::parse(b"connect wlan0 61 - band=5ghz"), want(None, true));
    assert_eq!(cmd::parse(b"connect wlan0 61 - band=2ghz"), Err(CmdError::BadBand));
    assert_eq!(cmd::parse(b"connect wlan0 61 - band=any band=any"), Err(CmdError::TooManyArguments));
    assert_eq!(
        cmd::parse(b"connect wlan0 61 - 02:00:00:00:00:02 02:00:00:00:00:02"),
        Err(CmdError::TooManyArguments)
    );
    assert_eq!(cmd::parse(b"connect wlan0 61 - band=any 02:00:00:00:00:02 x"), Err(CmdError::TooManyArguments));
}

#[test]
fn command_refusals() {
    assert_eq!(cmd::parse(b""), Err(CmdError::Empty));
    assert_eq!(cmd::parse(b"   \n"), Err(CmdError::Empty));
    assert_eq!(cmd::parse(b"join wlan0"), Err(CmdError::UnknownVerb));
    assert_eq!(cmd::parse(b"scan"), Err(CmdError::MissingArgument));
    assert_eq!(cmd::parse(b"scan wlan0 now"), Err(CmdError::TooManyArguments));
    assert_eq!(cmd::parse(b"scan wl/an0"), Err(CmdError::BadInterface));
    assert_eq!(cmd::parse(b"scan wlan0wlan0wlan0x"), Err(CmdError::BadInterface), "16 bytes");
    assert_eq!(cmd::parse(b"connect wlan0 616"), Err(CmdError::BadSsid), "odd hex");
    assert_eq!(cmd::parse(b"connect wlan0 61"), Err(CmdError::MissingArgument), "no key");
    let long = [b'a'; 66];
    let mut l = std::vec::Vec::from(&b"connect wlan0 "[..]);
    l.extend_from_slice(&long);
    l.extend_from_slice(b" -");
    assert_eq!(cmd::parse(&l), Err(CmdError::BadSsid), "33-byte SSID");
    assert_eq!(cmd::parse(b"connect wlan0 61 abcd"), Err(CmdError::BadKey), "short key");
    assert_eq!(cmd::parse(b"connect wlan0 61 - 02:00"), Err(CmdError::BadBssid));
    assert!(cmd::parse(b"scan wlan0\r\n").is_ok(), "CRLF");
}

#[test]
fn command_slot_refuses_another_request_until_the_running_command_finishes() {
    use crate::cmd::CommandSlot;
    let scan = Command::Scan { iface: wlan0() };
    let disconnect = Command::Disconnect { iface: wlan0() };
    let mut slot = CommandSlot::Idle;
    assert!(slot.submit(scan));
    assert!(slot.is_busy());
    assert!(!slot.submit(disconnect));
    assert_eq!(slot.begin(), Some(scan));
    assert!(slot.is_busy());
    assert_eq!(slot.begin(), None);
    assert!(!slot.submit(disconnect));
    slot.finish();
    assert!(!slot.is_busy());
    assert!(slot.submit(disconnect));
    assert_eq!(slot.begin(), Some(disconnect));
}

// ---------------------------------------------------------------- status

#[test]
fn status_round_trips_and_fits_4k() {
    let mut r = SimRadio::new(wlan0());
    r.apply(&Command::Scan { iface: wlan0() });
    r.apply(&Command::Connect {
        iface: wlan0(),
        ssid: Ssid::new(b"akuma-sim-wpa2").unwrap(),
        psk: Some(SIM_WPA2_PSK),
        bssid: None,
        prefer_5ghz: true,
    });
    let s = *r.status();
    let mut buf = [0u8; 4096];
    let n = s.write(&mut buf).unwrap();
    assert_eq!(Status::parse(&buf[..n]), Some(s));
    // A full table of 32-byte SSIDs fits the snapshot size.
    let mut buf = std::vec![0u8; crate::STATUS_TEXT_MAX];
    let mut full = s;
    full.nbss = crate::MAX_BSS;
    for b in &mut full.bss {
        b.ssid = Ssid::new(&[0xff; 32]).unwrap();
        b.signal = -100;
        b.chan = 165;
    }
    assert!(full.write(&mut buf).is_some());
}

#[test]
fn status_text_is_what_the_doc_says() {
    let s = Status::no_radio(wlan0());
    let mut buf = [0u8; 512];
    let n = s.write(&mut buf).unwrap();
    let t = core::str::from_utf8(&buf[..n]).unwrap();
    assert!(t.starts_with("iface=wlan0\nradio=none\nstate=no-radio\nssid=\nbssid=00:00:00:00:00:00\n"), "{t}");
    assert!(t.ends_with("error=none\nscans=0\n"), "{t}");
}

#[test]
fn status_parser_skips_unknown_keys_and_needs_state() {
    let t = b"iface=wlan0\nradio=rtw89\nfuture=thing\nstate=down\nscans=3\nnot a kv line\n";
    let s = Status::parse(t).unwrap();
    assert_eq!((s.link, s.radio, s.scans), (Link::Down, "rtw89", 3));
    assert_eq!(Status::parse(b"iface=wlan0\n"), None, "no state line");
    assert_eq!(Status::parse(b"state=sleepy\n"), None, "unknown state");
}

#[test]
fn mt7925_scan_and_retry_status_round_trips() {
    use crate::status::ScanResult;
    let mut s = Status::no_radio(wlan0());
    s.radio = "mt7925";
    s.start_connect(Ssid::new(b"home").unwrap());
    s.link = Link::Failed;
    s.error = Error::Timeout;
    s.retry_pending = Some(true);
    s.command_pending = Some(true);
    for outcome in [ScanResult::Fresh, ScanResult::Cached, ScanResult::Unverified, ScanResult::Failed] {
        s.scan_result = Some(outcome);
        let mut buf = [0u8; 512];
        let n = s.write(&mut buf).unwrap();
        assert_eq!(Status::parse(&buf[..n]), Some(s));
    }
    s.finish_disconnect();
    assert_eq!((s.link, s.retry_pending, s.disconnects), (Link::Down, Some(false), Some(1)));
}

#[test]
fn disconnect_cancels_an_in_flight_lossy_sim_join() {
    let iface = wlan0();
    let mut r = SimRadio::new_lossy(iface, 1);
    for _ in 0..100 {
        r.apply(&Command::Connect { iface, ssid: Ssid::new(b"akuma-sim-open").unwrap(), psk: None, bssid: None, prefer_5ghz: true });
        if r.status().link == Link::Associating {
            r.apply(&Command::Disconnect { iface });
            for _ in 0..10 {
                assert_eq!(r.observe().link, Link::Down);
            }
            assert_eq!(r.status().disconnects, Some(1));
            return;
        }
    }
    panic!("the simulated radio never started a slow join");
}

// ---------------------------------------------------------------- sim

fn connect(r: &mut SimRadio, ssid: &[u8], psk: Option<[u8; 32]>) -> (Link, Error) {
    r.apply(&Command::Connect { iface: wlan0(), ssid: Ssid::new(ssid).unwrap(), psk, bssid: None, prefer_5ghz: true });
    (r.status().link, r.status().error)
}

#[test]
fn sim_scan_reports_every_network_and_counts() {
    let mut r = SimRadio::new(wlan0());
    assert_eq!((r.status().link, r.status().radio, r.status().nbss), (Link::Down, "sim", 0));
    r.apply(&Command::Scan { iface: wlan0() });
    r.apply(&Command::Scan { iface: wlan0() });
    assert_eq!(r.status().scans, 2);
    assert_eq!(r.status().nbss, 5);
    assert!(r.status().results().iter().any(|b| b.ssid.as_bytes() == "sim\u{2603}".as_bytes()));
}

#[test]
fn sim_connect_rules() {
    let mut r = SimRadio::new(wlan0());
    assert_eq!(connect(&mut r, b"akuma-sim-open", None), (Link::Connected, Error::None));
    assert_eq!(r.status().security, Security::Open);
    assert_eq!(connect(&mut r, b"akuma-sim-wpa2", Some(SIM_WPA2_PSK)), (Link::Connected, Error::None));
    assert_eq!(r.status().chan, 6);
    assert_eq!(connect(&mut r, b"akuma-sim-wpa2", Some([0; 32])), (Link::Failed, Error::AuthFailed));
    assert_eq!(connect(&mut r, b"akuma-sim-wpa2", None), (Link::Failed, Error::AuthFailed));
    assert_eq!(connect(&mut r, b"akuma-sim-open", Some([1; 32])), (Link::Failed, Error::AuthFailed));
    assert_eq!(connect(&mut r, b"akuma-sim-far", Some([7; 32])), (Link::Connected, Error::None));
    assert_eq!(connect(&mut r, b"akuma-sim-sae", Some([7; 32])), (Link::Failed, Error::Unsupported));
    assert_eq!(connect(&mut r, b"nope", None), (Link::Failed, Error::NotFound));
    r.apply(&Command::Disconnect { iface: wlan0() });
    assert_eq!((r.status().link, r.status().ssid), (Link::Down, Ssid::EMPTY));
}

#[test]
fn sim_bssid_pin() {
    let mut r = SimRadio::new(wlan0());
    let ssid = Ssid::new(b"akuma-sim-open").unwrap();
    r.apply(&Command::Connect { iface: wlan0(), ssid, psk: None, bssid: Some([2, 0, 0, 0, 0, 9]), prefer_5ghz: true });
    assert_eq!(r.status().error, Error::NotFound, "wrong BSSID");
    r.apply(&Command::Connect { iface: wlan0(), ssid, psk: None, bssid: Some([2, 0, 0, 0, 0, 1]), prefer_5ghz: true });
    assert_eq!(r.status().link, Link::Connected);
}

#[test]
fn diagnostics_round_trip_with_maximum_counters_and_full_scan() {
    use crate::status::{Bss, Diagnostics};
    let mut s = Status::no_radio(wlan0());
    // Every field, including unsigned values above i64::MAX, is exercised.
    let keys = "state_since_us last_disconnect_us disconnect_source disconnect_reason deauths disassocs beacon_losses local_leaves rejoins join_attempts pairwise_rekeys group_rekeys eapol_drops daemon_laps daemon_last_lap_us daemon_parked rx_data rx_group rx_refused rx_delivered rx_replayed rx_clear rx_undecrypted tx tx_failed tokens_held tokens_freed rxq_dropped txq_dropped firmware_events dhcp_enabled dhcp_configured dhcp_starts dhcp_leases dhcp_deconfigurations dhcp_last_event_us resolver_ipv4 net_polls rx_stalls last_rx_us rx_silence_us rx_beacons rx_amsdu rx_actions rx_bar rx_tid_seen rx_replay_tids rx_last_replay_tid rx_last_replay_pn rx_ring_head rx_ring_tail rx_ring_dma rx_ring_ctrl evt_ring_head evt_ring_tail evt_ring_dma evt_ring_ctrl rx_dma_packets evt_dma_packets daemon_progress_us scan_elapsed_us scan_beacons rx_last_replay_prev_pn rx_last_replay_key rx_last_replay_seq mcu_intr_seen firmware_last_eid stall_rx_ring_indices stall_rx_ring_ctrl stall_evt_ring_indices stall_evt_ring_ctrl stall_rx_silence_us rx_ring_cpu evt_ring_cpu stall_rx_ring_cpu stall_evt_ring_cpu";
    let mut text = std::string::String::from("state=down\n");
    for key in keys.split_whitespace() {
        use std::fmt::Write;
        writeln!(text, "{key}={}", u64::MAX).unwrap();
    }
    s.diagnostics = Status::parse(text.as_bytes()).unwrap().diagnostics;
    assert_ne!(s.diagnostics, Some(Diagnostics::default()));
    s.nbss = crate::MAX_BSS;
    for b in &mut s.bss {
        *b = Bss { ssid: Ssid::new(&[255; 32]).unwrap(), bssid: [255; 6], chan: u16::MAX, signal: i8::MIN, security: crate::Security::Wpa2Psk };
    }
    let mut buf = std::vec![0u8; crate::STATUS_TEXT_MAX];
    let len = s.write(&mut buf).unwrap();
    let written = core::str::from_utf8(&buf[..len]).unwrap();
    // The worst case is inside the budgets the snapshot size is built from.
    let header = written.find("\nbss ").unwrap() + 1;
    assert!(header <= crate::STATUS_HEADER_MAX, "header {header}");
    for line in written[header..].lines() {
        assert!(line.len() < crate::BSS_LINE_MAX, "{} bytes: {line}", line.len());
    }
    assert_eq!(written[header..].lines().count(), crate::MAX_BSS);
    for key in keys.split_whitespace() {
        assert!(written.contains(&std::format!("{key}={}\n", u64::MAX)), "{key}");
    }
    assert_eq!(Status::parse(&buf[..len]), Some(s));
    assert!(Status::parse(b"state=down\ndaemon_laps=18446744073709551616\n").is_none());
    assert!(Status::parse(b"state=down\nfuture=42\n").unwrap().diagnostics.is_none());
}

#[test]
fn disconnect_log_names_match_wire_sources() {
    use crate::status::disconnect_source_name;
    assert_eq!(disconnect_source_name(1), "local leave");
    assert_eq!(disconnect_source_name(2), "AP deauthentication");
    assert_eq!(disconnect_source_name(3), "AP disassociation");
    assert_eq!(disconnect_source_name(4), "firmware beacon loss");
    assert_eq!(disconnect_source_name(5), "RX liveness timeout");
}

#[test]
fn a_full_scan_table_makes_room_for_the_wanted_network() {
    use crate::status::{Admit, Bss, admit};
    const CAP: usize = crate::MAX_BSS;
    let ssid = |s: &[u8]| Ssid::new(s).unwrap();
    let bss = |name: &[u8], id: u16, chan: u16, signal: i8| {
        let [hi, lo] = id.to_be_bytes();
        Bss { ssid: ssid(name), bssid: [2, 0, 0, 0, hi, lo], chan, signal, security: Security::Wpa2Psk }
    };
    let home = ssid(b"home");
    // Boot 80: the table is full of 2.4 GHz strangers when channel 60 comes.
    // Everything at -40 but the last two: -80, then -90, the weakest.
    let (second, weakest) = (CAP - 2, CAP - 1);
    let mut table = std::vec::Vec::new();
    for i in 0..CAP {
        let id = u16::try_from(i).unwrap();
        assert_eq!(admit(&table, CAP, &bss(b"n", id, 1, -40), Some(&home)), Admit::Append);
        let signal = if i == weakest { -90 } else if i == second { -80 } else { -40 };
        table.push(bss(b"n", id, 1 + id % 13, signal));
    }
    assert_eq!(admit(&table, CAP, &bss(b"home", 1000, 60, -95), Some(&home)), Admit::Replace(weakest));
    // A stranger gets in only by being stronger than the weakest stranger.
    assert_eq!(admit(&table, CAP, &bss(b"x", 1001, 36, -95), Some(&home)), Admit::Drop);
    assert_eq!(admit(&table, CAP, &bss(b"x", 1002, 36, -85), Some(&home)), Admit::Replace(weakest));
    // The wanted network's entries are never evicted, even when weakest.
    table[weakest] = bss(b"home", 1000, 60, -90);
    assert_eq!(admit(&table, CAP, &bss(b"x", 1003, 36, -30), Some(&home)), Admit::Replace(second));
    // A table of nothing but the wanted network drops everything new.
    let all_home: std::vec::Vec<Bss> = (0..4).map(|i| bss(b"home", i, 1, -50)).collect();
    assert_eq!(admit(&all_home, 4, &bss(b"home", 9, 60, -20), Some(&home)), Admit::Drop);
    // With nothing wanted (a plain `wifi scan`) the strongest are kept.
    assert_eq!(admit(&table, CAP, &bss(b"y", 1004, 36, -10), None), Admit::Replace(weakest));
}
