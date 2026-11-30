//! USB HID boot keyboard reports to evdev codes.
//!
//! A boot report is a modifier byte (bit 0 LeftCtrl .. bit 7 RightGUI) and up
//! to six usages (HID Usage Tables, Keyboard/Keypad page 0x07) of the keys
//! held. [`BootDiff`] turns consecutive reports into press/release edges.

use crate::KeyEvent;
use crate::code::*;

/// `ErrorRollOver`: more keys held than the report can carry.
pub const USAGE_ERROR_ROLL_OVER: u8 = 0x01;

/// Modifier bit `i` of the report's byte 0, as evdev codes.
pub const MODIFIERS: [u16; 8] = [
    KEY_LEFTCTRL,
    KEY_LEFTSHIFT,
    KEY_LEFTALT,
    KEY_LEFTMETA,
    KEY_RIGHTCTRL,
    KEY_RIGHTSHIFT,
    KEY_RIGHTALT,
    KEY_RIGHTMETA,
];

/// Usages 0x04..=0x65 in order (a .. KP_Dot and the non-US keys), as evdev codes;
/// 0 where evdev has none.
const TABLE: [u16; 0x66] = [
    0, 0, 0, 0, // 0x00..0x03: none, ErrorRollOver, POSTFail, ErrorUndefined
    30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, // a b c d e f g h i j k l
    50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, // m n o p q r s t u v w x
    21, 44, // y z
    2, 3, 4, 5, 6, 7, 8, 9, 10, 11, // 1..9 0
    28, 1, 14, 15, 57, // Enter Esc Backspace Tab Space
    12, 13, 26, 27, 43, 43, 39, 40, 41, 51, 52, 53, // - = [ ] \ #(non-US) ; ' ` , . /
    58, // CapsLock
    59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 87, 88, // F1..F12
    99, 70, 119, // PrintScreen ScrollLock Pause
    110, 102, 104, 111, 107, 109, // Insert Home PageUp Delete End PageDown
    106, 105, 108, 103, // Right Left Down Up
    69, 98, 55, 74, 78, 96, // NumLock KP/ KP* KP- KP+ KPEnter
    79, 80, 81, 75, 76, 77, 71, 72, 73, 82, 83, // KP1..KP9 KP0 KP.
    86, 127, // non-US \ , Application(Compose)
];

/// The evdev code of a Keyboard-page usage, if it has one.
#[must_use]
pub fn usage_to_evdev(usage: u8) -> Option<u16> {
    TABLE.get(usize::from(usage)).copied().filter(|&c| c != 0)
}

/// Consecutive boot reports to key edges.
#[derive(Clone, Copy, Debug, Default)]
pub struct BootDiff {
    mods: u8,
    keys: [u8; 6],
}

impl BootDiff {
    #[must_use]
    pub const fn new() -> Self {
        Self { mods: 0, keys: [0; 6] }
    }

    /// Feed one report; `emit` gets releases first (modifiers, then keys),
    /// then presses (modifiers, then keys), so a chord never reads as a
    /// different chord in between. A rolled-over report is skipped: it says
    /// nothing about which keys are down.
    pub fn feed(&mut self, mods: u8, keys: &[u8; 6], mut emit: impl FnMut(KeyEvent)) {
        if keys[0] == USAGE_ERROR_ROLL_OVER {
            return;
        }
        let held = |set: &[u8; 6], k: u8| k > USAGE_ERROR_ROLL_OVER && set.contains(&k);
        for (bit, &code) in MODIFIERS.iter().enumerate() {
            if self.mods & (1 << bit) != 0 && mods & (1 << bit) == 0 {
                emit(KeyEvent { code, down: false });
            }
        }
        for &k in &self.keys {
            if held(&self.keys, k) && !held(keys, k)
                && let Some(code) = usage_to_evdev(k)
            {
                emit(KeyEvent { code, down: false });
            }
        }
        for (bit, &code) in MODIFIERS.iter().enumerate() {
            if self.mods & (1 << bit) == 0 && mods & (1 << bit) != 0 {
                emit(KeyEvent { code, down: true });
            }
        }
        for &k in keys {
            if held(keys, k) && !held(&self.keys, k)
                && let Some(code) = usage_to_evdev(k)
            {
                emit(KeyEvent { code, down: true });
            }
        }
        self.mods = mods;
        self.keys = *keys;
    }
}
