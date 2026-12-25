use std::vec;
use std::vec::Vec;

use crate::aml::{Region, find_region};
use crate::ec::{BLOCK_LEN, Reading, State};
use crate::render::{Source, render};
use crate::sim;

/// The block read from the laptop on battery (docs §5.8): 13028 mV, remaining
/// 5294, full 5442, design 5700, RSOC 97 %, status 0b00000110 (no AC, battery
/// in, BTST 1), power 6983 mW.
fn measured() -> [u8; BLOCK_LEN] {
    let mut b = [0u8; BLOCK_LEN];
    b[0x00] = 0b0000_0110;
    b[0x04..0x06].copy_from_slice(&5700u16.to_le_bytes());
    b[0x06..0x08].copy_from_slice(&11_310u16.to_le_bytes());
    b[0x08..0x0A].copy_from_slice(&5442u16.to_le_bytes());
    // 6983 mW / 13.028 V = 536 mA
    b[0x0C..0x0E].copy_from_slice(&536u16.to_le_bytes());
    b[0x0E..0x10].copy_from_slice(&5294u16.to_le_bytes());
    b[0x10..0x12].copy_from_slice(&13_028u16.to_le_bytes());
    b[0x12] = 97;
    b
}

#[test]
fn decodes_the_measured_block() {
    let r = Reading::decode(&measured());
    assert!(!r.ac);
    assert!(r.battery_present);
    assert_eq!(r.state, State::Discharging);
    assert_eq!(r.remaining_mwh, 52_940);
    assert_eq!(r.full_mwh, 54_420);
    assert_eq!(r.design_mwh, 57_000);
    assert_eq!(r.voltage_mv, 13_028);
    assert_eq!(r.percent(), 97);
    assert_eq!(r.power_mw(), 6_983);
    assert!(r.validate());
    // 52.94 Wh at 6.983 W ≈ 7 h 34 min
    assert_eq!(r.minutes(), Some(454));
}

#[test]
fn garbage_is_not_a_battery() {
    for fill in [0x00u8, 0xFF] {
        let r = Reading::decode(&[fill; BLOCK_LEN]);
        assert!(!r.validate(), "fill {fill:#x}");
        let mut out = [0u8; 512];
        let n = render(&mut out, Source::Ec, Some(&[fill; BLOCK_LEN]), None);
        let s = core::str::from_utf8(&out[..n]).unwrap();
        assert!(s.contains("valid=0"), "{s}");
        assert!(!s.contains("percent="), "garbage shown as a charge: {s}");
    }
}

#[test]
fn unknown_btst_is_not_guessed() {
    let mut b = measured();
    b[0] = 0b0011_1111; // AC, battery, BTST = 15
    let r = Reading::decode(&b);
    assert_eq!(r.state, State::Unknown);
    assert_eq!(r.btst, 15);
    assert_eq!(r.minutes(), None);
}

#[test]
fn ac_with_idle_btst_is_not_charging() {
    let mut b = measured();
    b[0] = 0b0000_0011;
    assert_eq!(Reading::decode(&b).state, State::NotCharging);
}

#[test]
fn render_matches_the_documented_shape() {
    let mut out = [0u8; 512];
    let n = render(&mut out, Source::Ec, Some(&measured()), Some(1204));
    let s = core::str::from_utf8(&out[..n]).unwrap();
    for line in [
        "source=ec\n",
        "ac=0\n",
        "battery=1\n",
        "valid=1\n",
        "status=Discharging\n",
        "percent=97\n",
        "voltage_mv=13028\n",
        "power_mw=6983\n",
        "energy_now_mwh=52940\n",
        "minutes=454\n",
        "energy_mwh=1204\n",
        "btst=1\n",
    ] {
        assert!(s.contains(line), "missing {line:?} in:\n{s}");
    }
    assert!(s.contains("ec_raw=06"), "{s}");
}

