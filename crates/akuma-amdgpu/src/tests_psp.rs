//! Discovery, firmware slicing and the PSP ring against synthetic tables and a fake PSP.
// `|p| p.create_ring()` reads better than a path to a method of a generic, borrowed `Psp`.
#![allow(clippy::redundant_closure_for_method_calls)]
extern crate std;
use std::vec;
use std::cell::RefCell;
use std::vec::Vec;

use super::Regs;
use super::discovery::{self, hw_id};
use super::psp::{self, Addressing, Error, Layout, Psp, Vram};
use super::ucode::{self, Gc11Files, fw_type};

// ---------------------------------------------------------------- discovery

/// A one-die table with two IPs, 32-bit bases (version 3 header).
fn table(wide: bool) -> Vec<u8> {
    let mut t = vec![0u8; discovery::TABLE_BYTES];
    let put32 = |t: &mut Vec<u8>, at: usize, v: u32| t[at..at + 4].copy_from_slice(&v.to_le_bytes());
    let put16 = |t: &mut Vec<u8>, at: usize, v: u16| t[at..at + 2].copy_from_slice(&v.to_le_bytes());
    put32(&mut t, 0, discovery::BINARY_SIGNATURE);
    let ipd = 0x40;
    put16(&mut t, 12, ipd as u16);
    put32(&mut t, ipd, discovery::IP_DISCOVERY_SIGNATURE);
    put16(&mut t, ipd + 4, if wide { 4 } else { 3 });
    put16(&mut t, ipd + 12, 1); // one die
    let die = 0x100;
    put16(&mut t, ipd + 14 + 2, die as u16);
    if wide {
        t[ipd + 78] = 1;
    }
    put16(&mut t, die + 2, 2); // two IPs
    let w = if wide { 8 } else { 4 };
    let mut at = die + 4;
    for (id, inst, ver, bases) in [(hw_id::MP0, 0u8, (14u8, 0u8, 5u8), &[0x16000u32, 0xdc0000][..]), (hw_id::GC, 0, (11, 5, 3), &[0x1260, 0xa000][..])] {
        put16(&mut t, at, id);
        t[at + 2] = inst;
        t[at + 3] = bases.len() as u8;
        (t[at + 4], t[at + 5], t[at + 6]) = ver;
        for (i, b) in bases.iter().enumerate() {
            put32(&mut t, at + 8 + i * w, *b);
        }
        at += 8 + bases.len() * w;
    }
    t
}

#[test]
fn discovery_finds_ips_and_bases() {
    for wide in [false, true] {
        let t = table(wide);
        let mp0 = discovery::find(&t, hw_id::MP0, 0).unwrap().unwrap();
        assert_eq!((mp0.major, mp0.minor, mp0.revision), (14, 0, 5));
        assert_eq!(mp0.reg(0, 64 + 81), Some(0x16000 + 64 + 81));
        let gc = discovery::find(&t, hw_id::GC, 0).unwrap().unwrap();
        assert_eq!(gc.reg(1, 8256), Some(0xa000 + 8256));
        assert_eq!(gc.reg(2, 0), None);
        assert_eq!(discovery::find(&t, hw_id::SDMA0, 0).unwrap(), None);
    }
}

#[test]
fn discovery_refuses_bad_tables() {
    let mut t = table(false);
    t[0] ^= 1;
    assert!(matches!(discovery::for_each_ip(&t, |_| {}), Err(discovery::Error::BadBinarySignature(_))));
    let mut t = table(false);
    t[0x40] ^= 1;
    assert!(matches!(discovery::for_each_ip(&t, |_| {}), Err(discovery::Error::BadTableSignature(_))));
    let t = table(false);
    assert_eq!(discovery::for_each_ip(&t[..0x110], |_| {}), Err(discovery::Error::Short));
    let mut t = table(true);
    t[0x100 + 4 + 8 + 4] = 1; // high half of MP0's first base
    assert_eq!(discovery::for_each_ip(&t, |_| {}), Err(discovery::Error::BaseTooLarge));
}

// ---------------------------------------------------------------- firmware

fn common(major: u16, minor: u16, hdr: u32, ucode_size: u32, total: usize) -> Vec<u8> {
    let mut b = vec![0u8; total];
    b[0..4].copy_from_slice(&(total as u32).to_le_bytes());
    b[4..8].copy_from_slice(&hdr.to_le_bytes());
    b[8..10].copy_from_slice(&major.to_le_bytes());
    b[10..12].copy_from_slice(&minor.to_le_bytes());
    b[20..24].copy_from_slice(&ucode_size.to_le_bytes());
    b[24..28].copy_from_slice(&256u32.to_le_bytes());
    b
}

