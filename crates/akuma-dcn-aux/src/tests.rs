//! The engine against the 2026-11-29 capture of `amdgpu` on yoga7: register reads answered
//! with the values Linux saw, every write compared with what Linux wrote.

use std::collections::{BTreeMap, VecDeque};
use std::vec::Vec;

use crate::dcn36::*;
use crate::dpcd;
use crate::{AuxError, Bus, Engine};

/// Reads answered from a per-register script; a register whose script ran out keeps
/// answering its last value. Writes are logged.
#[derive(Default)]
struct Replay {
    reads: BTreeMap<u32, VecDeque<u32>>,
    last: BTreeMap<u32, u32>,
    writes: Vec<(u32, u32)>,
    delays: u32,
}

impl Replay {
    fn on(mut self, reg: u32, values: &[u32]) -> Self {
        self.reads.entry(reg).or_default().extend(values);
        self
    }
}

impl Bus for Replay {
    fn read(&mut self, index: u32) -> u32 {
        let v = self.reads.get_mut(&index).and_then(VecDeque::pop_front);
        let v = v.or_else(|| self.last.get(&index).copied()).unwrap_or(0);
        self.last.insert(index, v);
        v
    }
    fn write(&mut self, index: u32, value: u32) {
        self.writes.push((index, value));
    }
    fn delay_us(&mut self, _: u32) {
        self.delays += 1;
    }
}

/// The idle engine as the capture found it, before one transaction.
fn idle_engine() -> Replay {
    Replay::default()
        .on(AUX_CONTROL, &[0x0104_0001])
        .on(AUX_ARB_CONTROL, &[0x0000_0004, 0x0000_0004])
        .on(AUX_INTERRUPT_CONTROL, &[0x0000_0040])
        .on(AUX_SW_CONTROL, &[0x0004_0000])
}

#[test]
fn the_backlight_write_is_the_captured_sequence() {
    // 273576 mnits = a8 2c 04: the value `amdgpu` wrote for `brightness=300000`.
    let bus = idle_engine()
        .on(AUX_SW_STATUS, &[0x6200_0000; 25])
        .on(AUX_SW_STATUS, &[0x0100_0001])
        .on(AUX_SW_DATA, &[0x0000_0001]);
    let mut e = Engine::new(bus);
    e.write(dpcd::SOURCE_LUMINANCE, &dpcd::source_luminance(273_576)).unwrap();
    // Linux's writes to the AUX block for that transaction, in order (the capture's
    // `wreg` lines at 0x5411..=0x5416).
    let linux: &[(u32, u32)] = &[
        (AUX_ARB_CONTROL, 0x0001_0000),
        (AUX_INTERRUPT_CONTROL, 0x0000_0042),
        (AUX_SW_CONTROL, 0x000a_0000),
        (AUX_SW_DATA, 0x8000_8000),
        (AUX_SW_DATA, 0x0000_0300),
        (AUX_SW_DATA, 0x0000_2000),
        (AUX_SW_DATA, 0x0000_0500),
        (AUX_SW_DATA, 0x0000_a800),
        (AUX_SW_DATA, 0x0000_2c00),
        (AUX_SW_DATA, 0x0000_0400),
        (AUX_SW_DATA, 0x0000_0000),
        (AUX_SW_DATA, 0x0000_3200),
        (AUX_SW_DATA, 0x0000_0000),
        (AUX_SW_CONTROL, 0x000a_0001),
        (AUX_SW_DATA, 0x0000_0000),
        (AUX_SW_DATA, 0x8000_0000),
        (AUX_SW_DATA, 0x8000_0001),
        (AUX_ARB_CONTROL, 0x0002_0004),
    ];
    assert_eq!(e.bus.writes, linux);
}

#[test]
fn the_luminance_read_back_is_the_captured_sequence() {
    // One byte of `0x734` read: `a8`, the low byte of 273576.
    let bus = idle_engine()
        .on(AUX_SW_STATUS, &[0x6200_0000; 21])
        .on(AUX_SW_STATUS, &[0x0200_0001])
        .on(AUX_SW_DATA, &[0x0000_0001, 0x0001_a801]);
    let mut e = Engine::new(bus);
    let mut b = [0u8; 1];
    e.read(dpcd::TARGET_LUMINANCE, &mut b).unwrap();
    assert_eq!(b, [0xa8]);
    // Linux's request writes are identical; its three reply-select writes carried the
    // previous byte in bits 8..=15 (read-modify-write), which the engine leaves at 0.
    let mask = |v: u32| v & !0xFF00;
    let got: Vec<(u32, u32)> = e.bus.writes.iter().map(|&(r, v)| (r, if r == AUX_SW_DATA { mask(v) } else { v })).collect();
    let linux: &[(u32, u32)] = &[
        (AUX_ARB_CONTROL, 0x0001_0000),
        (AUX_INTERRUPT_CONTROL, 0x0000_0042),
        (AUX_SW_CONTROL, 0x0004_0000),
        (AUX_SW_DATA, mask(0x8000_9000)),
        (AUX_SW_DATA, mask(0x0000_0700)),
        (AUX_SW_DATA, mask(0x0000_3400)),
        (AUX_SW_DATA, mask(0x0000_0000)),
        (AUX_SW_CONTROL, 0x0004_0001),
        (AUX_SW_DATA, mask(0x0000_a800)),
        (AUX_SW_DATA, mask(0x8000_a800)),
        (AUX_SW_DATA, mask(0x8000_a801)),
        (AUX_ARB_CONTROL, 0x0002_0004),
    ];
    assert_eq!(got, linux);
    // ...and the header bytes themselves: native read (9), address 0x00734, length 1.
    let header: Vec<u8> = e.bus.writes[3..7].iter().map(|&(_, v)| (v >> 8) as u8).collect();
    assert_eq!(header, [0x90, 0x07, 0x34, 0x00]);
}

