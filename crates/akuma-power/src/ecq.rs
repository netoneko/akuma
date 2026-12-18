//! Embedded-controller **query events**: what a laptop's hotkeys and lid say to the OS, and
//! which query number means what on this machine.
//!
//! When the EC has an event it sets `SCI_EVT` in its status register; the host answers with
//! the `QR_EC` command and reads one byte, the query number `xx`. ACPI then runs the
//! DSDT's `_Qxx` method (ACPI 6.x §12.3, §13). Akuma runs no AML, so [`scan`] reads the
//! one thing those methods do that matters here, a `Notify`, straight out of the table:
//!
//! - `Notify (<…LCD…>, 0x86)` / `0x87`: brightness up / down (the video extensions'
//!   notification values, ACPI 6.x §B.6);
//! - `Notify (<…LID…>, 0x80)`: the lid changed.
//!
//! On yoga7 that is `_Q12` up, `_Q11` down, `_Q15` lid. Like [`crate::aml`] this is a
//! scan, not a parse: a method whose body does anything cleverer than a literal `Notify`
//! is simply not mapped, never guessed at.

/// `EC_SC` status bits (ACPI 6.x §12.2.1).
pub mod status {
    /// Output buffer full: a byte is waiting in `EC_DATA`.
    pub const OBF: u8 = 1 << 0;
    /// Input buffer full: the EC has not yet taken the last byte written.
    pub const IBF: u8 = 1 << 1;
    /// An SCI event is pending: issue `QR_EC`.
    pub const SCI_EVT: u8 = 1 << 5;
}

/// `QR_EC`: query the pending event number (ACPI 6.x §12.3.5).
pub const QR_EC: u8 = 0x84;

/// What an EC query means to the kernel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    BrightnessUp,
    BrightnessDown,
    Lid,
}

/// Query number → event, from [`scan`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueryMap {
    pub brightness_up: Option<u8>,
    pub brightness_down: Option<u8>,
    pub lid: Option<u8>,
}

impl QueryMap {
    /// The event query `q` stands for, if any. `0` means "no event pending" and is never one.
    #[must_use]
    pub fn classify(&self, q: u8) -> Option<Event> {
        if q == 0 {
            return None;
        }
        if self.brightness_up == Some(q) {
            Some(Event::BrightnessUp)
        } else if self.brightness_down == Some(q) {
            Some(Event::BrightnessDown)
        } else if self.lid == Some(q) {
            Some(Event::Lid)
        } else {
            None
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.brightness_up.is_none() && self.brightness_down.is_none() && self.lid.is_none()
    }
}

const METHOD_OP: u8 = 0x14;
const NOTIFY_OP: u8 = 0x86;
const BYTE_PREFIX: u8 = 0x0A;
const DUAL_NAME_PREFIX: u8 = 0x2E;
const MULTI_NAME_PREFIX: u8 = 0x2F;

/// An AML `PkgLength` at `b[0]`: `(length counted from b[0], bytes the encoding used)`.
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

fn is_lead(c: u8) -> bool {
    c.is_ascii_uppercase() || c == b'_'
}

fn is_seg(s: &[u8]) -> bool {
    s.len() == 4 && is_lead(s[0]) && s[1..].iter().all(|&c| is_lead(c) || c.is_ascii_digit())
}

/// Parse an AML `NameString` at `b[0]`: `(its last NameSeg, bytes used)`.
fn name_string(b: &[u8]) -> Option<([u8; 4], usize)> {
    let mut i = 0;
    while i < b.len() && (b[i] == b'\\' || b[i] == b'^') {
        i += 1;
    }
    let segs = match *b.get(i)? {
        DUAL_NAME_PREFIX => {
            i += 1;
            2
        }
        MULTI_NAME_PREFIX => {
            let n = usize::from(*b.get(i + 1)?);
            i += 2;
            n
        }
        0 => return None, // NullName: not a notify target
        _ => 1,
    };
    if segs == 0 || b.len() < i + 4 * segs {
        return None;
    }
    let mut last = [0u8; 4];
    for s in 0..segs {
        let seg = &b[i + 4 * s..i + 4 * s + 4];
        if !is_seg(seg) {
            return None;
        }
        last.copy_from_slice(seg);
    }
    Some((last, i + 4 * segs))
}

/// The hex digit value of an ASCII uppercase hex digit.
fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// The first `Notify` in a `_Qxx` body: which device (its last name segment) and the value.
///
/// The meaning of a value is the ACPI spec's for that device class
/// (`0x80` status change on an AC adapter, battery, lid or thermal zone, `0x81`
/// battery information, `0x86`/`0x87` brightness); which query number fires it is
/// the vendor's, and only its AML says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub device: [u8; 4],
    pub value: u8,
}

