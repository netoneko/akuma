//! Super (GUI) held: the key is reported as `CSI <key> ; <mods> u`, never as
//! its plain byte, so a program can bind Super+V without Super+V typing `v`.

use akuma_usb::hid::{BootKeyboardDecoder, BootReport};

const V: u8 = 0x19;
const C: u8 = 0x06;
const ENTER: u8 = 0x28;
const UP: u8 = 0x52;
const LGUI: u8 = 1 << 3;
const RGUI: u8 = 1 << 7;
const LSHIFT: u8 = 1 << 1;
const LCTRL: u8 = 1 << 0;

fn feed(d: &mut BootKeyboardDecoder, mods: u8, keys: &[u8]) -> Vec<u8> {
    let mut k = [0u8; 6];
    k[..keys.len()].copy_from_slice(keys);
    let mut out = Vec::new();
    d.feed(&BootReport { modifiers: mods, keys: k }, |b| out.push(b));
    out
}

#[test]
fn super_letters_are_csi_u() {
    let mut d = BootKeyboardDecoder::new();
    assert_eq!(feed(&mut d, LGUI, &[V]), b"\x1b[118;9u");
    let mut d = BootKeyboardDecoder::new();
    assert_eq!(feed(&mut d, RGUI | LSHIFT, &[C]), b"\x1b[99;10u", "unshifted key, Shift in the bits");
    let mut d = BootKeyboardDecoder::new();
    assert_eq!(feed(&mut d, LGUI | LCTRL, &[C]), b"\x1b[99;13u");
    let mut d = BootKeyboardDecoder::new();
    assert_eq!(feed(&mut d, LGUI, &[ENTER]), b"\x1b[13;9u");
}

#[test]
fn super_alone_and_plain_keys_are_unchanged() {
    let mut d = BootKeyboardDecoder::new();
    assert_eq!(feed(&mut d, LGUI, &[]), b"");
    assert_eq!(feed(&mut d, 0, &[V]), b"v");
    let mut d = BootKeyboardDecoder::new();
    assert_eq!(feed(&mut d, LGUI, &[UP]), b"\x1b[A", "navigation keeps its sequence");
}
