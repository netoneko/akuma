extern crate std;
use std::vec::Vec;

use super::{decode, smu14, Mailbox, Regs, SmuError};

/// A fake SMU: answers a message by writing `reply` to the response register
/// and `ret` to the argument register when the message register is written.
struct Fake {
    regs: [u32; 0x300],
    log: Vec<(u32, u32)>,
    reply: u32,
    ret: u32,
    answers: bool,
}

impl Regs for Fake {
    fn read(&mut self, index: u32) -> u32 {
        self.regs[(index - 0x1000) as usize]
    }
    fn write(&mut self, index: u32, value: u32) {
        self.log.push((index, value));
        self.regs[(index - 0x1000) as usize] = value;
        if index == 0x1000 + smu14::C2PMSG_66_MSG && self.answers {
            self.regs[smu14::C2PMSG_90_RESP as usize] = self.reply;
            self.regs[smu14::C2PMSG_82_ARG as usize] = self.ret;
        }
    }
    fn delay_us(&mut self, _us: u32) {}
}

fn fake(reply: u32, ret: u32) -> Fake {
    Fake { regs: [0; 0x300], log: Vec::new(), reply, ret, answers: true }
}

#[test]
fn a_message_is_response_cleared_argument_then_message() {
    let mut mb = Mailbox::new(fake(1, 0x0055_1234), 0x1000);
    assert_eq!(mb.send(smu14::MSG_GET_PMFW_VERSION, 0), Ok(0x0055_1234));
    let f = mb.into_regs();
    assert_eq!(
        f.log,
        [
            (0x1000 + smu14::C2PMSG_90_RESP, 0),
            (0x1000 + smu14::C2PMSG_82_ARG, 0),
            (0x1000 + smu14::C2PMSG_66_MSG, u32::from(smu14::MSG_GET_PMFW_VERSION)),
        ]
    );
}

#[test]
fn the_first_message_ignores_a_stale_zero_and_later_ones_wait_for_it() {
    // Response register 0 at start: the first send goes ahead anyway.
    let mut mb = Mailbox::new(fake(1, 0), 0x1000);
    assert_eq!(mb.send(smu14::MSG_TEST, 0), Ok(0));
    // A firmware that stops answering: the next message times out...
    let mut f = mb.into_regs();
    f.answers = false;
    let mut mb = Mailbox { regs: f, mp1_base: 0x1000, first: false, display_first: false };
    assert_eq!(mb.send(smu14::MSG_ALLOW_GFXOFF, 0), Err(SmuError::Timeout));
    // ...and the one after refuses before writing anything over it.
    let before = mb.regs.log.len();
    assert_eq!(mb.send(smu14::MSG_ALLOW_GFXOFF, 0), Err(SmuError::Timeout));
    assert_eq!(mb.regs.log.len(), before);
}

#[test]
fn refusals_decode() {
    for (code, want) in [
        (0xFF, SmuError::Failed),
        (0xFE, SmuError::UnknownCmd),
        (0xFD, SmuError::BadPrereq),
        (0xFC, SmuError::Busy),
        (0x42, SmuError::Other(0x42)),
    ] {
        assert_eq!(decode(code), Err(want));
        let mut mb = Mailbox::new(fake(code, 0), 0x1000);
        assert_eq!(mb.send(smu14::MSG_ALLOW_GFXOFF, 0), Err(want));
    }
    assert_eq!(decode(1), Ok(()));
}

#[test]
fn proc_power_lines() {
    let mut out = [0u8; 64];
    assert_eq!(super::render(&mut out, None, Some(true)), 0);
    let n = super::render(&mut out, Some(0x0055_2b00), None);
    assert_eq!(core::str::from_utf8(&out[..n]).unwrap(), "smu_fw=0x00552b00\ngfxoff=boot\n");
    let n = super::render(&mut out, Some(1), Some(true));
    assert_eq!(core::str::from_utf8(&out[..n]).unwrap(), "smu_fw=0x00000001\ngfxoff=1\n");
}

#[test]
fn message_numbers_are_smu_14_0_0s() {
    assert_eq!(smu14::MSG_ALLOW_GFXOFF, 0x19);
    assert_eq!(smu14::MSG_DISALLOW_GFXOFF, 0x1A);
    assert_eq!((smu14::C2PMSG_66_MSG, smu14::C2PMSG_82_ARG, smu14::C2PMSG_90_RESP), (0x282, 0x292, 0x29a));
}

