//! Finding a known I²C-HID pad in the ACPI tables: which `_HID` names a pad
//! we know, and the I²C slave address its own `Device ()` declares.
//!
//! The DSDT is AML, and this is a *scan*, not a parse — the
//! `akuma_power::aml` style: look for a byte shape, check everything that
//! follows, skip what does not fit. The pad's address lives in an
//! `I2cSerialBusV2 ()` resource descriptor inside a `ResourceTemplate`
//! buffer, which AML stores as raw bytes, so it can be read without
//! evaluating `_CRS` (which is often a method choosing between templates).
//!
//! What the scan returns are **candidates**: every distinct address declared
//! inside the `Device ()` that holds the name, nearest-after-the-name first.
//! The kernel probes each one for a valid 30-byte HID descriptor, so a wrong
//! guess costs a NACK and never a misidentified device. Bounding the search
//! by the enclosing `Device ()` is what keeps a neighbouring touchscreen's
//! address out of the list.
//!
//! No allocation: fixed arrays, borrowed slices.

/// A pad this kernel has been told about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KnownPad {
    /// The ACPI `_HID` string as it appears in the AML.
    pub hid: &'static [u8; 8],
    /// Slave address to try when the tables do not yield one.
    pub default_addr: u8,
    /// The `_DSM`'s HID-descriptor register for this part (tried first).
    pub desc_register: u16,
}

/// Every pad the touchpad driver will bring up without `touchpad=`.
///
/// - `GXTP5100`: Goodix, ryzen (IdeaPad 5 2-in-1 16AHP9) — address and
///   register measured on the metal 2026-10-16.
/// - `SYNA2BA6`: Synaptics `06cb:cfd8`, yoga7 (Yoga Slim 7 14AGP11) — the
///   name from Linux's dmesg there (on `AMDI0010:00`); the address and the
///   register are the Synaptics convention (`0x2c`, `0x20`), and both are
///   probed rather than trusted.
pub static KNOWN_PADS: &[KnownPad] = &[
    KnownPad { hid: b"GXTP5100", default_addr: 0x5D, desc_register: 0x0001 },
    KnownPad { hid: b"SYNA2BA6", default_addr: 0x2C, desc_register: 0x0020 },
];

/// HID-descriptor registers seen in practice: `0x0001` (Goodix, ELAN — and
/// FreeBSD's fallback) and `0x0020` (Synaptics).
pub const DESC_REGISTERS: [u16; 2] = [0x0001, 0x0020];

/// Longest `ResourceSource` string kept (`\_SB.PCI0.I2CA` fits easily).
pub const SOURCE_MAX: usize = 32;

/// One decoded I²C serial-bus connection descriptor (ACPI 6.x §6.4.3.8.2.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct I2cBus {
    pub addr: u16,
    pub ten_bit: bool,
    pub speed_hz: u32,
    source: [u8; SOURCE_MAX],
    source_len: u8,
}

impl I2cBus {
    /// The controller's ACPI path, e.g. `\_SB.I2CA` (truncated at
    /// [`SOURCE_MAX`]).
    #[must_use]
    pub fn source(&self) -> &[u8] {
        &self.source[..usize::from(self.source_len)]
    }
}

const SERIAL_BUS_TAG: u8 = 0x8E;
const SERIAL_BUS_I2C: u8 = 1;
/// Bytes after the 3-byte header up to and including the slave address.
const I2C_FIXED: usize = 15;

/// Decode an I²C serial-bus descriptor starting at `b[0]`, or `None` if the
/// bytes there are not one. Every field with a fixed legal range is checked,
/// so a stray `0x8E` in AML code is rejected.
#[must_use]
pub fn parse_i2c_serial_bus(b: &[u8]) -> Option<I2cBus> {
    if b.len() < 3 + I2C_FIXED || b[0] != SERIAL_BUS_TAG {
        return None;
    }
    let u16le = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
    let len = usize::from(u16le(1));
    let rev = b[3];
    let bus_type = b[5];
    let ts_rev = b[9];
    let type_len = usize::from(u16le(10));
    if bus_type != SERIAL_BUS_I2C || !(1..=2).contains(&rev) || ts_rev != 1 || type_len < 6 {
        return None;
    }
    // Type-specific data starts at byte 12; the source string follows it and
    // runs to the end of the descriptor.
    let end = 3 + len;
    if len < I2C_FIXED || 12 + type_len > end || end > b.len() {
        return None;
    }
    let speed_hz = u32::from_le_bytes([b[12], b[13], b[14], b[15]]);
    if !(10_000..=5_000_000).contains(&speed_hz) {
        return None;
    }
    let ten_bit = u16le(7) & 1 != 0;
    let addr = u16le(16);
    if addr > if ten_bit { 0x3FF } else { 0x7F } {
        return None;
    }
    let mut source = [0u8; SOURCE_MAX];
    let mut source_len = 0u8;
    for &c in &b[12 + type_len..end] {
        if c == 0 {
            break;
        }
        if !(0x20..0x7F).contains(&c) {
            return None;
        }
        if usize::from(source_len) < SOURCE_MAX {
            source[usize::from(source_len)] = c;
            source_len += 1;
        }
    }
    Some(I2cBus { addr, ten_bit, speed_hz, source, source_len })
}