fn set(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// Files shaped like the yoga7's (sizes scaled down): every piece tiles its file.
fn files() -> [Vec<u8>; 6] {
    let mut sdma = common(2, 0, 64, 0, 256 + 64 + 32);
    set(&mut sdma, 36, 64);
    set(&mut sdma, 48, 256 + 64);
    set(&mut sdma, 52, 32);
    let pfp = common(1, 0, 44, 128, 256 + 128);
    let me = common(1, 0, 44, 96, 256 + 96);
    let mut mec = common(1, 0, 44, 200, 256 + 200);
    set(&mut mec, 36, 40); // jt_offset (dwords)
    set(&mut mec, 40, 10); // jt_size (dwords): the last 40 bytes
    let mut imu = common(1, 0, 48, 0, 256 + 48 + 16);
    set(&mut imu, 32, 48);
    set(&mut imu, 40, 16);
    let mut rlc = common(2, 3, 204, 64, 256 + 64 + 8 + 12 + 16 + 20 + 24);
    // GPM, SRM, IRAM, DRAM, P after RLC_G; CNTL and V empty (as on the yoga7).
    let mut at = 256 + 64;
    for (size_at, off_at, size) in [(132, 136, 8), (148, 152, 12), (156, 160, 16), (164, 168, 20), (180, 184, 24)] {
        set(&mut rlc, size_at, size);
        set(&mut rlc, off_at, at);
        at += size;
    }
    [sdma, pfp, me, mec, imu, rlc]
}

#[test]
fn gc11_pieces_in_autoload_order() {
    let [sdma, pfp, me, mec, imu, rlc] = files();
    let f = Gc11Files { sdma: &sdma, pfp: &pfp, me: &me, mec: &mec, imu: &imu, rlc: &rlc };
    let (list, n) = ucode::gc11_load_list(&f).unwrap();
    let got: Vec<(u32, usize)> = list[..n].iter().map(|p| { let p = p.unwrap(); (p.fw_type, p.bytes.len()) }).collect();
    assert_eq!(got, vec![
        (fw_type::SDMA_UCODE_TH0, 64),
        (fw_type::SDMA_UCODE_TH1, 32),
        (fw_type::CP_PFP, 128),
        (fw_type::CP_ME, 96),
        (fw_type::CP_MEC, 160), // 200 less the 40-byte jump table
        (fw_type::IMU_I, 48),
        (fw_type::IMU_D, 16),
        (fw_type::RLC_RESTORE_LIST_GPM_MEM, 8),
        (fw_type::RLC_RESTORE_LIST_SRM_MEM, 12),
        (fw_type::RLC_IRAM, 16),
        (fw_type::RLC_DRAM_BOOT, 20),
        (fw_type::RLC_P, 24),
        (fw_type::RLC_G, 64),
    ]);
    // IMU D starts where I ends; TH1 at its own offset.
    let imu_i = list[5].unwrap().bytes.as_ptr() as usize;
    assert_eq!(list[6].unwrap().bytes.as_ptr() as usize, imu_i + 48);
}

#[test]
fn firmware_refusals() {
    let [sdma, pfp, me, mec, imu, rlc] = files();
    let mut bad = pfp.clone();
    bad[8] = 2; // a v2.0 (RS64) PFP is not this path
    let f = Gc11Files { sdma: &sdma, pfp: &bad, me: &me, mec: &mec, imu: &imu, rlc: &rlc };
    assert_eq!(ucode::gc11_load_list(&f).err(), Some(ucode::Error::Version { file: "pfp", major: 2, minor: 0 }));
    let short = &imu[..imu.len() - 1];
    let f = Gc11Files { sdma: &sdma, pfp: &pfp, me: &me, mec: &mec, imu: short, rlc: &rlc };
    assert_eq!(ucode::gc11_load_list(&f).err(), Some(ucode::Error::Short("imu")));
    let mut huge = mec.clone();
    set(&mut huge, 40, 1000); // jump table larger than the ucode
    let f = Gc11Files { sdma: &sdma, pfp: &pfp, me: &me, mec: &huge, imu: &imu, rlc: &rlc };
    assert_eq!(ucode::gc11_load_list(&f).err(), Some(ucode::Error::Short("mec")));
}

// ---------------------------------------------------------------- PSP

const MP0: u32 = 0x16000;
const LAYOUT: Layout = Layout { ring: 0x10_0000, cmd: 0x11_0000, fence: 0x11_1000, fw: 0x20_0000 };
const ADDR: Addressing = Addressing { mc_base: 0x80_0000_0000, sys_base: 0x4_6000_0000 };

/// A PSP and its VRAM. Answers ring creates and serves frames when the write pointer moves.
struct Fake {
    regs: std::collections::HashMap<u32, u32>,
    vram: Vec<u8>,
    /// Commands seen: (cmd_id, words 0..6 of the union).
    seen: Vec<(u32, [u32; 6])>,
    status: u32,
    tmr_size: u32,
    answer: bool,
    ring_mc: u64,
}

impl Fake {
    fn new() -> Self {
        let mut regs = std::collections::HashMap::new();
        regs.insert(psp::c2pmsg(MP0, 81), 0x0024_c904);
        regs.insert(psp::c2pmsg(MP0, 64), 0x80c0_0000);
        Self { regs, vram: vec![0; 0x30_0000], seen: Vec::new(), status: 0, tmr_size: 0x60_0000, answer: true, ring_mc: 0 }
    }
    fn w32(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.vram[at..at + 4].try_into().unwrap())
    }
    fn off(mc: u64) -> usize {
        (mc - ADDR.mc_base) as usize
    }
}

