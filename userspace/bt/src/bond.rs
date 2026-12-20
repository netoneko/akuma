// SPDX-License-Identifier: BSD-2-Clause
//! A paired device on disk: `/etc/bt/<name>`, mode `0600`.
//!
//! ```text
//! addr = 00:1B:66:AA:BB:CC
//! key = 0123456789abcdef0123456789abcdef
//! type = 4
//! autoconnect = true
//! ```
//!
//! The key is the BR/EDR link key the controller generated when the two paired;
//! with it the headphones reconnect without pairing again. It is a secret for
//! that pair of devices, which is why the file is `0600` and nothing prints it.
//! `type` is the key type the controller reported with it (Core v5.4 Vol 4
//! Part E §7.7.24): the host only offers a stored key whose type meets the
//! link's security level, so a key saved without it is never used.

use core::fmt::Write;

use crate::text::{Addr, AddrText, parse_addr, parse_hex, write_hex};

/// Where bond files live.
pub const DIR: &str = "/etc/bt";
/// The device `bt auto` goes back to first, by name (a one-line file).
pub const LAST: &str = "/etc/bt/.last";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bond {
    pub addr: Addr,
    pub key: [u8; 16],
    /// The HCI key type, when it was recorded.
    pub key_type: Option<u8>,
    pub autoconnect: bool,
}

/// Parse a bond file. Unknown keys are ignored; `addr` and `key` are required.
pub fn parse(text: &str) -> Option<Bond> {
    let mut addr = None;
    let mut key = None;
    let mut autoconnect = true;
    let mut key_type = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim();
        match k.trim() {
            "addr" => addr = parse_addr(v),
            "key" => {
                let mut b = [0u8; 16];
                key = parse_hex(v, &mut b).map(|()| b);
            }
            "type" => key_type = v.parse::<u8>().ok(),
            "autoconnect" => autoconnect = v != "false",
            _ => {}
        }
    }
    Some(Bond { addr: addr?, key: key?, key_type, autoconnect })
}

/// Write a bond file's contents.
pub fn format(b: &Bond, out: &mut impl Write) -> core::fmt::Result {
    writeln!(out, "addr = {}", AddrText(b.addr))?;
    out.write_str("key = ")?;
    write_hex(out, &b.key)?;
    out.write_str("\n")?;
    if let Some(t) = b.key_type {
        writeln!(out, "type = {t}")?;
    }
    if !b.autoconnect {
        out.write_str("autoconnect = false\n")?;
    }
    Ok(())
}