impl Target {
    /// Packed for an `AtomicU64` slot: bit 40 marks it present.
    #[must_use]
    pub fn pack(self) -> u64 {
        1 << 40 | u64::from(u32::from_le_bytes(self.device)) | u64::from(self.value) << 32
    }

    #[must_use]
    pub fn unpack(v: u64) -> Option<Self> {
        (v & 1 << 40 != 0).then(|| Self { device: (v as u32).to_le_bytes(), value: (v >> 32) as u8 })
    }
}

fn first_notify(body: &[u8]) -> Option<Target> {
    let mut i = 0;
    while i < body.len() {
        if body[i] == NOTIFY_OP
            && let Some((device, used)) = name_string(&body[i + 1..])
            && let Some([BYTE_PREFIX, value]) = body.get(i + 1 + used..i + 3 + used)
        {
            return Some(Target { device, value: *value });
        }
        i += 1;
    }
    None
}

/// Every `_Qxx` method in `aml`, with the first device it notifies (`None` for a
/// handler that notifies nothing a byte-valued `Notify` names).
pub fn for_each_query(aml: &[u8], mut f: impl FnMut(u8, Option<Target>)) {
    let mut i = 0;
    while i + 1 < aml.len() {
        if aml[i] == METHOD_OP
            && let Some((len, used)) = pkg_length(&aml[i + 1..])
        {
            let name_at = i + 1 + used;
            let end = i + 1 + len;
            if let Some([b'_', b'Q', h, l, _flags]) = aml.get(name_at..name_at + 5)
                && end <= aml.len()
                && end > name_at + 5
                && let (Some(h), Some(l)) = (hex(*h), hex(*l))
            {
                f(h << 4 | l, first_notify(&aml[name_at + 5..end]));
            }
        }
        i += 1;
    }
}

/// What one `_Qxx` body notifies, if it is one of ours.
fn classify_body(body: &[u8]) -> Option<Event> {
    let mut i = 0;
    while i < body.len() {
        if body[i] == NOTIFY_OP
            && let Some((last, used)) = name_string(&body[i + 1..])
        {
            let v = i + 1 + used;
            let value = match body.get(v..v + 2) {
                Some([BYTE_PREFIX, x]) => Some(*x),
                _ => None,
            };
            match (value, &last) {
                (Some(0x86), l) if l.starts_with(b"LCD") => return Some(Event::BrightnessUp),
                (Some(0x87), l) if l.starts_with(b"LCD") => return Some(Event::BrightnessDown),
                (Some(0x80), l) if l.starts_with(b"LID") => return Some(Event::Lid),
                _ => {}
            }
        }
        i += 1;
    }
    None
}

