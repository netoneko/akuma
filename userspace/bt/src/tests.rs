// SPDX-License-Identifier: BSD-2-Clause
use std::string::String;
use std::vec::Vec;
use core::fmt::Write;

use crate::bond::{self, Bond};
use crate::ctl::{self, Request};
use crate::pcm::{Convert, parse_wav};
use crate::text::{self, AddrText, Kind, Name};

#[test]
fn addresses_print_in_the_reverse_of_wire_order() {
    let a = text::parse_addr("00:1B:66:aa:Bb:CC").unwrap();
    assert_eq!(a, [0xcc, 0xbb, 0xaa, 0x66, 0x1b, 0x00]);
    let mut s = String::new();
    write!(s, "{}", AddrText(a)).unwrap();
    assert_eq!(s, "00:1B:66:AA:BB:CC");
    assert!(text::parse_addr("00-1B-66-AA-BB-CC").is_some());
    for bad in ["", "00:1B:66:AA:BB", "00:1B:66:AA:BB:CG", "001B66AABBCC0000:", "00:1B:66:AA:BB:CC:"] {
        assert_eq!(text::parse_addr(bad), None, "{bad}");
    }
}

#[test]
fn class_of_device_picks_out_headphones() {
    // Audio/Video, Headphones, with the Audio and Rendering service bits.
    assert_eq!(text::kind(0x24_04_18), Kind::Headphones);
    // Wearable headset, hands-free.
    assert_eq!(text::kind(0x20_04_04), Kind::Headphones);
    assert_eq!(text::kind(0x20_04_08), Kind::Headphones);
    // Loudspeaker, portable audio.
    assert_eq!(text::kind(0x24_04_14), Kind::Speaker);
    assert_eq!(text::kind(0x24_04_1c), Kind::Speaker);
    // A phone, a laptop.
    assert_eq!(text::kind(0x5a_02_0c), Kind::Other);
    assert_eq!(text::kind(0x20_01_0c), Kind::Other);
}

#[test]
fn device_names_become_file_names() {
    let mut n = Name::default();
    let a = [1, 2, 3, 4, 5, 6];
    text::name_for(Some("WH-1000XM4"), a, &mut n);
    assert_eq!(n.as_str(), "WH-1000XM4");
    text::name_for(Some("Jo's  Buds!"), a, &mut n);
    assert_eq!(n.as_str(), "Jo-s-Buds");
    text::name_for(Some(".hidden"), a, &mut n);
    assert_eq!(n.as_str(), "hidden");
    text::name_for(Some("éé"), a, &mut n);
    assert_eq!(n.as_str(), "bt-060504030201");
    text::name_for(None, a, &mut n);
    assert!(text::valid_name(n.as_str()));
    assert!(!text::valid_name(".last"));
    assert!(!text::valid_name("a/b"));
    assert!(!text::valid_name(""));
}

#[test]
fn bond_files_round_trip_and_never_lose_the_key() {
    let b = Bond { addr: [1, 2, 3, 4, 5, 6], key: core::array::from_fn(|i| i as u8 * 17), key_type: Some(4), autoconnect: false };
    let mut s = String::new();
    bond::format(&b, &mut s).unwrap();
    assert_eq!(s, "addr = 06:05:04:03:02:01\nkey = 00112233445566778899aabbccddeeff\ntype = 4\nautoconnect = false\n");
    assert_eq!(bond::parse(&s), Some(b));
    let on = Bond { autoconnect: true, key_type: None, ..b };
    let mut s = String::new();
    bond::format(&on, &mut s).unwrap();
    assert!(!s.contains("autoconnect"));
    assert_eq!(bond::parse(&s), Some(on));
    assert_eq!(bond::parse("addr = 06:05:04:03:02:01\n"), None);
    assert_eq!(bond::parse("key = 00112233445566778899aabbccddeeff\n"), None);
    assert_eq!(bond::parse("# c\naddr=06:05:04:03:02:01\nkey=00112233445566778899aabbccddee\n"), None);
}

