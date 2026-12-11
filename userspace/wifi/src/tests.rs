extern crate std;

use akuma_wifi::cmd::Command;
use akuma_wifi::sim::{SIM_WPA2_PSK, SimRadio};
use akuma_wifi::status::{Bss, Error, Link, Status};
use akuma_wifi::{IfName, Security, Ssid, hex};

use crate::{AutoProfiles, AutoStep, ConfigError, auto_backoff, auto_step, choose, derive_psk, parse_config, name_for_ssid, printable_ssid, replacing, scan_mark, valid_name};

fn h(s: &str) -> [u8; 32] {
    let mut k = [0u8; 32];
    assert_eq!(hex::decode(s.as_bytes(), &mut k), Some(32));
    k
}

#[test]
fn psk_matches_the_80211i_test_vector() {
    // IEEE 802.11i-2004, Annex H.4.1: "password", SSID "IEEE".
    assert_eq!(derive_psk(b"password", b"IEEE"), h("f42c6fc52df0ebef9ebb4b90b38a5f902e83fe1b135a70e23aed762e9710a12e"));
}

#[test]
fn psk_matches_the_simulated_radio() {
    // The kernel's `wifisim` network accepts exactly this key.
    assert_eq!(derive_psk(b"akuma-sim-passphrase", b"akuma-sim-wpa2"), SIM_WPA2_PSK);
}

#[test]
fn passphrase_becomes_psk_and_is_not_kept() {
    let n = parse_config("home", "# c\nssid = akuma-sim-wpa2\npassphrase = akuma-sim-passphrase\npriority = 5\n").unwrap();
    assert_eq!(n.psk, Some(SIM_WPA2_PSK));
    assert_eq!(n.priority, 5);
    let text = n.to_config();
    assert!(!text.contains("passphrase"), "{text}");
    assert!(text.contains("psk = bfdec942"), "{text}");
    assert_eq!(parse_config("home", &text), Ok(n));
}

#[test]
fn ssids_round_trip_including_odd_bytes() {
    for raw in [&b"plain"[..], b"with space inside", b" leading", b"trailing ", "sim\u{2603}".as_bytes(), b"\x00\xff\x7f", b"#hash=eq"] {
        let n = crate::Network {
            name: "x".into(),
            ssid: Ssid::new(raw).unwrap(),
            psk: None,
            priority: 0,
            autoconnect: true,
            bssid: Some([2, 0, 0, 0, 0, 1]),
            prefer_5ghz: raw.len() % 2 == 0,
        };
        assert_eq!(parse_config("x", &n.to_config()), Ok(n.clone()), "{:?}", n.to_config());
    }
}

#[test]
fn config_refusals() {
    assert_eq!(parse_config("x", "psk = 00\n"), Err(ConfigError::BadPsk));
    assert_eq!(parse_config("x", "priority = 1\n"), Err(ConfigError::NoSsid));
    assert_eq!(parse_config("x", "ssid = a\npassphrase = short\n"), Err(ConfigError::BadPassphrase), "7 chars");
    let both = std::format!("ssid = a\npassphrase = 12345678\npsk = {}\n", "00".repeat(32));
    assert_eq!(parse_config("x", &both), Err(ConfigError::TwoKeys));
    assert_eq!(parse_config("x", "ssid = a\nautoconnect = maybe\n"), Err(ConfigError::BadAutoconnect));
    assert_eq!(parse_config("x", "ssid = a\nprefer_5ghz = maybe\n"), Err(ConfigError::BadPrefer5ghz));
    assert_eq!(parse_config("x", "ssid = a\nchannel = 6\n"), Err(ConfigError::UnknownKey));
    assert_eq!(parse_config("x", "ssid = a\nbssid = 02:00\n"), Err(ConfigError::BadBssid));
    let long = std::format!("ssid = {}\n", "a".repeat(33));
    assert_eq!(parse_config("x", &long), Err(ConfigError::BadSsid));
}

fn bss(ssid: &[u8], last: u8, signal: i8, security: Security) -> Bss {
    Bss { ssid: Ssid::new(ssid).unwrap(), bssid: [2, 0, 0, 0, 0, last], chan: 1, signal, security }
}

fn net(name: &str, ssid: &[u8], psk: bool, priority: i32) -> crate::Network {
    crate::Network {
        name: name.into(),
        ssid: Ssid::new(ssid).unwrap(),
        psk: psk.then_some([1; 32]),
        priority,
        autoconnect: true,
        bssid: None,
        prefer_5ghz: true,
    }
}