/// Scan AML bytes (a DSDT or SSDT body) for `_Qxx` methods that notify the panel's
/// brightness or the lid, merging into `map`. The first method found for an event wins.
pub fn scan(aml: &[u8], map: &mut QueryMap) {
    let mut i = 0;
    while i + 1 < aml.len() {
        if aml[i] != METHOD_OP {
            i += 1;
            continue;
        }
        let Some((len, used)) = pkg_length(&aml[i + 1..]) else {
            i += 1;
            continue;
        };
        let name_at = i + 1 + used;
        let end = i + 1 + len;
        // `_Qxx`, a flags byte, then the body; a method this short is not a real one.
        match aml.get(name_at..name_at + 5) {
            Some([b'_', b'Q', h, l, _flags]) if end <= aml.len() && end > name_at + 5 => {
                if let (Some(h), Some(l)) = (hex(*h), hex(*l)) {
                    let q = h << 4 | l;
                    let slot = match classify_body(&aml[name_at + 5..end]) {
                        Some(Event::BrightnessUp) => &mut map.brightness_up,
                        Some(Event::BrightnessDown) => &mut map.brightness_down,
                        Some(Event::Lid) => &mut map.lid,
                        None => {
                            i += 1;
                            continue;
                        }
                    };
                    if slot.is_none() && q != 0 {
                        *slot = Some(q);
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
}

/// Does `aml` declare an ACPI EC (`PNP0C09`) whose `_CRS` is the standard data port
/// `0x62` and command port `0x66`?
///
/// The kernel's EC device is fixed at those ports
/// (`akuma_port::ACPI_EC`), so it is only used on a machine whose table says so.
#[must_use]
pub fn declares_standard_ports(aml: &[u8]) -> bool {
    // EisaId ("PNP0C09") as AML: DWordConst 0x090CD041.
    const PNP0C09: [u8; 5] = [0x0C, 0x41, 0xD0, 0x0C, 0x09];
    // IO (Decode16, port, port, 1, 1): the small IO descriptor.
    const IO62: [u8; 8] = [0x47, 0x01, 0x62, 0x00, 0x62, 0x00, 0x01, 0x01];
    const IO66: [u8; 8] = [0x47, 0x01, 0x66, 0x00, 0x66, 0x00, 0x01, 0x01];
    let find = |hay: &[u8], n: &[u8]| hay.windows(n.len()).position(|w| w == n);
    let mut from = 0;
    while let Some(p) = find(&aml[from..], &PNP0C09) {
        let at = from + p;
        let win = &aml[at..(at + 256).min(aml.len())];
        if find(win, &IO62).is_some() && find(win, &IO66).is_some() {
            return true;
        }
        from = at + 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec;
    use std::vec::Vec;

    /// `Method (_Qxx, 0, NotSerialized) { Notify (<target>, value) }`.
    fn method(q: &[u8; 2], target: &[u8], value: u8) -> Vec<u8> {
        let mut body = vec![b'_', b'Q', q[0], q[1], 0x00, NOTIFY_OP];
        body.extend_from_slice(target);
        body.extend_from_slice(&[BYTE_PREFIX, value]);
        let len = body.len() + 2;
        let mut m = vec![METHOD_OP, 0x40 | (len & 0x0F) as u8, (len >> 4) as u8];
        m.extend(body);
        m
    }

    /// `^^^GPPA.VGA.LCD`, yoga7's spelling.
    const LCD: &[u8] = b"^^^\x2F\x03GPPAVGA_LCD_";

    #[test]
    fn yoga7_shape_maps_up_down_lid() {
        let aml = [
            method(b"11", LCD, 0x87),
            method(b"12", LCD, 0x86),
            method(b"15", b"LID0", 0x80),
            method(b"1D", b"\\_PR_C004", 0x80), // processor notify: not ours
        ]
        .concat();
        let mut m = QueryMap::default();
        scan(&aml, &mut m);
        assert_eq!(m, QueryMap { brightness_up: Some(0x12), brightness_down: Some(0x11), lid: Some(0x15) });
        assert_eq!(m.classify(0x12), Some(Event::BrightnessUp));
        assert_eq!(m.classify(0x1D), None);
        assert_eq!(m.classify(0), None);
    }

    #[test]
    fn device_specific_values_on_other_devices_are_not_brightness() {
        let aml = [method(b"20", b"\\_SB_BAT0", 0x86), method(b"21", b"FAN0", 0x87)].concat();
        let mut m = QueryMap::default();
        scan(&aml, &mut m);
        assert!(m.is_empty());
    }

    #[test]
    fn every_query_is_reported_with_what_it_notifies() {
        let aml = [method(b"15", b"LID0", 0x80), method(b"37", b"\\\x2E_SB_ADP0", 0x80), method(b"1D", b"BAT0", 0x81)].concat();
        let mut seen = Vec::new();
        for_each_query(&aml, |q, t| seen.push((q, t)));
        assert_eq!(
            seen,
            [
                (0x15, Some(Target { device: *b"LID0", value: 0x80 })),
                (0x37, Some(Target { device: *b"ADP0", value: 0x80 })),
                (0x1D, Some(Target { device: *b"BAT0", value: 0x81 })),
            ]
        );
        for (_, t) in seen {
            let t = t.unwrap();
            assert_eq!(Target::unpack(t.pack()), Some(t));
        }
        assert_eq!(Target::unpack(0), None);
    }

    #[test]
    fn standard_ec_ports() {
        let mut ec = vec![0x5B, 0x82, 0x20, b'E', b'C', b'0', b'_', 0x08, b'_', b'H', b'I', b'D'];
        ec.extend_from_slice(&[0x0C, 0x41, 0xD0, 0x0C, 0x09]);
        ec.extend_from_slice(&[0x47, 0x01, 0x62, 0x00, 0x62, 0x00, 0x01, 0x01]);
        ec.extend_from_slice(&[0x47, 0x01, 0x66, 0x00, 0x66, 0x00, 0x01, 0x01]);
        assert!(declares_standard_ports(&ec));
        let moved: Vec<u8> = ec.iter().map(|&b| if b == 0x66 { 0x6A } else { b }).collect();
        assert!(!declares_standard_ports(&moved));
        assert!(!declares_standard_ports(&ec[17..]), "ports without PNP0C09");
    }

    /// Against a real table: `AKUMA_DSDT=/path/to/DSDT cargo test -p akuma-power --
    /// --ignored ecq_real_table --nocapture`.
    #[test]
    #[ignore = "needs AKUMA_DSDT"]
    fn ecq_real_table() {
        let t = std::fs::read(std::env::var("AKUMA_DSDT").unwrap()).unwrap();
        let mut m = QueryMap::default();
        scan(&t[36..], &mut m);
        std::println!("{m:?} standard_ports={}", declares_standard_ports(&t[36..]));
    }
}