#[test]
fn control_requests_parse_strictly() {
    assert_eq!(ctl::parse("status"), Some(Request::Status));
    assert_eq!(ctl::parse("scan"), Some(Request::Scan { secs: 10 }));
    assert_eq!(ctl::parse("scan 60"), Some(Request::Scan { secs: 60 }));
    assert_eq!(ctl::parse("scan 61"), None);
    assert_eq!(ctl::parse("scan 9"), None);
    assert_eq!(
        ctl::parse("pair 00:1B:66:AA:BB:CC buds"),
        Some(Request::Pair { addr: [0xcc, 0xbb, 0xaa, 0x66, 0x1b, 0], name: "buds" })
    );
    assert_eq!(ctl::parse("pair 00:1B:66:AA:BB:CC"), None);
    assert_eq!(ctl::parse("connect 00:1B:66:AA:BB:CC"), Some(Request::Connect { addr: [0xcc, 0xbb, 0xaa, 0x66, 0x1b, 0] }));
    assert_eq!(ctl::parse("play 44100 2"), Some(Request::Play { rate: 44100, channels: 2 }));
    assert_eq!(ctl::parse("play 44100 3"), None);
    assert_eq!(ctl::parse("play 4000 2"), None);
    assert_eq!(ctl::parse("status now"), None);
    assert_eq!(ctl::parse("reboot"), None);
    assert!(ctl::is_final("ok") && ctl::is_final("error no controller") && !ctl::is_final("found x"));
}

fn wav(rate: u32, ch: u16, bits: u16, extra: &[u8]) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"RIFF\0\0\0\0WAVE");
    v.extend_from_slice(extra);
    v.extend_from_slice(b"fmt \x10\0\0\0");
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&ch.to_le_bytes());
    v.extend_from_slice(&rate.to_le_bytes());
    v.extend_from_slice(&(rate * u32::from(ch) * 2).to_le_bytes());
    v.extend_from_slice(&(ch * 2).to_le_bytes());
    v.extend_from_slice(&bits.to_le_bytes());
    v.extend_from_slice(b"data\x08\0\0\0");
    v
}

#[test]
fn wav_headers() {
    let w = parse_wav(&wav(44100, 2, 16, &[])).unwrap();
    assert_eq!((w.rate, w.channels, w.data_at, w.data_len), (44100, 2, 44, 8));
    // A LIST chunk (odd length, padded) before fmt is skipped.
    let w = parse_wav(&wav(48000, 1, 16, b"LIST\x03\0\0\0abc\0")).unwrap();
    assert_eq!((w.rate, w.channels, w.data_at), (48000, 1, 56));
    assert_eq!(parse_wav(&wav(44100, 2, 24, &[])), Err("not 16-bit"));
    assert_eq!(parse_wav(&wav(44100, 6, 16, &[])), Err("not mono or stereo"));
    assert_eq!(parse_wav(b"RIFX0000WAVE"), Err("not a WAV file"));
}