#[test]
fn a_disabled_engine_is_not_touched() {
    let mut e = Engine::new(Replay::default().on(AUX_CONTROL, &[0]));
    assert_eq!(e.write(0x320, &[1]), Err(AuxError::Disabled));
    assert_eq!(e.bus.writes, []);
}

#[test]
fn firmware_holding_the_engine_times_out_and_withdraws() {
    // Owner bits read "not software" for ever.
    let mut e = Engine::new(Replay::default().on(AUX_CONTROL, &[1]).on(AUX_ARB_CONTROL, &[0x8]));
    assert_eq!(e.write(0x320, &[1]), Err(AuxError::ArbitrationTimeout));
    assert_eq!(e.bus.writes.first(), Some(&(AUX_ARB_CONTROL, 0x0001_0000)));
    assert_eq!(e.bus.writes.last(), Some(&(AUX_ARB_CONTROL, 0x8 | 0x0002_0000)));
    assert!(e.bus.writes.iter().all(|&(r, _)| r == AUX_ARB_CONTROL), "no request without the engine");
}

#[test]
fn no_done_flag_is_a_timeout_and_the_engine_is_released() {
    let bus = idle_engine().on(AUX_SW_STATUS, &[0x6200_0000]);
    let mut e = Engine::new(bus);
    let mut b = [0u8; 1];
    assert_eq!(e.read(0x734, &mut b), Err(AuxError::Timeout));
    assert_eq!(e.bus.writes.last().map(|w| w.0), Some(AUX_ARB_CONTROL));
}

#[test]
fn nack_and_defer_replies() {
    let bus = idle_engine().on(AUX_SW_STATUS, &[0x0100_0001]).on(AUX_SW_DATA, &[0x1000]);
    let mut e = Engine::new(bus);
    assert_eq!(e.write(0x320, &[1]), Err(AuxError::Nack));

    // Defer every time: seven attempts, then give up.
    let bus = idle_engine().on(AUX_SW_STATUS, &[0x0100_0001]).on(AUX_SW_DATA, &[0x2000]);
    let mut e = Engine::new(bus);
    assert_eq!(e.write(0x320, &[1]), Err(AuxError::Deferred));
    let gos = e.bus.writes.iter().filter(|&&(r, v)| r == AUX_SW_CONTROL && v & 1 != 0).count();
    assert_eq!(gos as u32, Engine::<Replay>::DEFER_RETRIES);
}

#[test]
fn short_reply_is_refused() {
    // Asked for 3 bytes, the status says 2 arrived (ack + 1).
    let bus = idle_engine().on(AUX_SW_STATUS, &[0x0200_0001]).on(AUX_SW_DATA, &[0x0001]);
    let mut e = Engine::new(bus);
    let mut b = [0u8; 3];
    assert_eq!(e.read(0x734, &mut b), Err(AuxError::BadReply));
}

#[test]
fn bad_requests_touch_nothing() {
    let mut e = Engine::new(idle_engine());
    assert_eq!(e.write(0x10_0000, &[1]), Err(AuxError::BadRequest));
    assert_eq!(e.write(0x320, &[]), Err(AuxError::BadRequest));
    assert_eq!(e.read(0x0, &mut [0u8; 17]), Err(AuxError::BadRequest));
    assert_eq!(e.bus.writes, []);
}

#[test]
fn luminance_encoding_matches_the_capture() {
    assert_eq!(dpcd::source_luminance(273_576), [0xa8, 0x2c, 0x04, 0x00, 0x32, 0x00]);
    assert_eq!(dpcd::luminance([0xa8, 0x2c, 0x04]), 273_576);
    // Linux's `actual_brightness` at its max: `04 fc 05`.
    assert_eq!(dpcd::luminance([0x04, 0xfc, 0x05]), 392_196);
    assert_eq!(dpcd::source_luminance(u32::MAX)[..3], [0xff, 0xff, 0xff]);
}

#[test]
fn yoga7_panel_caps_qualify() {
    // 0x000 = 14, 0x700 = 05, 0x701 = 9b, 0x702 = 86, 0x721 = 01, read under Pop.
    let caps = dpcd::Caps { dpcd_rev: 0x14, edp_rev: 0x05, cap1: 0x9b, bl_cap: 0x86, mode: 0x01 };
    assert!(caps.aux_luminance());
    assert!(!dpcd::Caps { bl_cap: 0x01, ..caps }.aux_luminance(), "PWM-only panel");
    assert!(!dpcd::Caps { edp_rev: 0x04, ..caps }.aux_luminance(), "pre-1.5 eDP: unmeasured");
}