/// Decode an AML `PkgLength` at `b[0]`: `(length, bytes used)`. The length
/// counts from the first PkgLength byte (ACPI 6.x §20.2.4).
fn pkg_length(b: &[u8]) -> Option<(usize, usize)> {
    let lead = *b.first()?;
    let follow = usize::from(lead >> 6);
    if follow == 0 {
        return Some((usize::from(lead & 0x3F), 1));
    }
    if b.len() < 1 + follow || lead & 0x30 != 0 {
        return None;
    }
    let mut len = usize::from(lead & 0x0F);
    for (i, &x) in b[1..=follow].iter().enumerate() {
        len |= usize::from(x) << (4 + 8 * i);
    }
    Some((len, 1 + follow))
}

/// The `[start, end)` of the innermost `Device ()` (`5B 82 PkgLength`) in
/// `win` that contains `at`, clamped to `win`.
fn enclosing_device(win: &[u8], at: usize) -> Option<(usize, usize)> {
    let mut i = at.min(win.len());
    while i >= 2 {
        i -= 1;
        if win[i - 1] == 0x5B
            && win[i] == 0x82
            && let Some((len, _)) = pkg_length(&win[i + 1..])
            && i + 1 + len > at
        {
            return Some((i - 1, (i + 1 + len).min(win.len())));
        }
    }
    None
}

/// Up to this many candidate addresses per pad.
pub const MAX_CANDIDATES: usize = 4;

/// Candidate slave addresses, in probe order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Candidates {
    addrs: [u8; MAX_CANDIDATES],
    n: usize,
    /// The first descriptor found in the device, for the bring-up log.
    pub first: Option<I2cBus>,
}

impl Candidates {
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        &self.addrs[..self.n]
    }

    fn push(&mut self, a: u8) {
        if self.n < MAX_CANDIDATES && !self.as_slice().contains(&a) {
            self.addrs[self.n] = a;
            self.n += 1;
        }
    }
}

/// The 7-bit addresses declared in the `Device ()` around `name_at` in `win`.
///
/// `win` is AML bytes with the pad's `_HID` string at `name_at`. Addresses
/// after the name come first, then those before it, then
/// `pad.default_addr`. When no
/// enclosing `Device ()` is found, only descriptors after the name and
/// before the next `Device ()` opcode are taken.
#[must_use]
pub fn candidates(win: &[u8], name_at: usize, pad: &KnownPad) -> Candidates {
    let mut c = Candidates { addrs: [0; MAX_CANDIDATES], n: 0, first: None };
    let (start, end) = enclosing_device(win, name_at).unwrap_or_else(|| {
        let tail = &win[name_at.min(win.len())..];
        let next = tail.windows(2).position(|w| w == [0x5B, 0x82]).unwrap_or(tail.len());
        (name_at, name_at + next)
    });
    let scan = |from: usize, to: usize, c: &mut Candidates| {
        for i in from..to {
            if win[i] != SERIAL_BUS_TAG {
                continue;
            }
            if let Some(bus) = parse_i2c_serial_bus(&win[i..end])
                && !bus.ten_bit
            {
                c.first = c.first.or(Some(bus));
                c.push(bus.addr as u8);
            }
        }
    };
    scan(name_at.min(end), end, &mut c);
    scan(start, name_at.min(end), &mut c);
    c.push(pad.default_addr);
    c
}

/// Which known pad `chunk` names, and where.
#[must_use]
pub fn find_known(chunk: &[u8]) -> Option<(&'static KnownPad, usize)> {
    KNOWN_PADS
        .iter()
        .find_map(|p| chunk.windows(p.hid.len()).position(|w| w == p.hid).map(|at| (p, at)))
}

/// HID-descriptor registers to probe for `pad`: its own first, then the rest.
#[must_use]
pub fn desc_registers(first: u16) -> [u16; 2] {
    if first == DESC_REGISTERS[1] { [DESC_REGISTERS[1], DESC_REGISTERS[0]] } else { DESC_REGISTERS }
}
