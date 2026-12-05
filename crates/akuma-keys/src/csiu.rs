//! Keys a tty byte stream has no spelling for, as `CSI <key> ; <mods> u`.
//!
//! A terminal has no byte for Super: Super+V used to reach the program as a
//! plain `v` (USB) or not at all (i8042). Both keyboards now send a key held
//! with Super in the "CSI u" form (fixterms, and the kitty keyboard protocol's
//! base form), which crossterm-based programs (herdr, hx) and others decode:
//! `ESC [ <codepoint> ; <1 + mods> u`, the codepoint being the **unshifted**
//! key (`v`, not `V`), with Shift in the modifier bits. The clipboard, and
//! anything else Super is bound to, is the program's business: the kernel only
//! reports the key.
//!
//! One encoder for both keyboards (`akuma-usb`'s boot decoder and the i8042
//! driver) so they stay byte-identical.

/// Modifier bits, as the protocol numbers them (the wire value is `1 + bits`).
pub const MOD_SHIFT: u8 = 1;
pub const MOD_ALT: u8 = 2;
pub const MOD_CTRL: u8 = 4;
pub const MOD_SUPER: u8 = 8;

/// Longest sequence: `ESC [ 255 ; 16 u`.
pub const MAX: usize = 10;

/// Encode `key` (the unshifted codepoint) with `mods` into `out`; the length.
#[must_use]
pub fn encode(key: u8, mods: u8, out: &mut [u8; MAX]) -> usize {
    let mut n = 0;
    let mut put = |b: u8| {
        out[n] = b;
        n += 1;
    };
    put(0x1B);
    put(b'[');
    let dec = |v: u8, put: &mut dyn FnMut(u8)| {
        if v >= 100 {
            put(b'0' + v / 100);
        }
        if v >= 10 {
            put(b'0' + v / 10 % 10);
        }
        put(b'0' + v % 10);
    };
    dec(key, &mut put);
    put(b';');
    dec(1 + (mods & 0x0F), &mut put);
    put(b'u');
    n
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    fn enc(key: u8, mods: u8) -> std::vec::Vec<u8> {
        let mut b = [0u8; MAX];
        let n = encode(key, mods, &mut b);
        b[..n].to_vec()
    }

    #[test]
    fn super_letters_and_combinations() {
        assert_eq!(enc(b'v', MOD_SUPER), b"\x1b[118;9u");
        assert_eq!(enc(b'c', MOD_SUPER | MOD_SHIFT), b"\x1b[99;10u");
        assert_eq!(enc(b'x', MOD_SUPER | MOD_CTRL | MOD_ALT | MOD_SHIFT), b"\x1b[120;16u");
        assert_eq!(enc(b'\r', MOD_SUPER), b"\x1b[13;9u");
        assert_eq!(enc(0x7F, MOD_SUPER), b"\x1b[127;9u");
        assert_eq!(enc(b'1', MOD_SUPER), b"\x1b[49;9u");
    }
}
