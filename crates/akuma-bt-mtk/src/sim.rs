// SPDX-License-Identifier: BSD-2-Clause
//! A simulated MT79xx control endpoint, for the bring-up's host tests.
//!
//! It answers the vendor register reads from a table, keeps UHW registers,
//! decodes every `0xfc6f` WMT command it is sent, and makes the matching
//! `0xe4` event available to the vendor control-IN poll after a configurable
//! number of empty polls — the shape the upstream code's comments describe.

extern crate std;

use std::collections::BTreeMap;
use std::vec::Vec;

use crate::{Bus, regs, wmt};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WmtCmd {
    pub op: u8,
    pub flag: u8,
    pub data: Vec<u8>,
}

pub struct Sim {
    pub chip_regs: BTreeMap<u32, u32>,
    pub uhw: BTreeMap<u32, u32>,
    pub uhw_writes: Vec<(u32, u32)>,
    pub log: Vec<WmtCmd>,
    /// Section download queries answered "already done" (by query index).
    pub done_sections: Vec<usize>,
    /// Empty polls before each event appears.
    pub latency: u32,
    /// Answer every event with this op instead (a confused controller).
    pub wrong_op: Option<u8>,
    /// Never answer WMT at all.
    pub mute: bool,
    pending: Option<(u32, Vec<u8>)>,
    queries: usize,
    pub delayed_us: u64,
}

impl Sim {
    pub fn mt7925() -> Self {
        let mut chip_regs = BTreeMap::new();
        chip_regs.insert(regs::LEGACY_ID, 0);
        chip_regs.insert(regs::DEV_ID, 0x7925);
        chip_regs.insert(regs::FW_VERSION, 0);
        chip_regs.insert(regs::FW_FLAVOR, 0);
        let mut uhw = BTreeMap::new();
        uhw.insert(regs::BT_MISC, regs::BT_RST_DONE);
        Self {
            chip_regs,
            uhw,
            uhw_writes: Vec::new(),
            log: Vec::new(),
            done_sections: Vec::new(),
            latency: 3,
            wrong_op: None,
            mute: false,
            pending: None,
            queries: 0,
            delayed_us: 0,
        }
    }

    fn answer(&mut self, op: u8, flag: u8, data: &[u8]) {
        let (ev_flag, extra): (u8, Vec<u8>) = match op {
            wmt::op::PATCH_DWNLD if flag == 0 => {
                let done = self.done_sections.contains(&self.queries);
                self.queries += 1;
                (if done { 2 } else { 0 }, Vec::new())
            }
            wmt::op::FUNC_CTRL => (0, if data == [1] { std::vec![0x04, 0x04] } else { std::vec![0, 0] }),
            _ => (0, Vec::new()),
        };
        let op = self.wrong_op.unwrap_or(op);
        let mut ev = std::vec![wmt::HCI_EV_WMT, 0, 0x02, op, 0, 0, ev_flag];
        ev.extend_from_slice(&extra);
        ev[1] = (ev.len() - 2) as u8;
        let dlen = ((ev.len() - 6) as u16).to_le_bytes();
        ev[4] = dlen[0];
        ev[5] = dlen[1];
        if !self.mute {
            self.pending = Some((self.latency, ev));
        }
    }
}

impl Bus for Sim {
    type Error = &'static str;