#[test]
fn choose_priority_then_signal_and_only_joinable() {
    let scan = [
        bss(b"a", 1, -40, Security::Open),
        bss(b"b", 2, -70, Security::Wpa2Psk),
        bss(b"b", 3, -50, Security::Wpa2Psk),
        bss(b"c", 4, -30, Security::Other),
    ];
    let known = [net("a", b"a", false, 0), net("b", b"b", true, 1), net("c", b"c", true, 9)];
    let (n, b) = choose(&known, &scan).unwrap();
    assert_eq!((n.name.as_str(), b.bssid[5]), ("b", 3), "priority beats signal; then the stronger AP");
    let known = [net("a", b"a", false, 0), net("b2", b"b", true, 0)];
    assert_eq!(choose(&known, &scan).unwrap().0.name, "a", "equal priority: strongest signal");
    let mut off = net("a", b"a", false, 10);
    off.autoconnect = false;
    assert!(choose(&[off], &scan).is_none(), "autoconnect = false is never picked");
    assert!(choose(&[net("a", b"a", true, 0)], &scan).is_none(), "a key for an open network");
    assert!(choose(&[net("b", b"b", false, 0)], &scan).is_none(), "no key for a WPA2 network");
    assert!(choose(&[net("c", b"c", true, 0)], &scan).is_none(), "security we cannot join");
}

#[test]
fn prefer_5ghz_defaults_on_and_round_trips_off() {
    let n = parse_config("x", "ssid = a\n").unwrap();
    assert!(n.prefer_5ghz, "on unless the file says otherwise");
    assert!(!n.to_config().contains("prefer_5ghz"), "the default is not written");
    let off = parse_config("x", "ssid = a\nprefer_5ghz = no\n").unwrap();
    assert!(!off.prefer_5ghz);
    assert!(off.to_config().contains("prefer_5ghz = false\n"));
    assert_eq!(parse_config("x", &off.to_config()), Ok(off.clone()));
    assert!(!replacing(n.clone(), Some(&off)).prefer_5ghz, "`wifi add` over a file keeps its band setting");
}

#[test]
fn choose_takes_5ghz_between_equal_priorities() {
    let mut b5 = bss(b"home-5g", 1, -70, Security::Wpa2Psk);
    b5.chan = 56;
    let scan = [bss(b"home", 2, -40, Security::Wpa2Psk), b5];
    let mut known = [net("home", b"home", true, 0), net("home5", b"home-5g", true, 0)];
    assert_eq!(choose(&known, &scan).unwrap().0.name, "home5", "5 GHz over a stronger 2.4 GHz");
    known[1].prefer_5ghz = false;
    assert_eq!(choose(&known, &scan).unwrap().0.name, "home", "preference off: signal");
    known[1].prefer_5ghz = true;
    known[0].priority = 1;
    assert_eq!(choose(&known, &scan).unwrap().0.name, "home", "priority still comes first");
}

#[test]
fn names_and_display() {
    assert!(valid_name("home-5g.v2"));
    for bad in ["", ".hidden", "a/b", "spa ce", "../x", &"x".repeat(65)] {
        assert!(!valid_name(bad), "{bad:?}");
    }
    assert_eq!(printable_ssid(&Ssid::new(b"a\x00b\\").unwrap()), "a\\x00b\\x5c");
}

#[test]
fn auto_policy_waits_for_the_kernel_and_backs_off() {
    assert_eq!(auto_step(Link::Connected), AutoStep::Keep);
    assert_eq!(auto_step(Link::NoRadio), AutoStep::NoRadio);
    assert_eq!(auto_step(Link::Scanning), AutoStep::Wait);
    assert_eq!(auto_step(Link::Associating), AutoStep::Wait, "the kernel rejoins a dropped link itself");
    assert_eq!(auto_step(Link::Down), AutoStep::Join);
    assert_eq!(auto_step(Link::Failed), AutoStep::Join);
    assert_eq!(auto_backoff(5, true), 5);
    assert_eq!(auto_backoff(5, false), 10);
    assert_eq!(auto_backoff(40, false), 60);
    assert_eq!(auto_backoff(60, false), 60);
    assert_eq!(auto_backoff(60, true), 5);
}

