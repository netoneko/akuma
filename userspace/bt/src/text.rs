// SPDX-License-Identifier: BSD-2-Clause
//! Addresses, keys and names as text.

use core::fmt::Write;

/// A Bluetooth device address in HCI (wire) order: least significant octet
/// first, the reverse of how it is printed.
pub type Addr = [u8; 6];

/// Parse `AA:BB:CC:DD:EE:FF` (either case; `-` also accepted) into HCI order.
pub fn parse_addr(s: &str) -> Option<Addr> {
    let b = s.as_bytes();
    if b.len() != 17 {
        return None;
    }
    let mut out = [0u8; 6];
    for (i, o) in out.iter_mut().rev().enumerate() {
        let at = i * 3;
        if i < 5 && b[at + 2] != b':' && b[at + 2] != b'-' {
            return None;
        }
        *o = (nibble(b[at])? << 4) | nibble(b[at + 1])?;
    }
    Some(out)
}

/// Print an HCI-order address as `AA:BB:CC:DD:EE:FF`.
pub struct AddrText(pub Addr);

impl core::fmt::Display for AddrText {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for (i, b) in self.0.iter().rev().enumerate() {
            if i > 0 {
                f.write_char(':')?;
            }
            write!(f, "{b:02X}")?;
        }
        Ok(())
    }
}

const fn nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// Parse exactly `out.len() * 2` hex digits.
pub fn parse_hex(s: &str, out: &mut [u8]) -> Option<()> {
    let b = s.as_bytes();
    if b.len() != out.len() * 2 {
        return None;
    }
    for (i, o) in out.iter_mut().enumerate() {
        *o = (nibble(b[2 * i])? << 4) | nibble(b[2 * i + 1])?;
    }
    Some(())
}

/// Write `bytes` as lower-case hex.
pub fn write_hex(w: &mut impl Write, bytes: &[u8]) -> core::fmt::Result {
    for b in bytes {
        write!(w, "{b:02x}")?;
    }
    Ok(())
}

/// A bond's name is a file name: 1-64 of `[A-Za-z0-9._-]`, not starting with a dot.
pub fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('.')
        && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

/// A file name derived from a device's own name (`WH-1000XM4` stays,
/// `Jo's Buds` becomes `Jo-s-Buds`), or from its address when the name has
/// nothing usable.
pub fn name_for(device_name: Option<&str>, addr: Addr, out: &mut Name) {
    out.clear();
    if let Some(n) = device_name {
        let mut dash = false;
        for c in n.chars() {
            if out.len() >= 40 {
                break;
            }
            if c.is_ascii_alphanumeric() || c == '_' || c == '.' {
                if out.is_empty() && c == '.' {
                    continue;
                }
                out.push(c);
                dash = false;
            } else if !out.is_empty() && !dash {
                out.push('-');
                dash = true;
            }
        }
        while out.ends_with("-") {
            out.pop();
        }
    }
    if out.is_empty() {
        let o = addr;
        let _ = write!(out, "bt-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}", o[5], o[4], o[3], o[2], o[1], o[0]);
    }
}

/// A small fixed-capacity string, so naming a device allocates nothing.
mod name {
    /// Up to 64 bytes.
    #[derive(Clone, PartialEq, Eq)]
    pub struct Name {
        buf: [u8; 64],
        len: usize,
    }

    impl Default for Name {
        fn default() -> Self {
            Self { buf: [0; 64], len: 0 }
        }
    }

    impl Name {
        pub fn as_str(&self) -> &str {
            core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
        }
        pub fn clear(&mut self) {
            self.len = 0;
        }
        pub const fn len(&self) -> usize {
            self.len
        }
        pub const fn is_empty(&self) -> bool {
            self.len == 0
        }
        pub fn push(&mut self, c: char) {
            let mut tmp = [0u8; 4];
            let s = c.encode_utf8(&mut tmp);
            if self.len + s.len() <= self.buf.len() {
                self.buf[self.len..self.len + s.len()].copy_from_slice(s.as_bytes());
                self.len += s.len();
            }
        }
        pub fn pop(&mut self) {
            self.len = self.len.saturating_sub(1);
        }
        pub fn ends_with(&self, s: &str) -> bool {
            self.as_str().ends_with(s)
        }
    }

    impl core::fmt::Write for Name {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            for c in s.chars() {
                self.push(c);
            }
            Ok(())
        }
    }
}

/// What a device's Class of Device field (Bluetooth Assigned Numbers, "Class of
/// Device") says it is: major device class in bits 12..8, minor in 7..2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Audio/Video major class, a wearable minor class: headset, hands-free,
    /// headphones.
    Headphones,
    /// Audio/Video, something else that plays audio (loudspeaker, portable
    /// audio, car audio, hi-fi).
    Speaker,
    /// Anything else.
    Other,
}
pub use name::Name;

/// What a Class of Device says the device is.
pub const fn kind(cod: u32) -> Kind {
    if (cod >> 8) & 0x1f != 0x04 {
        return Kind::Other;
    }
    match (cod >> 2) & 0x3f {
        0x01 | 0x02 | 0x06 => Kind::Headphones,
        0x05 | 0x07 | 0x08 | 0x0a => Kind::Speaker,
        _ => Kind::Other,
    }
}