#[test]
fn render_without_a_meter_has_no_energy_line() {
    let mut out = [0u8; 512];
    let n = render(&mut out, Source::Ec, Some(&measured()), None);
    let s = core::str::from_utf8(&out[..n]).unwrap();
    assert!(s.contains("power_mw=6983"), "{s}");
    assert!(!s.contains("energy_mwh"), "no meter, no line: {s}");
}

#[test]
fn render_with_no_source() {
    let mut out = [0u8; 64];
    let n = render(&mut out, Source::None, None, None);
    assert_eq!(&out[..n], b"source=none\nac=unknown\nbattery=0\n");
}

#[test]
fn render_truncates_instead_of_panicking() {
    let mut out = [0u8; 10];
    let n = render(&mut out, Source::Ec, Some(&measured()), None);
    assert_eq!(n, 10);
}

#[test]
fn kernel_facts_append_after_the_battery_render() {
    let mut out = [0u8; 512];
    let n = render(&mut out, Source::Ec, Some(&measured()), Some(77));
    let m = crate::render::render_kernel_facts(&mut out[n..], 61_234, 40);
    let s = core::str::from_utf8(&out[..n + m]).unwrap();
    assert!(s.contains("idle_ms=61234\n"), "{s}");
    assert!(s.contains("dim=40\n"), "{s}");
    // The facts ride along on a source with no battery, too — a desktop has an
    // idle keyboard and a dim level even with `source=none`.
    let n = render(&mut out, Source::None, None, None);
    let m = crate::render::render_kernel_facts(&mut out[n..], 0, 100);
    assert_eq!(&out[n..n + m], b"idle_ms=0\ndim=100\n");
}

#[test]
fn kernel_facts_into_no_room_write_nothing() {
    // A buffer with nothing left after the battery render: the facts write
    // zero bytes rather than panic, and the file stays valid — truncated,
    // which is the renderer's contract everywhere else too.
    let mut out = [0u8; 0];
    assert_eq!(crate::render::render_kernel_facts(&mut out[..], 5, 100), 0);
}

#[test]
fn sim_cycles_and_decodes() {
    for t in 0..240 {
        let r = Reading::decode(&sim::block(t));
        assert!(r.validate(), "t={t}");
        assert!((40..=100).contains(&r.percent()), "t={t} pct={}", r.percent());
        assert_eq!(r.state, if t % 120 < 60 { State::Discharging } else { State::Charging });
    }
    assert_eq!(Reading::decode(&sim::block(0)).percent(), 100);
    assert_eq!(Reading::decode(&sim::block(59)).percent(), 41);
    assert_eq!(Reading::decode(&sim::block(60)).percent(), 40);
}

// ---- AML ------------------------------------------------------------------

fn decl(name_string: &[u8], space: u8, tail: &[u8]) -> Vec<u8> {
    let mut v = vec![0x5B, 0x80];
    v.extend_from_slice(name_string);
    v.push(space);
    v.extend_from_slice(tail);
    v
}

#[test]
fn finds_a_dword_region() {
    // OperationRegion (ERAM, SystemMemory, 0xFEEC2380, 0x100)
    let d = decl(b"ERAM", 0, &[0x0C, 0x80, 0x23, 0xEC, 0xFE, 0x0B, 0x00, 0x01]);
    let mut buf = vec![0xAAu8; 37];
    buf.extend_from_slice(&d);
    buf.extend_from_slice(&[0x5B, 0x80, 1, 2, 3]);
    assert_eq!(
        find_region(&buf, b"ERAM"),
        Some(Region { space: 0, offset: 0xFEEC_2380, len: 0x100 })
    );
}