impl Regs for Fake {
    fn read(&mut self, index: u32) -> u32 {
        *self.regs.get(&index).unwrap_or(&0)
    }
    fn write(&mut self, index: u32, value: u32) {
        self.regs.insert(index, value);
        if index == psp::c2pmsg(MP0, 64) && value == psp::RING_TYPE_KM << 16 {
            self.ring_mc = u64::from(self.read(psp::c2pmsg(MP0, 69))) | (u64::from(self.read(psp::c2pmsg(MP0, 70))) << 32);
            self.regs.insert(index, 0x8000_0000);
        }
        if index == psp::c2pmsg(MP0, 67) && self.answer {
            // The frame just before the new write pointer.
            let ring = Self::off(self.ring_mc);
            let frame = ((value as usize * 4 + psp::RING_BYTES as usize - psp::FRAME_BYTES) % psp::RING_BYTES as usize) + ring;
            let cmd = Self::off(u64::from(self.w32(frame)) | (u64::from(self.w32(frame + 4)) << 32));
            let fence = Self::off(u64::from(self.w32(frame + 12)) | (u64::from(self.w32(frame + 16)) << 32));
            let value = self.w32(frame + 20);
            let mut words = [0; 6];
            for (i, w) in words.iter_mut().enumerate() {
                *w = self.w32(cmd + 28 + i * 4);
            }
            self.seen.push((self.w32(cmd + 8), words));
            let (status, tmr) = (self.status, self.tmr_size);
            self.vram[cmd + 864..cmd + 868].copy_from_slice(&status.to_le_bytes());
            self.vram[cmd + 880..cmd + 884].copy_from_slice(&tmr.to_le_bytes());
            self.vram[fence..fence + 4].copy_from_slice(&value.to_le_bytes());
        }
    }
    fn delay_us(&mut self, _us: u32) {}
}

/// Registers and VRAM are one fake (the PSP reads frames out of VRAM when the write pointer
/// moves), shared through a `RefCell` so `Psp` can hold a register half and a VRAM half.
struct Shared<'a>(&'a RefCell<Fake>);
struct SharedMem<'a>(&'a RefCell<Fake>);

impl Regs for Shared<'_> {
    fn read(&mut self, index: u32) -> u32 {
        self.0.borrow_mut().read(index)
    }
    fn write(&mut self, index: u32, value: u32) {
        self.0.borrow_mut().write(index, value);
    }
    fn delay_us(&mut self, _us: u32) {}
}

impl Vram for SharedMem<'_> {
    fn write(&mut self, offset: u64, bytes: &[u8]) {
        let v = &mut self.0.borrow_mut().vram;
        v[offset as usize..offset as usize + bytes.len()].copy_from_slice(bytes);
    }
    fn read(&mut self, offset: u64, out: &mut [u8]) {
        let v = &self.0.borrow().vram;
        out.copy_from_slice(&v[offset as usize..offset as usize + out.len()]);
    }
    fn fence(&mut self) {}
}