#[test]
fn dcn_survey_is_segment_two_and_inside_the_bar() {
    use super::dcn36::{SEG2, SURVEY, SURVEY_MAX_INDEX};
    // The measured AUX_CONTROL (absolute 0x5410) is DP_AUX0_AUX_CONTROL (0x1f50) in segment 2.
    assert_eq!(SEG2 + 0x1f50, 0x5410);
    // The backlight notes' Linux reading of absolute 0x36b6 is DMCUB_CNTL.
    assert!(SURVEY.contains(&("DMCUB_CNTL", 0x36b6 - SEG2)));
    for &(_, off) in SURVEY {
        assert!(SEG2 + off <= SURVEY_MAX_INDEX);
    }
    // 512 KiB BAR5.
    assert!((SURVEY_MAX_INDEX as usize + 1) * 4 <= 512 * 1024);
}

#[test]
fn self_refresh_bit_matches_both_captures() {
    use super::dcn36::{self_refresh_allowed, with_self_refresh};
    // Boot firmware (Akuma) and amdgpu (Pop) on the yoga7, 2026-12-19.
    let (boot, linux) = (0x2000_1002, 0x2000_1000);
    assert!(!self_refresh_allowed(boot));
    assert!(self_refresh_allowed(linux));
    assert_eq!(with_self_refresh(boot, true), linux);
    assert_eq!(with_self_refresh(linux, false), boot);
    assert_eq!(with_self_refresh(0x2000_1003, false), boot);
    assert!(self_refresh_allowed(0x2000_1003));
}

#[test]
fn dcn_render() {
    use super::dcn36::{render, Dcn};
    let mut out = [0u8; 160];
    assert_eq!(render(&mut out, None), 0);
    let spare_pg = [0x8000_0000, 0x1000_0000, 0x8000_0000];
    let n = render(&mut out, Some(Dcn { dram_state: 0x2000_1002, hubp0: 0x1000_0000, linux_wm: false, spare_pg, scanout_moving: true }));
    assert_eq!(&out[..n], b"stutter=0\ndcn_dram_state=0x20001002\ndcn_underflow=1\ndcn_scanout=moving\ndcn_wm=boot\ndcn_pipes_gated=2\n");
}

#[test]
fn underflow_is_the_three_bit_field_not_the_clear_bit() {
    use super::dcn36::{render, Dcn};
    let spare_pg = [0; 3];
    let line = |hubp0| {
        let mut out = [0u8; 160];
        let n = render(&mut out, Some(Dcn { dram_state: 0x2000_1000, hubp0, linux_wm: true, spare_pg, scanout_moving: true }));
        core::str::from_utf8(&out[..n]).unwrap().contains("dcn_underflow=1")
    };
    // The yoga7 read 0x300e0000 once the clear bit was released: bits 28 and 29.
    assert!(line(0x300e_0000));
    assert!(line(0x2000_0000));
    assert!(!line(0x800e_0000));
}

#[test]
fn linux_watermarks_cover_four_sets_and_stay_in_the_arbiter() {
    use super::dcn36::{linux_watermarks, SAT_LEVEL, SCANOUT, WM_SET_A, WM_WRITES};
    let w = linux_watermarks();
    assert_eq!(w.len(), WM_WRITES);
    // Self-refresh enter in sets A..D: 0x501, 0x50c, 0x517, 0x522 (dcn_3_6_0_offset.h).
    for off in [0x501, 0x50c, 0x517, 0x522] {
        assert!(w.contains(&(off, 0x388)), "{off:#x}");
    }
    // FCLK P-state change in set D is 0x527.
    assert!(w.contains(&(0x527, 0x337)));
    assert_eq!(w[WM_SET_A.len() * 4], (SAT_LEVEL, 0x5a0));
    // The watermark writes are arbiter registers, between SAT_LEVEL and set D's last.
    let wm = &w[..=WM_SET_A.len() * 4];
    assert!(wm.iter().all(|&(o, _)| (0x4fa..=0x529).contains(&o)));
    assert_eq!(WM_SET_A.len() * 4 + 1 + SCANOUT.len(), WM_WRITES);
}

#[test]
fn spare_pipes_from_the_survey() {
    use super::dcn36::{may_gate, pgfsm, Keep, PGFSM_GATED, PGFSM_ON, SPARE_PIPES};
    // Boot-firmware pipes 1-3 (yoga7, 2026-12-19): blank and in blank.
    for cntl in [0x000f_101b, 0x000f_102b, 0x000f_103b] {
        assert_eq!(may_gate(cntl, 0), Ok(()));
    }
    // Pipe 0, scanning out, is not blank.
    assert_eq!(may_gate(0x000f_1002, 0), Err(Keep::NotBlank));
    assert_eq!(may_gate(0x000f_101b, 1), Err(Keep::ForcedOn));
    // Status as seen: 0x10000000 powered (only DESIRED_PWR_STATE), 0x80000000 gated.
    assert_eq!(pgfsm(0x1000_0000), PGFSM_ON);
    assert_eq!(pgfsm(0x8000_0000), PGFSM_GATED);
    // The survey's DOMAINn_PG_STATUS offsets are these pipes' status registers.
    let st: Vec<u32> = SPARE_PIPES.iter().map(|p| p.pg_status).collect();
    assert_eq!(st, [0x87, 0x85, 0x83]);
    for p in SPARE_PIPES {
        assert_eq!(p.pg_status, p.pg_config + 1);
        assert_eq!(p.hubp_clk_cntl, p.hubp_cntl + 1);
    }
}