#[test]
fn skips_other_names_and_other_spaces() {
    let mut buf = decl(b"ECOR", 3, &[0x0A, 0x00, 0x0B, 0x00, 0x01]);
    buf.extend(decl(b"ERAM", 3, &[0x0C, 1, 2, 3, 4, 0x0A, 8])); // EmbeddedControl, not memory
    assert_eq!(find_region(&buf, b"ERAM"), None);
    buf.extend(decl(b"ERAM", 0, &[0x0C, 0x00, 0x10, 0x00, 0x80, 0x0A, 0x20]));
    assert_eq!(find_region(&buf, b"ERAM").map(|r| r.offset), Some(0x8000_1000));
}

#[test]
fn name_prefixes() {
    // \ERAM, ^ERAM, \_SB_.EC0_.ERAM (multi), and dual
    for ns in [
        &b"\\ERAM"[..],
        &b"^ERAM"[..],
        &b"\\\x2E_SB_ERAM"[..],
        &b"\\\x2F\x03_SB_PCI0ERAM"[..],
    ] {
        let d = decl(ns, 0, &[0x0C, 0x80, 0x23, 0xEC, 0xFE, 0x0A, 0x40]);
        assert_eq!(find_region(&d, b"ERAM").map(|r| r.offset), Some(0xFEEC_2380), "{ns:?}");
    }
}

#[test]
fn qword_and_constants() {
    let d = decl(b"ERAM", 0, &[0x0E, 0, 0, 0, 0, 1, 0, 0, 0, 0x01]);
    assert_eq!(find_region(&d, b"ERAM"), Some(Region { space: 0, offset: 1 << 32, len: 1 }));
}

#[test]
fn truncated_declarations_are_not_regions() {
    let d = decl(b"ERAM", 0, &[0x0C, 0x80, 0x23]);
    assert_eq!(find_region(&d, b"ERAM"), None);
    assert_eq!(find_region(&[0x5B], b"ERAM"), None);
    assert_eq!(find_region(&[], b"ERAM"), None);
    // a computed offset (e.g. a name reference) is not an integer constant
    let d = decl(b"ERAM", 0, &[b'B', b'A', b'S', b'E', 0x0A, 1]);
    assert_eq!(find_region(&d, b"ERAM"), None);
}

#[test]
fn backlight_fact_only_with_a_driver() {
    let mut out = [0u8; 32];
    assert_eq!(crate::render::render_backlight(&mut out, None), 0);
    let n = crate::render::render_backlight(&mut out, Some(58));
    assert_eq!(&out[..n], b"backlight=58\n");
}

// ---- ecmm: the Yoga Slim 7 mirror -------------------------------------------