/// `wifi auto` against the lossy simulated radio (`wifisim=lossy`), on the
/// host: the loop of `cmd_auto` with the device calls replaced by the
/// simulator. Over a long run it keeps the network joined, never sends a
/// command while the kernel is joining, and recovers from every drop and
/// every failed join.
#[test]
fn auto_keeps_the_lossy_radio_joined() {
    let iface = IfName::new(b"wlan0").unwrap();
    let known = [crate::Network {
        name: "sim".into(),
        ssid: Ssid::new(b"akuma-sim-wpa2").unwrap(),
        psk: Some(SIM_WPA2_PSK),
        priority: 0,
        autoconnect: true,
        bssid: None,
        prefer_5ghz: true,
    }];
    for seed in 1..=20u64 {
        let mut radio = SimRadio::new_lossy(iface, seed * 0x9e37_79b9);
        let (mut joins, mut waits, mut no_range, mut connected_reads, mut reads) = (0u32, 0u32, 0u32, 0u32, 0u32);
        let mut backoff = 5;
        let mut profiles = AutoProfiles::default();
        let mut now = 0;
        // One iteration = one look by `cmd_auto`; `backoff` seconds of
        // reads (10 per second) pass in between, as the kernel's clock does.
        for look in 0..2000 {
            let s = *radio.observe();
            reads += 1;
            let joined = match profiles.observe(now, &s) {
                AutoStep::Keep => {
                    connected_reads += 1;
                    true
                }
                AutoStep::NoRadio => panic!("seed {seed}: the sim radio is always there"),
                AutoStep::Wait => {
                    waits += 1;
                    true
                }
                AutoStep::Join => {
                    // `scan()`: send, wait for `scans` to move.
                    let before = radio.observe().scans;
                    radio.apply(&Command::Scan { iface });
                    assert_ne!(radio.observe().scans, before, "seed {seed}: scan {look} did not complete");
                    let results = radio.observe().results().to_vec();
                    match choose(&known, &results) {
                        None => {
                            no_range += 1;
                            false
                        }
                        Some((n, _)) => {
                            joins += 1;
                            radio.apply(&Command::Connect { iface, ssid: n.ssid, psk: n.psk, bssid: n.bssid, prefer_5ghz: true });
                            profiles.submitted(n.clone(), radio.status().connects);
                            // `join()`: read until connected or failed.
                            let mut outcome = None;
                            for _ in 0..900 {
                                let s = *radio.observe();
                                if s.ssid == n.ssid && matches!(s.link, Link::Connected | Link::Failed) {
                                    outcome = Some(s);
                                    break;
                                }
                            }
                            let st = outcome.unwrap_or_else(|| panic!("seed {seed}: join {look} never answered"));
                            if st.link == Link::Failed {
                                assert_eq!(st.error, Error::Timeout, "seed {seed}: the right key and a known network fail only by timeout");
                            }
                            profiles.observe(now, &st) != AutoStep::Join
                        }
                    }
                }
            };
            backoff = auto_backoff(backoff, joined);
            now += backoff * 1_000_000;
            for _ in 0..backoff * 10 {
                radio.observe();
            }
        }
        let faults = radio.faults();
        assert!(joins > 0 && connected_reads > 0, "seed {seed}");
        assert!(faults[3] > 0, "seed {seed}: the link never dropped in {reads} reads");
        assert!(waits > 0, "seed {seed}: never caught the kernel rejoining");
        // A drop that ended `failed` is a join the tool must redo; the tool
        // must have done at least that many, and not many more than the
        // faults account for.
        assert!(joins >= faults[4], "seed {seed}: {joins} joins for {} failed drops", faults[4]);
        assert!(joins <= 2 + faults[2] + faults[4] + no_range, "seed {seed}: {joins} joins, faults {faults:?}, out of range {no_range}");
    }
}

/// `parse_config` over random text: every outcome is `Ok` or a named error.
#[test]
fn config_parser_survives_random_text() {
    let mut x = 0x1234_5678_9abc_def0u64;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let words = ["ssid", "ssid_hex", "psk", "passphrase", "priority", "autoconnect", "bssid", " = ", "=", "\n", "#", "true", "-1", "02:00:00:00:00:01", "6162", "a", " "];
    for _ in 0..20_000 {
        let mut t = std::string::String::new();
        for _ in 0..(next() % 30) {
            match next() % 5 {
                0 => t.push(char::from_u32((next() % 0x80) as u32).unwrap_or('x')),
                1 => t.push_str(&"0".repeat((next() % 70) as usize)),
                // No `passphrase =` with a valid value: PBKDF2 is 4096 rounds.
                _ => t.push_str(words[(next() % words.len() as u64) as usize]),
            }
        }
        if t.contains("passphrase") {
            continue;
        }
        if let Ok(n) = parse_config("x", &t) {
            assert!(!n.ssid.is_empty());
            assert_eq!(parse_config("x", &n.to_config()).as_ref(), Ok(&n), "{t:?}");
        }
    }
}