#[test]
fn the_display_mailbox_is_its_own_port() {
    use super::smu14::{DISPLAY, PPSMC};
    // dcn35_smu.c: C2PMSG 67/83/91, each one above the graphics driver's 66/82/90.
    assert_eq!((DISPLAY.msg, DISPLAY.arg, DISPLAY.resp), (PPSMC.msg + 1, PPSMC.arg + 1, PPSMC.resp + 1));
}

#[test]
fn metrics_offsets_follow_the_struct() {
    use super::metrics::*;
    // u16[16] x3, then 14 u16 scalars (GfxTemperature..IpuclkFrequency), IpuBusy[8],
    // DRAMReads, DRAMWrites, CoreC0Residency[16], IpuPower: 2 * (48 + 14 + 8 + 2 + 16 + 1) = 178,
    // padded to 180 for ApuPower.
    assert_eq!(GFXCLK, 96 + 2 * 7);
    assert_eq!(FCLK, GFXCLK + 2);
    assert_eq!(SOCCLK, FCLK + 4);
    assert_eq!(DRAM_READS, 126 + 16);
    assert_eq!(CORE_C0, DRAM_WRITES + 2);
    assert_eq!(CORE_C0 + 32 + 2, 180);
    assert_eq!(APU_POWER, 180);
    assert_eq!(SOCKET_POWER, APU_POWER + 12);
    assert_eq!(MEMCLK, METRICS_COUNTER + 4);
    // MEMCLK..IpuWrites (4 x u16 = 8), 7 throttle u32s (28): Psys at 216 + 28.
    assert_eq!(PSYS, MEMCLK + 8 + 28);
    assert_eq!(THROTTLE_RESIDENCY, MEMCLK + 8);
    // CoreFrequency, CorePower, CoreTemperature; then GfxTemperature, SocTemperature,
    // StapmOpnLimit, StapmCurrentLimit, InfrastructureCpuMaxFreq, InfrastructureGfxMaxFreq, SkinTemp.
    assert_eq!(CORE_TEMPERATURE, 2 * 32);
    assert_eq!(GFX_TEMPERATURE, CORE_TEMPERATURE + 32);
    assert_eq!(SOC_TEMPERATURE, GFX_TEMPERATURE + 2);
    assert_eq!(STAPM_CURRENT_LIMIT, SOC_TEMPERATURE + 4);
    assert_eq!(SKIN_TEMP, STAPM_CURRENT_LIMIT + 6);
    assert_eq!(SKIN_TEMP + 2, GFXCLK);
    // Psys, spare1, spare[6].
    assert_eq!(SIZE, PSYS + 4 + 24);
}

#[test]
fn metrics_decode_and_render() {
    use super::metrics::*;
    let mut b = [0u8; SIZE];
    b[FCLK..FCLK + 2].copy_from_slice(&400u16.to_le_bytes());
    b[SOCKET_POWER..SOCKET_POWER + 4].copy_from_slice(&3300u32.to_le_bytes());
    b[CORE_C0 + 2..CORE_C0 + 4].copy_from_slice(&7u16.to_le_bytes());
    b[SOC_TEMPERATURE..SOC_TEMPERATURE + 2].copy_from_slice(&4712u16.to_le_bytes());
    b[GFX_TEMPERATURE..GFX_TEMPERATURE + 2].copy_from_slice(&4505u16.to_le_bytes());
    b[SKIN_TEMP..SKIN_TEMP + 2].copy_from_slice(&3810u16.to_le_bytes());
    b[STAPM_CURRENT_LIMIT..STAPM_CURRENT_LIMIT + 2].copy_from_slice(&51u16.to_le_bytes());
    b[CORE_TEMPERATURE + 6..CORE_TEMPERATURE + 8].copy_from_slice(&9507u16.to_le_bytes());
    b[CORE_TEMPERATURE..CORE_TEMPERATURE + 2].copy_from_slice(&5000u16.to_le_bytes());
    // Core 8 is past the yoga7's eight and must not win the maximum.
    b[CORE_TEMPERATURE + 16..CORE_TEMPERATURE + 18].copy_from_slice(&9999u16.to_le_bytes());
    b[THROTTLE_RESIDENCY + 16..THROTTLE_RESIDENCY + 20].copy_from_slice(&12u32.to_le_bytes());
    let m = Metrics::from_bytes(&b);
    assert_eq!((m.fclk, m.socket_mw, m.core_c0[1]), (400, 3300, 7));
    assert_eq!((m.soc_temp_cc, m.core_temp_cc[3], m.throttle[4]), (4712, 9507, 12));
    let mut out = [0u8; 512];
    let n = render(&mut out, Some(m));
    let s = core::str::from_utf8(&out[..n]).unwrap();
    assert_eq!(
        s,
        "smu_metrics=fclk:400 socclk:0 memclk:0 gfxclk:0 socket_mw:3300 gfx_mw:0 cores_mw:0 dram_mbs:0/0\n\
         smu_core_c0=0,7,0,0,0,0,0,0\n\
         smu_thermal=soc_c:47.12 gfx_c:45.05 skin_c:38.10 core_max_c:95.07 stapm:51 \
         throttle:prochot:0,spl:0,fppt:0,sppt:0,thm_core:12,thm_gfx:0,thm_soc:0\n"
    );
    assert_eq!(render(&mut out, None), 0);
}

