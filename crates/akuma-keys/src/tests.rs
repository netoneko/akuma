extern crate std;
use std::vec::Vec;

use crate::code::*;
use crate::{EVENT_BYTES, KeyEvent, KeyQueue, decode, encode, hid, set1};

fn ev(code: u16, down: bool) -> KeyEvent {
    KeyEvent { code, down }
}

#[test]
fn records_round_trip_and_unknown_kinds_are_skipped() {
    let e = ev(KEY_RIGHTALT, true);
    assert_eq!(decode(&encode(e)), Some(e));
    assert_eq!(encode(ev(0x1234, false)), [1, 0, 0x34, 0x12, 0, 0, 0, 0]);
    assert_eq!(decode(&[9, 1, 30, 0, 0, 0, 0, 0]), None);
}

#[test]
fn a_full_queue_drops_the_oldest_and_reads_whole_records() {
    let mut q = KeyQueue::<3>::new();
    for c in 1..=4 {
        q.push(ev(c, true));
    }
    assert_eq!(q.dropped(), 1);
    let mut out = [0u8; EVENT_BYTES * 2 + 5];
    assert_eq!(q.read_records(&mut out), EVENT_BYTES * 2, "never a partial record");
    assert_eq!(decode(out[..8].try_into().unwrap()), Some(ev(2, true)), "1 was dropped");
    assert_eq!(q.pop(), Some(ev(4, true)));
    assert!(!q.pending());
}

fn set1_all(bytes: &[u8]) -> Vec<KeyEvent> {
    let mut d = set1::Decoder::new();
    bytes.iter().filter_map(|&b| d.feed(b)).collect()
}

#[test]
fn set1_plain_keys_are_their_scancode() {
    // a down, a up, LeftShift down, F12 down
    assert_eq!(set1_all(&[0x1E, 0x9E, 0x2A, 0x58]), [ev(30, true), ev(30, false), ev(42, true), ev(88, true)]);
}

#[test]
fn set1_extended_keys_and_the_fake_shift() {
    // E0 2A E0 48 (fake shift + Up) ... E0 C8 E0 AA
    assert_eq!(set1_all(&[0xE0, 0x2A, 0xE0, 0x48, 0xE0, 0xC8, 0xE0, 0xAA]), [ev(KEY_UP, true), ev(KEY_UP, false)]);
    assert_eq!(set1_all(&[0xE0, 0x1D, 0xE0, 0x9D]), [ev(KEY_RIGHTCTRL, true), ev(KEY_RIGHTCTRL, false)]);
}

#[test]
fn set1_pause_is_swallowed_whole() {
    assert_eq!(set1_all(&[0xE1, 0x1D, 0x45, 0xE1, 0x9D, 0xC5, 0x1E]), [ev(30, true)]);
}

#[test]
fn hid_usages_map_to_the_same_codes_as_set1() {
    assert_eq!(hid::usage_to_evdev(0x04), Some(30)); // a
    assert_eq!(hid::usage_to_evdev(0x1D), Some(44)); // z
    assert_eq!(hid::usage_to_evdev(0x27), Some(11)); // 0
    assert_eq!(hid::usage_to_evdev(0x28), Some(28)); // Enter
    assert_eq!(hid::usage_to_evdev(0x45), Some(88)); // F12
    assert_eq!(hid::usage_to_evdev(0x52), Some(KEY_UP));
    assert_eq!(hid::usage_to_evdev(0x4C), Some(KEY_DELETE));
    assert_eq!(hid::usage_to_evdev(0x63), Some(83)); // KP.
    assert_eq!(hid::usage_to_evdev(0x01), None);
    assert_eq!(hid::usage_to_evdev(0xE0), None, "modifiers come from the bitmap");
}

#[test]
fn boot_reports_become_edges_releases_first() {
    let mut d = hid::BootDiff::new();
    let mut got = Vec::new();
    // Shift + a
    d.feed(0b10, &[0x04, 0, 0, 0, 0, 0], |e| got.push(e));
    assert_eq!(got, [ev(KEY_LEFTSHIFT, true), ev(30, true)]);
    got.clear();
    // a held, b added: only b
    d.feed(0b10, &[0x04, 0x05, 0, 0, 0, 0], |e| got.push(e));
    assert_eq!(got, [ev(48, true)]);
    got.clear();
    // rolled over: nothing, and the state is kept
    d.feed(0b10, &[1; 6], |e| got.push(e));
    assert_eq!(got, [] as [KeyEvent; 0]);
    // everything up
    d.feed(0, &[0; 6], |e| got.push(e));
    assert_eq!(got, [ev(KEY_LEFTSHIFT, false), ev(30, false), ev(48, false)]);
}
