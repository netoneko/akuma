//! The ACPI pad scan against hand-assembled AML.

extern crate std;
use std::vec;
use std::borrow::ToOwned;
use std::vec::Vec;

use crate::acpi::*;

/// `I2cSerialBusV2 (addr, ControllerInitiated, 400000, AddressingMode7Bit,
/// source, 0, ResourceConsumer, , Exclusive)` as iasl emits it.
fn i2c_desc(addr: u16, source: &[u8]) -> Vec<u8> {
    let len = 15 + source.len() + 1;
    let mut b = vec![0x8E, len as u8, (len >> 8) as u8, 2, 0, 1, 0x02, 0, 0, 1, 6, 0];
    b.extend_from_slice(&400_000u32.to_le_bytes());
    b.extend_from_slice(&addr.to_le_bytes());
    b.extend_from_slice(source);
    b.push(0);
    b
}

/// `Name (_HID, "<hid>")`.
fn name_hid(hid: &[u8]) -> Vec<u8> {
    let mut b = vec![0x08, b'_', b'H', b'I', b'D', 0x0D];
    b.extend_from_slice(hid);
    b.push(0);
    b
}

/// `Name (SBFB, ResourceTemplate () { <descs> })`.
fn name_template(descs: &[Vec<u8>]) -> Vec<u8> {
    let mut body: Vec<u8> = descs.concat();
    body.extend_from_slice(&[0x79, 0x00]);
    let mut b = vec![0x08, b'S', b'B', b'F', b'B', 0x11];
    let inner = 2 + body.len(); // ByteConst size prefix + bytes
    b.extend(pkg(inner));
    b.extend_from_slice(&[0x0A, body.len() as u8]);
    b.extend(body);
    b
}

/// A two-byte PkgLength covering `body` plus itself.
fn pkg(body: usize) -> Vec<u8> {
    let len = body + 2;
    vec![0x40 | (len & 0x0F) as u8, (len >> 4) as u8]
}

/// `Device (<seg>) { <parts> }`.
fn device(seg: &[u8; 4], parts: &[Vec<u8>]) -> Vec<u8> {
    let mut body = seg.to_vec();
    body.extend(parts.concat());
    let mut b = vec![0x5B, 0x82];
    b.extend(pkg(body.len()));
    b.extend(body);
    b
}

fn locate(aml: &[u8]) -> (&'static KnownPad, usize) {
    find_known(aml).expect("pad named")
}

#[test]
fn descriptor_decodes() {
    let d = i2c_desc(0x2C, b"\\_SB.I2CA");
    let bus = parse_i2c_serial_bus(&d).unwrap();
    assert_eq!(bus.addr, 0x2C);
    assert!(!bus.ten_bit);
    assert_eq!(bus.speed_hz, 400_000);
    assert_eq!(bus.source(), b"\\_SB.I2CA");
}

#[test]
fn descriptor_rejects_non_i2c_and_garbage() {
    let mut d = i2c_desc(0x2C, b"\\_SB.I2CA");
    d[5] = 2; // SPI
    assert!(parse_i2c_serial_bus(&d).is_none());
    let mut d = i2c_desc(0x2C, b"\\_SB.I2CA");
    d[12..16].copy_from_slice(&0u32.to_le_bytes()); // 0 Hz
    assert!(parse_i2c_serial_bus(&d).is_none());
    let mut d = i2c_desc(0x2C, b"\\_SB.I2CA");
    d[1] = 200; // runs past the buffer
    assert!(parse_i2c_serial_bus(&d).is_none());
    let d = i2c_desc(0x80, b"\\_SB.I2CA"); // not 7-bit
    assert!(parse_i2c_serial_bus(&d).is_none());
    assert!(parse_i2c_serial_bus(&[0x8E, 0, 0]).is_none());
}

#[test]
fn yoga7_shape_finds_synaptics_address() {
    let aml = [
        vec![0x10, 0x20], // stray bytes before
        device(b"TPD0", &[
            name_hid(b"SYNA2BA6"),
            name_template(&[i2c_desc(0x2C, b"\\_SB.I2CA")]),
        ]),
    ]
    .concat();
    let (pad, at) = locate(&aml);
    assert_eq!(pad.hid, b"SYNA2BA6");
    let c = candidates(&aml, at, pad);
    assert_eq!(c.as_slice(), &[0x2C]);
    assert_eq!(c.first.unwrap().source(), b"\\_SB.I2CA");
    assert_eq!(desc_registers(pad.desc_register), [0x0020, 0x0001]);
}

