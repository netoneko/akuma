//! PS/2 scancode set 1 (the i8042's translated set, and what firmware USB
//! legacy emulation produces) to evdev codes.
//!
//! evdev's numbering *is* set 1 for every un-prefixed key (`KEY_ESC` = 1 =
//! scancode 0x01 ... `KEY_F12` = 88 = 0x58), so those pass through; the
//! `E0`-prefixed keys have their own codes. Break codes are make | 0x80. The
//! `E0 2A`/`E0 AA` "fake shift" bytes that wrap navigation keys on some
//! keyboards are dropped, and so is the `E1` Pause sequence.

use crate::KeyEvent;
use crate::code::*;

const PREFIX_E0: u8 = 0xE0;
const PREFIX_E1: u8 = 0xE1;
const BREAK: u8 = 0x80;

/// The stateful half: remembers a pending prefix between bytes.
#[derive(Clone, Copy, Debug, Default)]
pub struct Decoder {
    e0: bool,
    /// bytes of an E1 sequence still to swallow
    e1_left: u8,
}

impl Decoder {
    #[must_use]
    pub const fn new() -> Self {
        Self { e0: false, e1_left: 0 }
    }

    /// Feed one byte from the controller.
    pub fn feed(&mut self, sc: u8) -> Option<KeyEvent> {
        if self.e1_left > 0 {
            self.e1_left -= 1;
            return None;
        }
        match sc {
            PREFIX_E0 => {
                self.e0 = true;
                return None;
            }
            PREFIX_E1 => {
                // Pause: E1 1D 45 E1 9D C5 — the remaining five bytes
                self.e1_left = 5;
                return None;
            }
            _ => {}
        }
        let extended = core::mem::take(&mut self.e0);
        let down = sc & BREAK == 0;
        let make = sc & !BREAK;
        let code = if extended { extended_code(make)? } else { plain_code(make)? };
        Some(KeyEvent { code, down })
    }
}

fn plain_code(make: u8) -> Option<u16> {
    // 0x01..=0x58 are evdev's codes; 0x59.. are vendor keys no keyboard here sends
    (1..=0x58).contains(&make).then_some(u16::from(make))
}

fn extended_code(make: u8) -> Option<u16> {
    Some(match make {
        0x1C => KEY_KPENTER,
        0x1D => KEY_RIGHTCTRL,
        0x35 => KEY_KPSLASH,
        0x37 => KEY_SYSRQ,
        0x38 => KEY_RIGHTALT,
        0x47 => KEY_HOME,
        0x48 => KEY_UP,
        0x49 => KEY_PAGEUP,
        0x4B => KEY_LEFT,
        0x4D => KEY_RIGHT,
        0x4F => KEY_END,
        0x50 => KEY_DOWN,
        0x51 => KEY_PAGEDOWN,
        0x52 => KEY_INSERT,
        0x53 => KEY_DELETE,
        0x5B => KEY_LEFTMETA,
        0x5C => KEY_RIGHTMETA,
        0x5D => KEY_COMPOSE,
        // 0x2A / 0x36: the fake shifts; anything else: unknown
        _ => return None,
    })
}