/// The page read on the Yoga Slim 7 from Pop, 2026-12-05, on AC and charging
/// (`ecmm` module docs): header `ENVS=0x100 ETBY=0x200`, the battery block at
/// 0x240, `ADPT` at 0x1A3.
fn yoga_page() -> [u8; crate::ecmm::WINDOW_LEN] {
    let mut p = [0u8; crate::ecmm::WINDOW_LEN];
    let hdr = hex("ec5a010000000000000000000000000000010002000300048000000000000000");
    p[..hdr.len()].copy_from_slice(&hdr);
    let bat = hex("00023119f2015c45783c581b581b5c1310053905d608581bbc02594000000400");
    p[0x240..0x260].copy_from_slice(&bat);
    p[0x1A3] = 0xC0;
    p
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

/// What the kernel does: header, then the two reads the header points at.
fn yoga_sample(p: &[u8]) -> Option<[u8; crate::ecmm::SAMPLE_LEN]> {
    use crate::ecmm::{BLOCK_LEN as B, HEADER_LEN, SAMPLE_LEN, sections};
    let (bat, adpt) = sections(p[..HEADER_LEN].try_into().unwrap())?;
    let mut s = [0u8; SAMPLE_LEN];
    s[..B].copy_from_slice(&p[bat..bat + B]);
    s[B] = p[adpt];
    Some(s)
}

#[test]
fn ecmm_decodes_the_measured_page_as_linux_does() {
    let s = yoga_sample(&yoga_page()).unwrap();
    let r = crate::ecmm::decode(&s);
    assert!(r.ac);
    assert!(r.battery_present);
    assert_eq!(r.state, State::Charging);
    assert_eq!(r.remaining_mwh, 64_490); // ENERGY_NOW
    assert_eq!(r.full_mwh, 70_000); // ENERGY_FULL
    assert_eq!(r.design_mwh, 70_000); // ENERGY_FULL_DESIGN
    assert_eq!(r.voltage_mv, 17_756); // VOLTAGE_NOW
    assert_eq!(r.design_mv, 15_480); // VOLTAGE_MIN_DESIGN
    assert_eq!(r.power_mw(), 23_739); // POWER_NOW
    assert_eq!(r.percent(), 92); // CAPACITY
    assert!(r.validate());
    let mut out = [0u8; 512];
    let n = crate::render::render_reading(&mut out, Source::Ec, &r, &s, None);
    let t = core::str::from_utf8(&out[..n]).unwrap();
    assert!(t.contains("ac=1\n") && t.contains("percent=92\n") && t.contains("status=Charging\n"), "{t}");
    assert!(t.contains("ec_raw=00023119"), "{t}");
}

#[test]
fn ecmm_negative_current_is_discharging_magnitude() {
    let mut s = yoga_sample(&yoga_page()).unwrap();
    s[0x01] = 0b101; // discharging, critical
    s[0x12..0x14].copy_from_slice(&(-1337i16).to_le_bytes());
    s[crate::ecmm::BLOCK_LEN] = 0x40; // ADPT clear
    let r = crate::ecmm::decode(&s);
    assert!(!r.ac);
    assert_eq!(r.state, State::Discharging);
    assert_eq!(r.current_ma, 1337);
    assert!(r.minutes().is_some());
}

#[test]
fn ecmm_unfilled_header_is_not_followed() {
    for fill in [0x00u8, 0xFF] {
        assert!(yoga_sample(&[fill; crate::ecmm::WINDOW_LEN]).is_none(), "fill {fill:#x}");
    }
}

#[test]
fn ecmm_garbage_and_mah_units_are_refused() {
    for fill in [0x00u8, 0xFF] {
        assert!(!crate::ecmm::decode(&[fill; crate::ecmm::SAMPLE_LEN]).validate(), "fill {fill:#x}");
    }
    let mut s = yoga_sample(&yoga_page()).unwrap();
    s[0] |= 0b10; // BAM0 = 1: mAh, never seen
    assert!(!crate::ecmm::decode(&s).validate());
}

#[test]
fn ecmm_region_is_found_in_the_real_declaration() {
    // `OperationRegion (EMMT, SystemMemory, 0xFC7E0000, 0x1000)`
    let d = decl(b"EMMT", 0, &[0x0C, 0x00, 0x00, 0x7E, 0xFC, 0x0B, 0x00, 0x10]);
    assert_eq!(find_region(&d, crate::ecmm::REGION), Some(Region { space: 0, offset: 0xFC7E_0000, len: 0x1000 }));
}

/// Against a real table: `AKUMA_DSDT=/path/to/DSDT cargo test -p akuma-power --
/// --ignored regions_real_table --nocapture`. The yoga7 DSDT gives no `ERAM`
/// window (EmbeddedControl space) and `EMMT` at 0xFC7E0000.
#[test]
#[ignore = "needs AKUMA_DSDT"]
fn regions_real_table() {
    let t = std::fs::read(std::env::var("AKUMA_DSDT").unwrap()).unwrap();
    std::println!("ERAM={:?} EMMT={:?}", find_region(&t[36..], b"ERAM"), find_region(&t[36..], crate::ecmm::REGION));
}

#[test]
fn cpu_facts_lines() {
    use crate::render::{render_cpu_facts, CStates, Tuning};
    let mut out = [0u8; 320];
    let t = Tuning { idlesleep: 100, idlemwait: true, netpark_ms: 250, pumppark_ms: 100, ext2_flush_ms: 5000, deadline_bsp: true, idleio: 2, aspm: "l1" };
    let c = CStates { io_base: 0x413, config: 0x2020_2020 };
    let n = render_cpu_facts(&mut out, Some(123), 4567, Some((321, 9)), 89, 8, Some(c), t);
    let s = core::str::from_utf8(&out[..n]).unwrap();
    assert_eq!(
        s,
        "pkg_energy_uj=123\nhalted_ms=4567\nall_idle_ms=321\nall_idle_spells=9\ncpu_irqs=89\nonline_cpus=8\ncstate_io_base=0x413\ncstate_config=0x20202020\nidlesleep=100\nidlemwait=1\nnetpark_ms=250\npumppark_ms=100\next2_flush_ms=5000\ndeadline_bsp=1\nidleio=2\naspm=l1\n"
    );
    let n = render_cpu_facts(&mut out, None, 0, None, 0, 1, None, t);
    let s = core::str::from_utf8(&out[..n]).unwrap();
    assert!(!s.contains("pkg_energy_uj") && !s.contains("cstate_") && !s.contains("all_idle"));
}

// ---- disk activity -------------------------------------------------------

#[test]
fn gap_buckets_edges() {
    use crate::disk::gap_bucket;
    assert_eq!(gap_bucket(0), 0);
    assert_eq!(gap_bucket(9_999), 0);
    assert_eq!(gap_bucket(10_000), 1);
    assert_eq!(gap_bucket(999_999), 2);
    assert_eq!(gap_bucket(1_000_000), 3);
    assert_eq!(gap_bucket(29_999_999), 4);
    assert_eq!(gap_bucket(30_000_000), 5);
    assert_eq!(gap_bucket(u64::MAX), 6);
}

#[test]
fn disk_stats_count_ops_bytes_and_gaps() {
    use crate::disk::{Op, Stats};
    let s = Stats::new();
    assert_eq!(s.note(Op::Read, 4096, 1_000), None);
    assert_eq!(s.note(Op::Write, 1024, 6_000), Some(5_000));
    assert_eq!(s.note(Op::Flush, 0, 2_006_000), Some(2_000_000));
    let snap = s.snapshot(2_106_000);
    assert_eq!((snap.reads, snap.writes, snap.flushes), (1, 1, 1));
    assert_eq!((snap.read_bytes, snap.write_bytes), (4096, 1024));
    assert_eq!(snap.gaps, [1, 0, 0, 1, 0, 0, 0]);
    assert_eq!(snap.idle_us, Some(100_000));
    assert_eq!(Stats::new().snapshot(5).idle_us, None);
}

#[test]
fn trace_keeps_newest_in_order() {
    use crate::disk::{Op, Trace, TRACE_LEN};
    let mut t = Trace::new();
    for i in 0..(TRACE_LEN as u64 + 10) {
        t.push(i * 10, 7, Op::Write, i * 4096, 4096);
    }
    let seqs: std::vec::Vec<u64> = t.iter().map(|e| e.seq).collect();
    assert_eq!(seqs.len(), TRACE_LEN);
    assert_eq!(seqs[0], 11);
    assert_eq!(*seqs.last().unwrap(), TRACE_LEN as u64 + 10);
    assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1));
    assert_eq!(t.iter().next().unwrap().offset_kib, 40);
}