#[test]
fn neighbouring_touchscreen_is_not_a_candidate() {
    let aml = [
        device(b"TCS0", &[name_hid(b"GXTP7936"), name_template(&[i2c_desc(0x14, b"\\_SB.I2CB")])]),
        device(b"TPD0", &[name_hid(b"SYNA2BA6"), name_template(&[i2c_desc(0x15, b"\\_SB.I2CA")])]),
        device(b"TCS1", &[name_hid(b"GXTP7937"), name_template(&[i2c_desc(0x5D, b"\\_SB.I2CB")])]),
    ]
    .concat();
    let (pad, at) = locate(&aml);
    let c = candidates(&aml, at, pad);
    // The device's own address, then the table default; never 0x14 or 0x5D.
    assert_eq!(c.as_slice(), &[0x15, 0x2C]);
}

#[test]
fn template_before_the_name_and_several_vendors() {
    // A Lenovo-style device whose `_CRS` picks between vendors' templates,
    // one declared before `_HID`.
    let aml = device(b"TPD0", &[
        name_template(&[i2c_desc(0x15, b"\\_SB.I2CA")]),
        name_hid(b"SYNA2BA6"),
        name_template(&[i2c_desc(0x2C, b"\\_SB.I2CA")]),
    ]);
    let (pad, at) = locate(&aml);
    assert_eq!(candidates(&aml, at, pad).as_slice(), &[0x2C, 0x15]);
}

#[test]
fn no_template_falls_back_to_default() {
    let aml = device(b"TPD0", &[name_hid(b"GXTP5100")]);
    let (pad, at) = locate(&aml);
    let c = candidates(&aml, at, pad);
    assert_eq!(c.as_slice(), &[0x5D]);
    assert!(c.first.is_none());
    assert_eq!(desc_registers(pad.desc_register), [0x0001, 0x0020]);
}

#[test]
fn name_in_a_window_cut_before_its_device() {
    // The kernel reads a window around the name; if the `Device ()` opcode
    // is outside it, the scan stops at the next device.
    let full = [
        device(b"TPD0", &[name_hid(b"SYNA2BA6"), name_template(&[i2c_desc(0x2C, b"\\_SB.I2CA")])]),
        device(b"TCS0", &[name_hid(b"GXTP7936"), name_template(&[i2c_desc(0x14, b"\\_SB.I2CB")])]),
    ]
    .concat();
    let cut = &full[4..];
    let (pad, at) = locate(cut);
    assert_eq!(candidates(cut, at, pad).as_slice(), &[0x2C]);
}

#[test]
fn exact_names_only() {
    assert!(find_known(b"xxGXTP7936yy").is_none());
    assert!(find_known(b"SYNA2BA").is_none());
    assert_eq!(find_known(b"..GXTP5100").unwrap().1, 2);
}

/// `fixtures/yoga-shape.aml`, compiled by iasl from `yoga-shape.asl`: a
/// Lenovo-shaped pad whose `_CRS` is a method choosing between two vendors'
/// templates, between two touchscreens on the same and another controller.
const IASL_SSDT: &[u8] = include_bytes!("../fixtures/yoga-shape.aml");

#[test]
fn iasl_output_scans_like_the_hand_assembly() {
    let (pad, at) = find_known(IASL_SSDT).expect("SYNA2BA6 in the SSDT");
    assert_eq!(pad.hid, b"SYNA2BA6");
    let c = candidates(IASL_SSDT, at, pad);
    // Both of the pad's own templates, declared order (both after `_HID`);
    // neither touchscreen's 0x14 nor 0x10; the default is already listed.
    assert_eq!(c.as_slice(), &[0x2C, 0x15]);
    let bus = c.first.unwrap();
    assert_eq!(bus.source(), b"\\_SB.I2CA");
    assert_eq!(bus.speed_hz, 400_000);
}

/// A real table, outside the tree: `AKUMA_DSDT=/path/to/DSDT cargo test -p
/// akuma-i2c-hid -- --ignored scan_real_table --nocapture`. Scans it the way
/// the kernel does (a 512-byte-before / 3584-byte-after window around the
/// first known name, after the 36-byte header) and prints the candidates.
#[test]
#[ignore = "needs AKUMA_DSDT"]
fn scan_real_table() {
    let path = std::env::var("AKUMA_DSDT").expect("AKUMA_DSDT");
    let t = std::fs::read(path).unwrap();
    let body = &t[36..];
    let (pad, at) = find_known(body).expect("a known pad");
    let start = at.saturating_sub(512);
    let end = (at + 3584).min(body.len());
    let c = candidates(&body[start..end], at - start, pad);
    std::println!(
        "{} candidates {:x?} first {:?}",
        core::str::from_utf8(pad.hid).unwrap(),
        c.as_slice(),
        c.first.map(|b| (b.addr, core::str::from_utf8(b.source()).unwrap().to_owned()))
    );
}