    fn control(&mut self, setup: [u8; 8], data: &mut [u8]) -> Result<usize, Self::Error> {
        let value = u16::from_le_bytes([setup[2], setup[3]]);
        let index = u16::from_le_bytes([setup[4], setup[5]]);
        let reg = (u32::from(value) << 16) | u32::from(index);
        match (setup[0], setup[1]) {
            (0x20, 0) => {
                let opcode = u16::from_le_bytes([data[0], data[1]]);
                assert_eq!(usize::from(data[2]) + 3, data.len(), "HCI length");
                assert_eq!(opcode, wmt::HCI_OPCODE, "only WMT goes over control during setup");
                let p = &data[3..];
                assert_eq!(p[0], 1, "dir");
                let dlen = usize::from(u16::from_le_bytes([p[2], p[3]]));
                assert_eq!(dlen, p.len() - 4, "WMT dlen counts the flag byte");
                assert!(self.pending.is_none(), "a WMT command sent before the last one's event was read");
                let cmd = WmtCmd { op: p[1], flag: p[4], data: p[5..].to_vec() };
                self.answer(cmd.op, cmd.flag, &cmd.data);
                self.log.push(cmd);
                Ok(data.len())
            }
            (0xc0, 0x63) => {
                let v = *self.chip_regs.get(&reg).ok_or("unknown chip register")?;
                data[..4].copy_from_slice(&v.to_le_bytes());
                Ok(4)
            }
            (0xde, 0x01) => {
                data[..4].copy_from_slice(&self.uhw.get(&reg).copied().unwrap_or(0).to_le_bytes());
                Ok(4)
            }
            (0x5e, 0x02) => {
                let v = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
                self.uhw.insert(reg, v);
                self.uhw_writes.push((reg, v));
                Ok(4)
            }
            (0xc0, 0x01) => {
                assert_eq!(setup, regs::WMT_EVENT);
                match self.pending.take() {
                    Some((0, ev)) => {
                        data[..ev.len()].copy_from_slice(&ev);
                        Ok(ev.len())
                    }
                    Some((n, ev)) => {
                        self.pending = Some((n - 1, ev));
                        Ok(0)
                    }
                    None => Ok(0),
                }
            }
            _ => Err("unexpected control request"),
        }
    }

    fn delay_us(&mut self, us: u32) {
        self.delayed_us += u64::from(us);
    }
}