#[test]
fn diskstat_render_counters_power_and_trace() {
    use crate::disk::{render, Cache, Op, Power, PowerState, Stats, Trace};
    let s = Stats::new();
    s.note(Op::Read, 2048, 0);
    s.note(Op::Write, 4096, 50_000);
    let mut t = Trace::new();
    t.push(0, 1, Op::Read, 8192, 2048);
    t.push(50_000, 42, Op::Write, 4096, 4096);
    let states = [
        PowerState { max_mw: 8000, idle_mw: Some(500), non_operational: false, entry_us: 0, exit_us: 0 },
        PowerState { max_mw: 3, idle_mw: None, non_operational: true, entry_us: 5000, exit_us: 40000 },
    ];
    let power = Power { states: &states, apst_supported: true, apst: Some((100, 1)) };
    let cache = Cache { hits: 10, misses: 2, slots_used: 5, slots_cap: 64 };
    let mut out = [0u8; 1024];
    let n = render(&mut out, &s.snapshot(60_000), Some(cache), Some(power), &t);
    let text = core::str::from_utf8(&out[..n]).unwrap();
    assert_eq!(
        text,
        "reads=1\nwrites=1\nflushes=0\nread_kib=2\nwrite_kib=4\n\
         gap_edges_ms=10,100,1000,5000,30000,120000\ngaps=0,1,0,0,0,0,0\nidle_ms=10\n\
         cache_hits=10\ncache_misses=2\ncache_slots=5/64\n\
         apst_supported=1\napst_ms=100\napst_state=1\n\
         ps0=max_mw:8000,idle_mw:500,op,entry_us:0,exit_us:0\n\
         ps1=max_mw:3,nonop,entry_us:5000,exit_us:40000\n\
         trace\n1 0 1 R 8 2048\n2 50000 42 W 4 4096\n"
    );
}