#[test]
fn wm_ranges_one_set_layout() {
    use super::smu14::{wm_ranges_one_set, WM_TABLE_SIZE};
    assert_eq!(WM_TABLE_SIZE, 124);
    let t = wm_ranges_one_set();
    // SOCCLK row 0 and DCFCLK row 0: 0..0xffff clocks, 0..0xffff memory clock, set A.
    for row in [0usize, 48] {
        assert_eq!(&t[row..row + 12], &[0, 0, 0xff, 0xff, 0, 0, 0xff, 0xff, 0, 0, 0, 0]);
    }
    // Everything else zero.
    let nonzero = t.iter().filter(|&&b| b != 0).count();
    assert_eq!(nonzero, 8);
}

#[test]
fn dcn_peek_range() {
    use super::dcn36::peekable;
    assert!(peekable(0x4e0, 1));
    assert!(peekable(0x5f3, 16));
    assert!(peekable(0x6cf, 1));
    assert!(!peekable(0x6cf, 2));
    assert!(!peekable(0x4df, 1));
    assert!(!peekable(0x5f3, 0));
    assert!(!peekable(u32::MAX, 2));
}

#[test]
fn linux_watermarks_carry_the_scanout_contract() {
    use super::dcn36::*;
    let w = linux_watermarks();
    assert_eq!(w.len(), WM_WRITES);
    // Every set has the memory-clock-change guard; the urgency writes come last.
    for set in 0..4 {
        assert!(w.contains(&(0x0505 + set * WM_SET_STRIDE, 0x0487)));
    }
    assert!(w.contains(&(SAT_LEVEL, LINUX_SAT_LEVEL)));
    assert_eq!(&w[WM_WRITES - SCANOUT.len()..], &SCANOUT);
    // No offset written twice.
    for (i, a) in w.iter().enumerate() {
        assert!(w[i + 1..].iter().all(|b| b.0 != a.0), "0x{:x} twice", a.0);
    }
    // TTU toggling never sets the underflow clear bit.
    assert_eq!(with_ttu(0x801f_1002, true), 0x001f_0002);
    assert_eq!(with_ttu(0x001f_0002, false), 0x001f_1002);
}

#[test]
fn only_documented_smu_messages_are_sendable() {
    use crate::smu14::{DISPLAY_MSG_COUNT, MSG_COUNT, message_defined};
    assert!(!message_defined(false, 0));
    assert!(message_defined(false, crate::smu14::MSG_ENABLE_GFX_IMU));
    assert!(message_defined(false, MSG_COUNT - 1));
    assert!(!message_defined(false, MSG_COUNT));
    assert!(!message_defined(false, u16::MAX));
    assert!(message_defined(true, crate::smu14::DISPLAY_MSG_SET_HARD_MIN_DCFCLK));
    assert!(message_defined(true, DISPLAY_MSG_COUNT - 1));
    assert!(!message_defined(true, DISPLAY_MSG_COUNT));
    // Every message this crate names is in its mailbox's documented set.
    for m in [crate::smu14::MSG_TEST, crate::smu14::MSG_GET_PMFW_VERSION, crate::smu14::MSG_ALLOW_GFXOFF, crate::smu14::MSG_DISALLOW_GFXOFF, crate::smu14::MSG_SET_SOFT_MAX_FCLK] {
        assert!(message_defined(false, m), "{m:#x}");
    }
}