fn bytes(samples: &[i16]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

#[test]
fn same_format_passes_through() {
    let mut c = Convert::new(44100, 2, 44100, 2);
    let input = bytes(&[1, 2, 3, 4, 5, 6, 7, 8]);
    let mut out = [0i16; 16];
    let (used, n) = c.run(&input, &mut out);
    assert_eq!(used, input.len());
    // The last frame is held until the next one arrives.
    assert_eq!(&out[..n], &[1, 2, 3, 4, 5, 6]);
    let (_, n) = c.run(&bytes(&[9, 10]), &mut out);
    assert_eq!(&out[..n], &[7, 8]);
}

#[test]
fn mono_is_duplicated_and_stereo_averaged() {
    let mut c = Convert::new(8000, 1, 8000, 2);
    let mut out = [0i16; 8];
    let (_, n) = c.run(&bytes(&[100, 200, 300]), &mut out);
    assert_eq!(&out[..n], &[100, 100, 200, 200]);
    let mut c = Convert::new(8000, 2, 8000, 1);
    let (_, n) = c.run(&bytes(&[100, 300, -50, 50, 0, 0]), &mut out);
    assert_eq!(&out[..n], &[200, 0]);
}

#[test]
fn rate_conversion_keeps_the_duration() {
    // One second of 48 kHz becomes about one second of 44.1 kHz.
    let input: Vec<i16> = (0..48_000).map(|i| (i % 1000) as i16).collect();
    let input = bytes(&input);
    let mut c = Convert::new(48_000, 1, 44_100, 1);
    let mut out = std::vec![0i16; 50_000];
    let mut total = 0;
    let mut at = 0;
    while at < input.len() {
        let end = (at + 4096).min(input.len());
        let (used, n) = c.run(&input[at..end], &mut out[total..]);
        at += used;
        total += n;
        if used == 0 {
            break;
        }
    }
    assert!((44_090..=44_100).contains(&total), "{total}");
    // Upsampling interpolates between neighbours.
    let mut c = Convert::new(1, 1, 2, 1);
    let mut out = [0i16; 8];
    let (_, n) = c.run(&bytes(&[0, 100, 200]), &mut out);
    assert_eq!(&out[..n], &[0, 50, 100, 150]);
}

#[test]
fn a_full_output_buffer_stops_without_losing_input() {
    let mut c = Convert::new(8000, 1, 8000, 1);
    let input = bytes(&[1, 2, 3, 4, 5]);
    let mut out = [0i16; 2];
    let (used, n) = c.run(&input, &mut out);
    assert_eq!(n, 2);
    let mut rest = [0i16; 8];
    let (used2, n2) = c.run(&input[used..], &mut rest);
    assert_eq!(used + used2, input.len());
    assert_eq!(&rest[..n2], &[3, 4]);
}

// ---------------------------------------------------------------- the session, against a scripted controller

use crate::headset::{Headset, Notice, PCM_SAMPLES};
use crate::sim::{self, Sim};
use bt_core::Instant;
use std::boxed::Box;

struct Rig {
    hs: Headset,
    sim: Sim,
    t: u64,
    notices: Vec<Notice>,
}

impl Rig {
    fn new(sim: Sim) -> Self {
        let pcm: &'static mut [i16] = Box::leak(std::vec![0i16; PCM_SAMPLES].into_boxed_slice());
        let hs = Headset::new("Akuma", pcm, Instant::from_micros(0)).unwrap();
        let mut r = Self { hs, sim, t: 0, notices: Vec::new() };
        assert!(r.run(2_000, |r| r.hs.ready()), "controller never became ready: {:?}", r.notices);
        r
    }

    fn now(&self) -> Instant {
        Instant::from_micros(self.t)
    }

    /// Advance in 1 ms steps for up to `ms`, until `done`.
    fn run(&mut self, ms: u64, done: impl Fn(&Self) -> bool) -> bool {
        for _ in 0..ms {
            let now = self.now();
            if let Some(d) = self.hs.next_deadline()
                && Instant::reached(now, d)
            {
                self.hs.handle_timeout(now);
            }
            let sim = &mut self.sim;
            self.hs.step(now, &mut |p| sim.feed(p));
            while let Some(e) = self.sim.to_host.pop_front() {
                self.hs.ingest(now, &e);
            }
            while let Some(n) = self.hs.poll_notice() {
                self.notices.push(n);
            }
            if done(self) {
                return true;
            }
            self.t += 1_000;
        }
        false
    }

    fn saw(&self, f: impl Fn(&Notice) -> bool) -> bool {
        self.notices.iter().any(f)
    }
}

#[test]
fn the_controller_comes_up_with_its_address() {
    let r = Rig::new(Sim::default());
    assert!(r.saw(|n| *n == Notice::Ready { addr: sim::LOCAL }));
    // Connectable only, never discoverable: Write_Scan_Enable(Page).
    assert_eq!(r.sim.sent(0x0c1a).map(|p| p[0]), Some(0x02));
}

#[test]
fn new_headphones_pair_with_just_works_then_get_an_encrypted_link_and_a_stream_attempt() {
    let mut r = Rig::new(Sim::default());
    let now = r.now();
    r.hs.connect(now, sim::PEER);
    assert!(r.run(5_000, |r| r.saw(|n| matches!(n, Notice::Secure { .. }))), "{:?}", r.notices);
    assert_eq!(r.sim.sent(0x0405).map(|p| p[..6].to_vec()), Some(sim::PEER.to_vec()));
    // No key yet: a negative reply, then SSP, then the key to save.
    assert!(r.sim.sent(0x040c).is_some());
    assert!(r.saw(|n| *n == Notice::Paired { addr: sim::PEER, key: sim::PEER_KEY, key_type: 0x04 }));
    assert!(r.sim.sent(0x0413).is_some(), "encryption was never turned on");
    // After the grace period we open the stream's control path ourselves:
    // SDP for the Audio Sink record, or AVDTP directly.
    assert!(r.run(3_000, |r| !r.sim.l2cap_connect_psms().is_empty()), "no L2CAP connection: {:?}", r.notices);
    let psms = r.sim.l2cap_connect_psms();
    assert!(psms[0] == 0x0001 || psms[0] == 0x0019, "{psms:?}");
}

#[test]
fn a_stored_bond_answers_the_link_key_request() {
    let mut r = Rig::new(Sim::default());
    // As saved from a Just Works pairing: an unauthenticated P-192 key.
    r.hs.add_bond(sim::PEER, [0x11; 16], Some(0x04));
    let now = r.now();
    r.hs.connect(now, sim::PEER);
    assert!(r.run(5_000, |r| r.saw(|n| matches!(n, Notice::Secure { .. }))), "{:?}", r.notices);
    let reply = r.sim.sent(0x040b).expect("Link_Key_Request_Reply");
    assert_eq!(&reply[..6], &sim::PEER);
    assert_eq!(&reply[6..22], &[0x11; 16]);
    assert!(!r.saw(|n| matches!(n, Notice::Paired { .. })));
}

#[test]
fn a_refused_key_is_reported() {
    let mut r = Rig::new(Sim { peer_rejects_key: true, ..Sim::default() });
    r.hs.add_bond(sim::PEER, [0x11; 16], Some(0x04));
    let now = r.now();
    r.hs.connect(now, sim::PEER);
    assert!(r.run(5_000, |r| r.saw(|n| *n == Notice::KeyRejected { addr: sim::PEER })), "{:?}", r.notices);
}

#[test]
fn absent_headphones_are_paged_again_later() {
    let mut r = Rig::new(Sim { peer_absent: true, ..Sim::default() });
    let now = r.now();
    r.hs.connect(now, sim::PEER);
    assert!(r.run(1_000, |r| r.saw(|n| matches!(n, Notice::ConnectFailed { status: 0x04, .. }))));
    let pages = |r: &Rig| r.sim.commands.iter().filter(|(o, _)| *o == 0x0405).count();
    assert_eq!(pages(&r), 1);
    // Not hammered: nothing within 5 s, another page within 15 s.
    assert!(!r.run(5_000, |r| pages(r) > 1));
    assert!(r.run(10_000, |r| pages(r) > 1));
    // `disconnect` stops it.
    let now = r.now();
    r.hs.disconnect(now);
    let before = pages(&r);
    r.run(70_000, |_| false);
    assert_eq!(pages(&r), before);
}

#[test]
fn only_paired_headphones_may_connect_to_us() {
    let mut r = Rig::new(Sim::default());
    r.sim.inbound(sim::PEER);
    assert!(r.run(100, |r| r.sim.sent(0x040a).is_some()), "a stranger was not rejected");
    assert!(r.sim.sent(0x0409).is_none());

    let mut r = Rig::new(Sim::default());
    r.hs.add_bond(sim::PEER, [0x11; 16], Some(0x04));
    r.sim.inbound(sim::PEER);
    assert!(r.run(100, |r| r.saw(|n| *n == Notice::Connected { addr: sim::PEER })), "{:?}", r.notices);
    // Accepted as central: the source owns the piconet.
    assert_eq!(r.sim.sent(0x0409).map(|p| p[6]), Some(0x00));
}

#[test]
fn a_scan_reports_headphones() {
    let mut r = Rig::new(Sim::default());
    r.hs.scan(10);
    assert!(r.run(1_000, |r| r.saw(|n| *n == Notice::ScanDone)), "{:?}", r.notices);
    let found = r.notices.iter().find_map(|n| match n {
        Notice::Found { addr, cod, rssi, .. } => Some((*addr, *cod, *rssi)),
        _ => None,
    });
    let (addr, cod, rssi) = found.expect("no device found");
    assert_eq!(addr, sim::PEER);
    assert_eq!(text::kind(cod), Kind::Headphones);
    assert_eq!(rssi, Some(-64));
    // Inquiry length: 10 s in 1.28 s units, rounded up.
    assert_eq!(r.sim.sent(0x0401).map(|p| p[3]), Some(8));
}

// ---------------------------------------------------------------- end to end: headphones on the other side

use crate::air::{self, Air, Phones};

struct Duo {
    hs: Headset,
    phones: Phones,
    air: Air,
    t: u64,
    notices: Vec<Notice>,
    /// Phase of the 440 Hz tone fed to the encoder, in samples.
    tone_at: u64,
}

impl Duo {
    fn new() -> Self {
        let pcm: &'static mut [i16] = Box::leak(std::vec![0i16; PCM_SAMPLES].into_boxed_slice());
        let hs = Headset::new("Akuma", pcm, Instant::from_micros(0)).unwrap();
        let phones = Phones::new(Instant::from_micros(0));
        let mut d = Self { hs, phones, air: Air::default(), t: 0, notices: Vec::new(), tone_at: 0 };
        assert!(d.run(2_000, |d| d.hs.ready()), "{:?}", d.notices);
        d
    }

    /// A square-ish tone, so the sink's decoded PCM is clearly not silence.
    fn feed(&mut self) {
        let (frames, frame) = self.hs.pcm_wanted();
        if frames == 0 {
            return;
        }
        let ch = self.hs.format().map_or(2, |(_, c)| c as usize);
        let mut buf = std::vec![0i16; frames * frame];
        for f in buf.chunks_mut(ch) {
            let v = if (self.tone_at / 50).is_multiple_of(2) { 6000 } else { -6000 };
            f.fill(v);
            self.tone_at += 1;
        }
        self.hs.write_pcm(&buf);
    }

    fn run(&mut self, ms: u64, done: impl Fn(&Self) -> bool) -> bool {
        for _ in 0..ms {
            let now = Instant::from_micros(self.t);
            if let Some(d) = self.hs.next_deadline()
                && Instant::reached(now, d)
            {
                self.hs.handle_timeout(now);
            }
            if let Some(d) = self.phones.deadline()
                && Instant::reached(now, d)
            {
                self.phones.timeout(now);
            }
            self.feed();
            let air = &mut self.air;
            self.hs.step(now, &mut |p| air.feed(0, p));
            self.phones.step(now, &mut |p| air.feed(1, p));
            for _ in 0..4 {
                while let Some(e) = self.air.side[0].to_host.pop_front() {
                    self.hs.ingest(now, &e);
                }
                while let Some(e) = self.air.side[1].to_host.pop_front() {
                    self.phones.ingest(now, &e);
                }
            }
            while let Some(n) = self.hs.poll_notice() {
                self.notices.push(n);
            }
            if done(self) {
                return true;
            }
            self.t += 1_000;
        }
        false
    }

    fn saw(&self, f: impl Fn(&Notice) -> bool) -> bool {
        self.notices.iter().any(f)
    }
}

fn loud(pcm: &[i16]) -> usize {
    pcm.iter().filter(|s| s.unsigned_abs() > 1000).count()
}

#[test]
fn headphones_pair_stream_and_play_what_we_send() {
    let mut d = Duo::new();
    let now = Instant::from_micros(d.t);
    d.hs.connect(now, air::ADDRS[1]);
    assert!(
        d.run(15_000, |d| d.saw(|n| matches!(n, Notice::Streaming { .. }))),
        "no stream: ours {:?}\nphones {:?}",
        d.notices,
        d.phones.events
    );
    assert!(d.saw(|n| matches!(n, Notice::Paired { addr, .. } if *addr == air::ADDRS[1])));
    let Some(Notice::Streaming { rate, channels, .. }) = d.notices.iter().find(|n| matches!(n, Notice::Streaming { .. })).cloned()
    else {
        unreachable!()
    };
    assert_eq!((rate, channels), (44_100, 2));
    // Two seconds of audio reach the headphones' decoder, and it is the tone,
    // not silence. Real time paces the encoder, so ~2 s of simulated time.
    let start = d.phones.pcm.len();
    assert!(d.run(3_000, |d| d.phones.pcm.len() - start >= 2 * 44_100 * 2), "decoded only {} samples", d.phones.pcm.len() - start);
    let got = &d.phones.pcm[start..];
    assert!(loud(got) > got.len() / 2, "the decoded audio is mostly silence");
    // Pacing: not much more than real time was produced.
    assert!(got.len() <= 3 * 44_100 * 2 + 8192, "{} samples in ~2 s", got.len());
}

#[test]
fn paired_headphones_come_back_without_pairing_again() {
    let mut d = Duo::new();
    let now = Instant::from_micros(d.t);
    d.hs.connect(now, air::ADDRS[1]);
    assert!(d.run(15_000, |d| d.saw(|n| matches!(n, Notice::Streaming { .. }))), "{:?}", d.notices);
    let (key, key_type) = d
        .notices
        .iter()
        .find_map(|n| match n {
            Notice::Paired { key, key_type, .. } => Some((*key, *key_type)),
            _ => None,
        })
        .unwrap();

    // `bt auto` restarts: a fresh session that only has the saved bond.
    let pcm: &'static mut [i16] = Box::leak(std::vec![0i16; PCM_SAMPLES].into_boxed_slice());
    let now = Instant::from_micros(d.t);
    let now_ = now;
    d.air.side[0].to_host.clear();
    let a = &mut d.air;
    a.feed(0, &[1, 0x06, 0x04, 0x03, 0x42, 0x00, 0x13]); // drop the old link
    d.air.side[0].to_host.clear();
    d.hs = Headset::new("Akuma", pcm, now_).unwrap();
    d.notices.clear();
    assert!(d.run(2_000, |d| d.hs.ready()));
    d.hs.add_bond(air::ADDRS[1], key, Some(key_type));
    let now = Instant::from_micros(d.t);
    d.hs.connect(now, air::ADDRS[1]);
    assert!(d.run(15_000, |d| d.saw(|n| matches!(n, Notice::Streaming { .. }))), "{:?}", d.notices);
    assert!(!d.saw(|n| matches!(n, Notice::Paired { .. })), "paired again: {:?}", d.notices);
    let lk = d.air.side[0].commands.iter().find(|(o, _)| *o == 0x040b).expect("no Link_Key_Request_Reply");
    assert_eq!(&lk.1[6..22], &key);
}
