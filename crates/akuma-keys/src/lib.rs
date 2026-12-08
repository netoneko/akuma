//! Key events as Linux evdev key codes (`KEY_*`, linux/input-event-codes.h):
//! the wire format of `/dev/input/kbd0`, the queue behind it, and the two
//! translations into it — PS/2 scancode set 1 ([`set1`]) and USB HID boot
//! keyboard reports ([`hid`]).
//!
//! The console's keyboards turn keys into terminal bytes; that stream cannot
//! say "released", "held", or "Shift alone". This is the other stream, for a
//! program that needs keys (a Wayland compositor feeding `wl_keyboard`):
//! every press and release, modifiers included, no repeat (the reader repeats
//! on its own clock, as `wl_keyboard.repeat_info` expects).
//!
//! No allocation; `forbid(unsafe_code)`; no dependencies.

#![no_std]
#![forbid(unsafe_code)]

pub mod csiu;
pub mod hid;
pub mod set1;

#[cfg(test)]
mod tests;

/// Bytes per record in `/dev/input/kbd0`'s stream (the same width as
/// `/dev/input/mouse0`'s, `akuma_touchpad::ptp::EVENT_BYTES`).
pub const EVENT_BYTES: usize = 8;

/// Record kind (byte 0).
pub const KIND_KEY: u8 = 1;

/// One key transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEvent {
    /// evdev key code (`KEY_A` = 30, `KEY_LEFTSHIFT` = 42, ...).
    pub code: u16,
    pub down: bool,
}

/// Encode one event:
///
/// | byte 0 | byte 1 | bytes 2–3 | bytes 4–7 |
/// |---|---|---|---|
/// | [`KIND_KEY`] | 1 pressed, 0 released | evdev code, u16 LE | 0 |
#[must_use]
pub fn encode(ev: KeyEvent) -> [u8; EVENT_BYTES] {
    let c = ev.code.to_le_bytes();
    [KIND_KEY, u8::from(ev.down), c[0], c[1], 0, 0, 0, 0]
}

/// Decode one record; `None` for a kind this version does not know (skip it).
#[must_use]
pub fn decode(r: &[u8; EVENT_BYTES]) -> Option<KeyEvent> {
    (r[0] == KIND_KEY).then(|| KeyEvent { code: u16::from_le_bytes([r[2], r[3]]), down: r[1] != 0 })
}

/// A fixed ring of events. Full, it drops the **oldest**: a reader that fell
/// behind loses history, never the latest state of a key.
pub struct KeyQueue<const N: usize> {
    buf: [KeyEvent; N],
    head: usize,
    len: usize,
    dropped: u32,
}

impl<const N: usize> Default for KeyQueue<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> KeyQueue<N> {
    #[must_use]
    pub const fn new() -> Self {
        Self { buf: [KeyEvent { code: 0, down: false }; N], head: 0, len: 0, dropped: 0 }
    }

    pub fn push(&mut self, ev: KeyEvent) {
        if N == 0 {
            return;
        }
        if self.len == N {
            self.head = (self.head + 1) % N;
            self.len -= 1;
            self.dropped = self.dropped.wrapping_add(1);
        }
        self.buf[(self.head + self.len) % N] = ev;
        self.len += 1;
    }

    pub fn pop(&mut self) -> Option<KeyEvent> {
        if self.len == 0 {
            return None;
        }
        let ev = self.buf[self.head];
        self.head = (self.head + 1) % N;
        self.len -= 1;
        Some(ev)
    }

    #[must_use]
    pub fn pending(&self) -> bool {
        self.len != 0
    }

    /// Events lost to overflow since boot.
    #[must_use]
    pub fn dropped(&self) -> u32 {
        self.dropped
    }

    /// Pop whole records into `out`; the byte count written.
    pub fn read_records(&mut self, out: &mut [u8]) -> usize {
        let mut n = 0;
        while n + EVENT_BYTES <= out.len() {
            let Some(ev) = self.pop() else { break };
            out[n..n + EVENT_BYTES].copy_from_slice(&encode(ev));
            n += EVENT_BYTES;
        }
        n
    }
}

/// evdev codes the translations name.
pub mod code {
    pub const KEY_LEFTCTRL: u16 = 29;
    pub const KEY_LEFTSHIFT: u16 = 42;
    pub const KEY_RIGHTSHIFT: u16 = 54;
    pub const KEY_LEFTALT: u16 = 56;
    pub const KEY_KPENTER: u16 = 96;
    pub const KEY_RIGHTCTRL: u16 = 97;
    pub const KEY_KPSLASH: u16 = 98;
    pub const KEY_SYSRQ: u16 = 99;
    pub const KEY_RIGHTALT: u16 = 100;
    pub const KEY_HOME: u16 = 102;
    pub const KEY_UP: u16 = 103;
    pub const KEY_PAGEUP: u16 = 104;
    pub const KEY_LEFT: u16 = 105;
    pub const KEY_RIGHT: u16 = 106;
    pub const KEY_END: u16 = 107;
    pub const KEY_DOWN: u16 = 108;
    pub const KEY_PAGEDOWN: u16 = 109;
    pub const KEY_INSERT: u16 = 110;
    pub const KEY_DELETE: u16 = 111;
    pub const KEY_LEFTMETA: u16 = 125;
    pub const KEY_RIGHTMETA: u16 = 126;
    pub const KEY_COMPOSE: u16 = 127;
}