#[test]
fn re_adding_keeps_priority_and_autoconnect() {
    let mut old = net("home", b"home-ssid", true, 7);
    old.autoconnect = false;
    old.bssid = Some([2, 0, 0, 0, 0, 1]);
    let new = net("home", b"home-ssid", true, 0);
    let r = replacing(new.clone(), Some(&old));
    assert_eq!((r.priority, r.autoconnect, r.bssid), (7, false, Some([2, 0, 0, 0, 0, 1])));
    assert_eq!(r.psk, new.psk);
    // A different SSID drops the pin: it named another network's access point.
    let moved = replacing(net("home", b"new-ssid", true, 0), Some(&old));
    assert_eq!((moved.priority, moved.bssid), (7, None));
    assert_eq!(replacing(new.clone(), None), new);
}

#[test]
fn scan_marks_only_joinable_networks_with_a_star() {
    let known = [net("home", b"home", true, 0), net("cafe", b"cafe", false, 0)];
    assert_eq!(scan_mark(&known, &bss(b"home", 1, -50, Security::Wpa2Psk)), '*');
    assert_eq!(scan_mark(&known, &bss(b"cafe", 2, -50, Security::Open)), '*');
    // Known SSID, wrong security: `wifi connect` would fail.
    assert_eq!(scan_mark(&known, &bss(b"home", 3, -50, Security::Open)), '!');
    assert_eq!(scan_mark(&known, &bss(b"cafe", 4, -50, Security::Wpa2Psk)), '!');
    assert_eq!(scan_mark(&known, &bss(b"other", 5, -50, Security::Open)), ' ');
}

#[test]
fn file_names_from_ssids() {
    // Already a safe name: kept as is, so `wifi add -i` for "home" still writes /etc/wifi/home.
    assert_eq!(name_for_ssid(b"home"), "home");
    assert_eq!(name_for_ssid(b"Cafe-5G"), "Cafe-5G");
    // Spaces, symbols, UTF-8, bytes that are not text: always a valid name, never empty.
    for ssid in [&b"My Home WiFi!"[..], "Café ☕".as_bytes(), "家のWiFi".as_bytes(), "家".as_bytes(), b"\xff\xfe", b"../../etc", b".hidden", &[b'a'; 32]] {
        let n = name_for_ssid(ssid);
        assert!(valid_name(&n), "{n:?} for {ssid:?}");
        assert_eq!(n, name_for_ssid(ssid), "stable");
    }
    assert!(name_for_ssid(b"My Home WiFi!").starts_with("My-Home-WiFi-"));
    assert!(name_for_ssid("家".as_bytes()).starts_with("net-"));
    // Names that slug alike stay apart.
    assert_ne!(name_for_ssid("Café".as_bytes()), name_for_ssid(b"Caf"));
    assert_ne!(name_for_ssid("家".as_bytes()), name_for_ssid("宿".as_bytes()));
}

#[test]
fn utf8_ssids_print_as_written() {
    assert_eq!(printable_ssid(&Ssid::new("Café ☕".as_bytes()).unwrap()), "Café ☕");
    assert_eq!(printable_ssid(&Ssid::new(b"a\xffb").unwrap()), "a\\xffb");
    assert_eq!(printable_ssid(&Ssid::new("a\u{85}b".as_bytes()).unwrap()), "a\\xc2\\x85b");
}

#[test]
fn utf8_ssid_survives_the_config_file() {
    let n = crate::Network { name: name_for_ssid("家のWiFi".as_bytes()), ssid: Ssid::new("家のWiFi".as_bytes()).unwrap(), psk: None, priority: 0, autoconnect: true, bssid: None, prefer_5ghz: true };
    assert_eq!(parse_config(&n.name, &n.to_config()), Ok(n));
}