/// A synthetic `_hdr.bin`: `sizes[i]` bytes in section `i` (0 = no download).
pub fn firmware(sizes: &[u32]) -> Vec<u8> {
    let maps = 96 + 64 * sizes.len();
    let mut f = std::vec![0u8; maps];
    f[..14].copy_from_slice(b"20260605000000");
    f[44..48].copy_from_slice(&(sizes.len() as u32).to_le_bytes());
    for (i, &s) in sizes.iter().enumerate() {
        let off = f.len() as u32;
        let m = 96 + 64 * i;
        f[m..m + 4].copy_from_slice(&(i as u32 + 1).to_le_bytes());
        f[m + 4..m + 8].copy_from_slice(&off.to_le_bytes());
        f[m + 8..m + 12].copy_from_slice(&s.to_le_bytes());
        f[m + 12..m + 16].copy_from_slice(&(0x0090_0000 + i as u32).to_le_bytes());
        f[m + 16..m + 20].copy_from_slice(&s.to_le_bytes());
        f.extend((0..s).map(|k| (k as u8) ^ (i as u8)));
    }
    f
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
    use crate::setup::{self, Config};

    fn run(sim: &mut Sim, file: &[u8]) -> Result<setup::Report, Error<&'static str>> {
        let mut name = std::string::String::new();
        let r = setup::setup(sim, &Config::default(), |p| {
            name = p.into();
            Some(file)
        });
        assert_eq!(name, "mediatek/mt7925/BT_RAM_CODE_MT7925_1_1_hdr.bin");
        r
    }

    #[test]
    fn cold_controller_gets_every_section_in_250_byte_chunks() {
        let file = firmware(&[600, 0, 250]);
        let mut sim = Sim::mt7925();
        let r = run(&mut sim, &file).unwrap();
        assert_eq!((r.sections_sent, r.sections_skipped), (2, 0));
        let ops: Vec<(u8, u8, usize)> = sim.log.iter().map(|c| (c.op, c.flag, c.data.len())).collect();
        assert_eq!(
            ops,
            [
                (1, 0, 53), // query section 0
                (1, 1, 250),
                (1, 2, 250),
                (1, 3, 100),
                (1, 0, 53), // section 1 has no download; section 2:
                (1, 1, 250), // one chunk goes as "first", as upstream
                (6, 0, 1),  // function on
            ]
        );
        // The query is legacy mode then the section's bin_info_spec.
        assert_eq!(sim.log[0].data[0], 0);
        assert_eq!(&sim.log[0].data[1..], &file[96 + 12..96 + 64]);
        // The chunks are the section's bytes, in order.
        let sent: Vec<u8> = sim.log[1..4].iter().flat_map(|c| c.data.clone()).collect();
        let off = u32::from_le_bytes(file[100..104].try_into().unwrap()) as usize;
        assert_eq!(sent, file[off..off + 600]);
        assert_eq!(sim.uhw_writes, [(regs::EP_RST_OPT, regs::EP_RST_IN_OUT_OPT)]);
        assert_eq!(r.header.datetime_str(), "20260605000000");
    }

    #[test]
    fn warm_controller_skips_sections_it_has() {
        let file = firmware(&[600, 300]);
        let mut sim = Sim::mt7925();
        sim.done_sections = std::vec![0, 1];
        let r = run(&mut sim, &file).unwrap();
        assert_eq!((r.sections_sent, r.sections_skipped), (0, 2));
        assert_eq!(sim.log.len(), 3);
    }

    #[test]
    fn a_silent_controller_times_out() {
        let file = firmware(&[10]);
        let mut sim = Sim::mt7925();
        sim.mute = true;
        assert_eq!(run(&mut sim, &file), Err(Error::WmtTimeout(wmt::op::PATCH_DWNLD)));
    }

    #[test]
    fn an_event_for_another_op_is_an_error() {
        let file = firmware(&[10]);
        let mut sim = Sim::mt7925();
        sim.wrong_op = Some(wmt::op::FUNC_CTRL);
        assert_eq!(run(&mut sim, &file), Err(Error::WmtWrongOp(1, 6)));
    }

    #[test]
    fn an_unknown_chip_is_refused_before_any_wmt() {
        let mut sim = Sim::mt7925();
        sim.chip_regs.insert(regs::DEV_ID, 0x7902);
        let r = setup::setup(&mut sim, &Config::default(), |_| -> Option<&[u8]> { panic!("opened firmware") });
        assert_eq!(r, Err(Error::Unsupported(0x7902)));
        assert_eq!(sim.log, []);
    }

    #[test]
    fn a_section_past_the_end_of_the_file_is_refused() {
        let mut file = firmware(&[600]);
        file.truncate(file.len() - 1);
        let mut sim = Sim::mt7925();
        assert_eq!(run(&mut sim, &file), Err(Error::Firmware("section runs past the end of the firmware")));
        assert_eq!(sim.log, []);
    }

    #[test]
    fn mt7925_subsys_reset_sequence() {
        let mut sim = Sim::mt7925();
        sim.uhw.insert(regs::BT_RESET_REG_CONNV3, 0x0000_ff00);
        assert_eq!(setup::subsys_reset(&mut sim, 0x7925), Ok(0x7925));
        assert_eq!(
            sim.uhw_writes,
            [
                (regs::BT_RESET_REG_CONNV3, 0x0000_ff20),
                (regs::BT_RESET_REG_CONNV3, 0x0000_2020),
                (regs::EP_RST_OPT, regs::EP_RST_IN_OUT_OPT),
                (regs::BT_RESET_REG_CONNV3, 0x0000_2021),
                (regs::UDMA_INT_STA_BT, 0xff),
                (regs::UDMA_INT_STA_BT1, 0xff),
            ]
        );
    }

    #[test]
    fn a_reset_that_never_finishes_says_so() {
        let mut sim = Sim::mt7925();
        sim.uhw.insert(regs::BT_MISC, 0);
        assert_eq!(setup::subsys_reset(&mut sim, 0x7925), Err(Error::ResetTimeout));
        assert!(sim.delayed_us >= 1_000_000);
    }

    #[test]
    fn shutdown_switches_the_function_off() {
        let mut sim = Sim::mt7925();
        setup::shutdown(&mut sim, &Config::default()).unwrap();
        assert_eq!(sim.log, [WmtCmd { op: 6, flag: 0, data: std::vec![0] }]);
    }
}