fn run<T>(fake: Fake, f: impl FnOnce(&mut Psp<'_, Shared<'_>, SharedMem<'_>>) -> T) -> (T, Fake) {
    let cell = RefCell::new(fake);
    let out = {
        let (mut regs, mut vram) = (Shared(&cell), SharedMem(&cell));
        let mut p = Psp { regs: &mut regs, vram: &mut vram, mp0_base: MP0, layout: LAYOUT, addr: ADDR, fence_value: 0, timeout_us: 10_000 };
        f(&mut p)
    };
    (out, cell.into_inner())
}

#[test]
fn ring_create_programs_the_mailbox() {
    let ((), fake) = run(Fake::new(), |p| p.create_ring().unwrap());
    let r = |n| fake.regs[&psp::c2pmsg(MP0, n)];
    assert_eq!((r(69), r(70), r(71)), (0x0010_0000, 0x80, psp::RING_BYTES));
    assert_eq!(fake.ring_mc, ADDR.mc_base + LAYOUT.ring);
}

#[test]
fn ring_create_refuses() {
    let mut f = Fake::new();
    f.regs.insert(psp::c2pmsg(MP0, 81), 0);
    assert_eq!(run(f, |p| p.create_ring()).0, Err(Error::NoSos));
    let mut f = Fake::new();
    f.regs.insert(psp::c2pmsg(MP0, 71), 0x1_0000);
    assert_eq!(run(f, |p| p.create_ring()).0, Err(Error::RingExists(0x1_0000)));
    let mut f = Fake::new();
    f.regs.insert(psp::c2pmsg(MP0, 64), 0x8000_0001); // response flag with an error status
    assert_eq!(run(f, |p| p.create_ring()).0, Err(Error::NotReady(0x8000_0001)));
}

#[test]
fn commands_reach_the_psp_with_gpu_and_system_addresses() {
    let toc = [0xabu8; 2560];
    let fw = [0xcdu8; 5000];
    let ((tmr, _, _, _), fake) = run(Fake::new(), |p| {
        p.create_ring().unwrap();
        let tmr = p.load_toc(&toc).unwrap();
        let a = p.setup_tmr(0x0400_0000, tmr).unwrap();
        let b = p.load_ip_fw(fw_type::CP_MEC, &fw).unwrap();
        let c = p.autoload_rlc().unwrap();
        (tmr, a, b, c)
    });
    assert_eq!(tmr, 0x60_0000);
    let fw_mc = ADDR.mc_base + LAYOUT.fw;
    let tmr_mc = ADDR.mc_base + 0x0400_0000;
    let tmr_sys = ADDR.sys_base + 0x0400_0000;
    assert_eq!(fake.seen, vec![
        (psp::CMD_LOAD_TOC, [fw_mc as u32, (fw_mc >> 32) as u32, 2560, 0, 0, 0]),
        (psp::CMD_SETUP_TMR, [tmr_mc as u32, (tmr_mc >> 32) as u32, 0x60_0000, 2, tmr_sys as u32, (tmr_sys >> 32) as u32]),
        (psp::CMD_LOAD_IP_FW, [fw_mc as u32, (fw_mc >> 32) as u32, 5000, fw_type::CP_MEC, 0, 0]),
        (psp::CMD_AUTOLOAD_RLC, [0; 6]),
    ]);
    // The staged firmware is in the buffer, the rest of its last page zeroed.
    let at = LAYOUT.fw as usize;
    assert!(fake.vram[at..at + 5000].iter().all(|b| *b == 0xcd));
    assert!(fake.vram[at + 5000..at + 8192].iter().all(|b| *b == 0));
    // Four frames, so the write pointer moved 4 * 16 dwords.
    assert_eq!(fake.regs[&psp::c2pmsg(MP0, 67)], 64);
}

#[test]
fn command_errors() {
    let mut f = Fake::new();
    f.status = 0xffff_000a;
    let (r, _) = run(f, |p| { p.create_ring().unwrap(); p.autoload_rlc() });
    assert_eq!(r, Err(Error::Status { cmd_id: psp::CMD_AUTOLOAD_RLC, status: 0xffff_000a }));
    let mut f = Fake::new();
    f.answer = false;
    let (r, _) = run(f, |p| { p.create_ring().unwrap(); p.autoload_rlc() });
    assert_eq!(r, Err(Error::Timeout { cmd_id: psp::CMD_AUTOLOAD_RLC, fence: 1, seen: 0 }));
    let (r, _) = run(Fake::new(), |p| { p.create_ring().unwrap(); p.setup_tmr(0x1000, 0x1000) });
    assert_eq!(r, Err(Error::Unaligned(0x1000)));
    let big = vec![0u8; psp::FW_BUF_BYTES as usize + 1];
    let (r, _) = run(Fake::new(), |p| { p.create_ring().unwrap(); p.load_ip_fw(1, &big) });
    assert_eq!(r, Err(Error::BadSize(big.len())));
}

#[test]
fn write_pointer_wraps_and_refuses_odd_values() {
    let dw = psp::RING_BYTES / 4;
    assert_eq!(psp::next_frame(0, psp::RING_BYTES), Ok((16, 0)));
    assert_eq!(psp::next_frame(dw - 16, psp::RING_BYTES), Ok((0, u64::from(dw - 16) * 4)));
    assert_eq!(psp::next_frame(5, psp::RING_BYTES), Err(Error::BadWptr(5)));
    assert_eq!(psp::next_frame(dw, psp::RING_BYTES), Err(Error::BadWptr(dw)));
}

#[test]
fn ready_needs_the_flag_and_a_clean_status() {
    let s = |ring_cmd| psp::State { sos_version: 1, ring_cmd, wptr: 0, ring_addr: 0, ring_size: 0 };
    assert!(s(0x80c0_0000).ready()); // the yoga7's value under Akuma
    assert!(!s(0x00c0_0000).ready());
    assert!(!s(0x8000_0001).ready());
}

#[test]
fn a_later_run_adopts_only_its_own_ring() {
    let (fence, fake) = run(Fake::new(), |p| {
        p.create_ring().unwrap();
        p.autoload_rlc().unwrap();
        p.autoload_rlc().unwrap();
        p.fence_value
    });
    assert_eq!(fence, 2);
    // A new process: fence value unknown until adopted.
    let ((adopted, next), fake) = run(fake, |p| {
        let a = p.adopt().unwrap();
        p.autoload_rlc().unwrap();
        (a, p.fence_value)
    });
    assert!(adopted);
    assert_eq!(next, 3);
    // Someone else's ring (another address) is refused.
    let mut f = fake;
    f.regs.insert(psp::c2pmsg(MP0, 69), 0x1234_0000);
    assert_eq!(run(f, |p| p.adopt()).0, Err(Error::RingExists(psp::RING_BYTES)));
    assert_eq!(run(Fake::new(), |p| p.adopt()).0, Ok(false));
}

#[test]
fn only_the_four_load_commands_reach_the_psp() {
    // Every id but the four, including the flash-adjacent ones a PSP knows (0x01..0x40 and
    // beyond), is refused before the ring is touched: no frame, no write pointer move.
    for id in (0u32..0x100).chain([0x8000_0000, u32::MAX]) {
        if psp::ALLOWED_COMMANDS.contains(&id) {
            continue;
        }
        let (r, f) = run(Fake::new(), |p| {
            p.create_ring().unwrap();
            let wptr = p.regs.read(psp::c2pmsg(MP0, psp::MSG_RING_WPTR));
            (p.submit(&psp::encode(id, &[1, 2, 3])), wptr)
        });
        assert_eq!(r.0, Err(Error::Forbidden(id)));
        assert!(f.seen.is_empty(), "id {id:#x} reached the PSP");
        assert_eq!(f.regs.get(&psp::c2pmsg(MP0, psp::MSG_RING_WPTR)).copied().unwrap_or(0), r.1);
        assert_eq!(f.vram[LAYOUT.cmd as usize..LAYOUT.cmd as usize + 16], [0; 16], "id {id:#x} was staged");
    }
    let (r, f) = run(Fake::new(), |p| { p.create_ring().unwrap(); p.autoload_rlc() });
    assert!(r.is_ok());
    assert_eq!(f.seen.len(), 1);
}

#[test]
fn mailbox_writes_are_fenced() {
    let allowed: Vec<u32> = (0..psp::MAILBOX_REGS).filter(|&n| psp::mailbox_write_allowed(MP0, psp::c2pmsg(MP0, n))).collect();
    assert_eq!(allowed, [64, 67, 69, 70, 71], "only the ring registers");
    // The bootloader mailbox, by name.
    assert!(!psp::mailbox_write_allowed(MP0, psp::c2pmsg(MP0, 35)));
    assert!(!psp::mailbox_write_allowed(MP0, psp::c2pmsg(MP0, 36)));
    // Other IPs' registers, below and above the block, are not this check's business.
    assert!(psp::mailbox_write_allowed(MP0, 0x1260));
    assert!(psp::mailbox_write_allowed(MP0, psp::c2pmsg(MP0, psp::MAILBOX_REGS)));
}