#[test]
fn terminal_failure_after_a_driver_retry_allows_another_profile() {
    let first = net("first", b"home", true, 10);
    let second = net("second", b"guest", true, 0);
    let scan = [
        bss(b"home", 1, -50, Security::Wpa2Psk),
        bss(b"guest", 2, -30, Security::Wpa2Psk),
    ];
    let mut policy = AutoProfiles::default();
    let mut s = Status::no_radio(IfName::new(b"wlan0").unwrap());
    s.radio = "mt7925";
    s.start_connect(first.ssid);
    policy.submitted(first.clone(), s.connects);
    s.link = Link::Failed;
    s.error = Error::Timeout;
    s.retry_pending = Some(true);
    assert_eq!(policy.observe(1, &s), AutoStep::Wait);
    assert_eq!(policy.observe(120_000_000, &s), AutoStep::Wait);
    s.link = Link::Associating;
    assert_eq!(policy.observe(121_000_000, &s), AutoStep::Wait);
    s.link = Link::Failed;
    s.retry_pending = Some(false);
    s.error = Error::AuthFailed;
    let now = 122_000_000;
    assert_eq!(policy.observe(now, &s), AutoStep::Join);
    let mut profiles = std::vec![first.clone()];
    policy.retain_eligible(now, &mut profiles);
    assert!(profiles.is_empty());
    let mut profiles = std::vec![first.clone(), second.clone()];
    policy.retain_eligible(now, &mut profiles);
    assert_eq!(choose(&profiles, &scan).unwrap().0, &second);
    let mut edited = first.clone();
    edited.psk = Some([2; 32]);
    let mut profiles = std::vec![edited.clone(), second.clone()];
    policy.retain_eligible(now, &mut profiles);
    assert_eq!(choose(&profiles, &scan).unwrap().0, &edited);

    policy.submitted(first.clone(), s.connects);
    policy.observe(now, &s);
    let mut profiles = std::vec![first, second];
    policy.retain_eligible(now + 60_000_000, &mut profiles);
    assert_eq!(choose(&profiles, &scan).unwrap().0.name, "first");
}

#[test]
fn a_manual_join_is_not_charged_to_the_old_auto_profile() {
    let auto = net("auto", b"home", true, 10);
    let mut policy = AutoProfiles::default();
    let mut s = Status::no_radio(IfName::new(b"wlan0").unwrap());
    s.start_connect(auto.ssid);
    policy.submitted(auto.clone(), s.connects);
    s.start_connect(auto.ssid);
    s.link = Link::Failed;
    s.error = Error::AuthFailed;
    assert_eq!(policy.observe(0, &s), AutoStep::Join);
    let mut profiles = std::vec![auto];
    policy.retain_eligible(0, &mut profiles);
    assert_eq!(profiles.len(), 1);
}

#[test]
fn old_mt7925_wait_is_bounded_and_other_backends_keep_their_policy() {
    let mut s = Status::no_radio(IfName::new(b"wlan0").unwrap());
    s.link = Link::Failed;
    s.error = Error::NotFound;
    let mut policy = AutoProfiles::default();
    s.radio = "mt7925";
    assert_eq!(policy.observe(100, &s), AutoStep::Wait);
    assert_eq!(policy.observe(35_000_100, &s), AutoStep::Join);
    for radio in ["sim", "rtw89"] {
        s.radio = radio;
        assert_eq!(policy.observe(100, &s), AutoStep::Join);
        s.retry_pending = Some(true);
        assert_eq!(policy.observe(100, &s), AutoStep::Wait);
        s.retry_pending = None;
    }
}