#[test]
fn diskstat_short_buffer_keeps_counters_and_newest_whole_lines() {
    use crate::disk::{render, Op, Stats, Trace, TRACE_LINE_MAX};
    let s = Stats::new();
    let mut t = Trace::new();
    for i in 0..50 {
        t.push(i, 1, Op::Read, 0, 512);
    }
    let mut out = [0u8; 160 + 3 * TRACE_LINE_MAX];
    let n = render(&mut out, &s.snapshot(0), None, None, &t);
    let text = core::str::from_utf8(&out[..n]).unwrap();
    assert!(text.starts_with("reads=0\n"));
    let trace = text.split("trace\n").nth(1).unwrap();
    assert!(trace.ends_with('\n'));
    assert!(trace.lines().last().unwrap().starts_with("50 "), "{trace}");
}

#[test]
fn ecmm_mailbox_from_the_header_and_fan_rpm() {
    use crate::ecmm::{mailbox, mailbox_at, HEADER_LEN, WINDOW_LEN};
    let mut h = [0u8; HEADER_LEN];
    assert_eq!(mailbox_at(&h), None, "EMCD unset");
    h[0x18..0x1A].copy_from_slice(&0x0300u16.to_le_bytes());
    assert_eq!(mailbox_at(&h), Some(0x300));
    // A block that would run past the page is refused.
    let last = (WINDOW_LEN - mailbox::LEN + 1) as u16;
    h[0x18..0x1A].copy_from_slice(&last.to_le_bytes());
    assert_eq!(mailbox_at(&h), None);
    // ECCD's layout: flags at +2, ERN1..8 at +3, ECMD at +11, EDT1..6 at +12.
    assert_eq!((mailbox::ANSWER + 8, mailbox::ARGS, mailbox::LEN), (mailbox::COMMAND, 12, 18));
    // ERN1 * 100 + ERN2: 46 and 50 are 4650 rpm.
    assert_eq!(mailbox::fan_rpm(&[46, 50, 0, 0, 0, 0, 0, 0]), 4650);
    assert_eq!(mailbox::fan_rpm(&[0; 8]), 0);
    // fan_rpm=: 0 is one auto request (the second slot empty), else rpm/100 per fan.
    assert_eq!(mailbox::fan_set_args(0), [[0x84, 0, 0, 0, 0, 0], [0; 6]]);
    assert_eq!(mailbox::fan_set_args(5700), [[0x85, 57, 0, 0, 0, 0], [0x86, 57, 0, 0, 0, 0]]);
    assert_eq!(mailbox::fan_set_args(u16::MAX)[0][1], 255);
}