/// yoga7 boot 54: joined a neighbour's network, lost it, and the kernel then
/// retried it (`not-found`) for ~15 minutes while the home network was in every
/// scan. After the grace, `wifi auto` moves to the home network; a network the
/// scan does show, or one being retried for under the grace, is left alone.
#[test]
fn switch_from_a_network_the_scans_do_not_show() {
    use crate::SWITCH_GRACE_US;
    let known = [net("home", b"Onyxia", true, 0), net("gana", b"Gana", true, 0)];
    let mut s = Status::no_radio(IfName::new(b"wlan0").unwrap());
    s.radio = "mt7925";
    s.link = Link::Failed;
    s.error = Error::NotFound;
    s.retry_pending = Some(true);
    s.ssid = Ssid::new(b"Gana").unwrap();
    s.bss[0] = bss(b"Onyxia", 1, -60, Security::Wpa2Psk);
    s.nbss = 1;
    let mut p = AutoProfiles::default();
    assert!(p.switch_target(1_000, &s, &known).is_none(), "first miss: within the grace");
    assert!(p.switch_target(1_000 + SWITCH_GRACE_US - 1, &s, &known).is_none());
    let (n, b) = p.switch_target(1_000 + SWITCH_GRACE_US, &s, &known).expect("grace over: switch");
    assert_eq!((n.name.as_str(), b.ssid), ("home", Ssid::new(b"Onyxia").unwrap()));

    // The chased network reappears in the scan: keep chasing it.
    let mut p = AutoProfiles::default();
    s.bss[1] = bss(b"Gana", 2, -40, Security::Wpa2Psk);
    s.nbss = 2;
    p.switch_target(0, &s, &known);
    assert!(p.switch_target(SWITCH_GRACE_US * 2, &s, &known).is_none(), "the best choice is the one being retried");

    // Not a not-found retry (a timeout, or joined): no switch, and the clock resets.
    let mut p = AutoProfiles::default();
    s.nbss = 1;
    p.switch_target(0, &s, &known);
    s.error = Error::Timeout;
    assert!(p.switch_target(SWITCH_GRACE_US, &s, &known).is_none());
    s.error = Error::NotFound;
    assert!(p.switch_target(SWITCH_GRACE_US + 1, &s, &known).is_none(), "the grace restarts");

    // Nothing known in the scan: nothing to switch to.
    let mut p = AutoProfiles::default();
    s.nbss = 0;
    p.switch_target(0, &s, &known);
    assert!(p.switch_target(SWITCH_GRACE_US, &s, &known).is_none());
}

#[test]
fn last_network_is_tried_first_only_if_still_known_and_autoconnect() {
    use crate::last_choice;
    let mut off = net("cafe", b"Cafe", true, 0);
    off.autoconnect = false;
    let known = [net("home", b"Onyxia", true, 0), off];
    assert_eq!(last_choice(&known, "home\n").map(|n| n.name.as_str()), Some("home"));
    assert!(last_choice(&known, "cafe").is_none(), "autoconnect = false");
    assert!(last_choice(&known, "gone").is_none(), "forgotten since");
}

#[test]
fn submitting_a_profile_restarts_its_missing_network_grace() {
    let known = [net("home", b"Onyxia", true, 0), net("gana", b"Gana", true, 0)];
    let mut s = Status::no_radio(IfName::new(b"wlan0").unwrap());
    s.link = Link::Failed;
    s.error = Error::NotFound;
    s.retry_pending = Some(true);
    s.ssid = known[0].ssid;
    let mut p = AutoProfiles::default();
    // No alternative in this scan: the old timer remains armed.
    assert!(p.switch_target(0, &s, &known).is_none());
    // A manual command or a newly submitted profile must get its own grace,
    // even when the manager never observed an intermediate associating state.
    p.submitted(known[1].clone(), Some(2));
    s.ssid = known[1].ssid;
    s.bss[0] = bss(b"Onyxia", 1, -60, Security::Wpa2Psk);
    s.nbss = 1;
    let now = crate::SWITCH_GRACE_US * 2;
    assert!(p.switch_target(now, &s, &known).is_none());
    assert!(p.switch_target(now + crate::SWITCH_GRACE_US, &s, &known).is_some());
}


#[test]
fn missing_network_grace_follows_observed_command_identity() {
    let known = [net("home", b"Onyxia", true, 0), net("gana", b"Gana", true, 0)];
    for new_ssid in [known[0].ssid, known[1].ssid] {
        let mut s = Status::no_radio(IfName::new(b"wlan0").unwrap());
        s.link = Link::Failed;
        s.error = Error::NotFound;
        s.retry_pending = Some(true);
        s.ssid = known[1].ssid;
        s.connects = Some(1);
        let mut p = AutoProfiles::default();
        assert!(p.switch_target(0, &s, &known).is_none());
        // A manual connect finishes between two manager observations. The
        // intermediate associating state is never sampled, even for the same SSID.
        s.ssid = new_ssid;
        s.connects = Some(2);
        s.bss[0] = if new_ssid == known[0].ssid {
            bss(b"Gana", 1, -60, Security::Wpa2Psk)
        } else {
            bss(b"Onyxia", 1, -60, Security::Wpa2Psk)
        };
        s.nbss = 1;
        let now = crate::SWITCH_GRACE_US * 2;
        assert!(p.switch_target(now, &s, &known).is_none(), "new command gets a full grace");
        assert!(p.switch_target(now + crate::SWITCH_GRACE_US, &s, &known).is_some());
    }
}
