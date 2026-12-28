//! The GART: PTE encoding, placement checks, and what `enable` writes.
extern crate std;
use std::collections::HashMap;
use std::vec::Vec;

use akuma_primitives::addr::PhysAddr;

use crate::Regs;
use crate::compute::{Block, regs as cr};
use crate::discovery::{Ip, MAX_BASES};
use crate::gart::{self, Error, Gart, Mtype, Untranslated, pte, regs};

fn gc() -> Ip {
    let mut bases = [0; MAX_BASES];
    bases[..4].copy_from_slice(&[0x1260, 0xa000, 0x2402c00, 0x3c02c000]);
    Ip { hw_id: 11, instance: 0, major: 11, minor: 5, revision: 3, bases, count: 4 }
}

#[derive(Default)]
struct File {
    regs: HashMap<u32, u32>,
    writes: Vec<(u32, u32)>,
    /// Acknowledge an invalidation request at once.
    ack: bool,
}

impl Regs for File {
    fn read(&mut self, i: u32) -> u32 {
        self.regs.get(&i).copied().unwrap_or(0)
    }
    fn write(&mut self, i: u32, v: u32) {
        self.regs.insert(i, v);
        self.writes.push((i, v));
        let g = gc();
        if self.ack && i == g.reg(0, regs::GCVM_INVALIDATE_ENG17_REQ.1).unwrap() {
            self.regs.insert(g.reg(0, regs::GCVM_INVALIDATE_ENG17_ACK.1).unwrap(), v & 0xffff);
        }
    }
    fn delay_us(&mut self, _: u32) {}
}

/// The yoga7's hub: VRAM at 512 GiB in GPU space, 512 MiB of it; the aperture over the same.
fn yoga_regs(f: &mut File) {
    let g = gc();
    let mut put = |r: (usize, u32), v| {
        f.regs.insert(g.reg(r.0, r.1).unwrap(), v);
    };
    put(regs::GCMC_VM_FB_LOCATION_BASE, 0x8000);
    put(regs::GCMC_VM_FB_LOCATION_TOP, 0x801f);
    put(cr::GCMC_VM_SYSTEM_APERTURE_LOW_ADDR, 0x0020_0000);
    put(cr::GCMC_VM_SYSTEM_APERTURE_HIGH_ADDR, 0x0020_07ff);
}

const KEEP_OUT: Untranslated = Untranslated { fb: (0x80_0000_0000, 0x80_2000_0000), aperture: (0x80_0000_0000, 0x80_2000_0000) };

fn gart() -> Gart {
    Gart { va: 0x100_0000_0000, ram: PhysAddr::new(0x1_2350_0000), bytes: 64 << 20, table: 0x80_1180_0000, mtype: Mtype::Uncached, frag: 0 }
}

#[test]
fn system_pte_bits() {
    let e = gart::system_pte(PhysAddr::new(0x1_2345_6000), Mtype::Uncached, 0);
    assert_eq!(e & pte::ADDR_MASK, 0x1_2345_6000);
    assert_eq!(e & 0x7f, pte::VALID | pte::SYSTEM | pte::SNOOPED | pte::EXECUTABLE | pte::READABLE | pte::WRITEABLE);
    assert_eq!(e >> pte::MTYPE_SHIFT, 3, "MTYPE_UC at bit 48");
    assert_eq!(gart::system_pte(PhysAddr::new(0x1000), Mtype::Cached, 9) & pte::FRAG_MASK, 9 << 7);
    assert_eq!(gart::system_pte(PhysAddr::new(0x1fff), Mtype::Cached, 0) & pte::ADDR_MASK, 0x1000, "the offset bits are dropped");
}

#[test]
fn untranslated_from_registers() {
    assert_eq!(Untranslated::from_regs(0x8000, 0x801f, 0x0020_0000, 0x0020_07ff), KEEP_OUT);
}

#[test]
fn placement_checks() {
    assert_eq!(gart().check(&KEEP_OUT), Ok(()));
    assert_eq!(Gart { va: 0x80_1000_0000, ..gart() }.check(&KEEP_OUT), Err(Error::Overlap));
    assert_eq!(Gart { va: 0x7f_ff00_0000, ..gart() }.check(&KEEP_OUT), Err(Error::Overlap), "straddling the FB start");
    assert_eq!(Gart { va: gart::VA_LIMIT - 4096, ..gart() }.check(&KEEP_OUT), Err(Error::OutOfRange));
    assert_eq!(Gart { va: 0xffff_ffff_ffff_f000, ..gart() }.check(&KEEP_OUT), Err(Error::OutOfRange));
    assert_eq!(Gart { ram: PhysAddr::new(0x1_2350_0800), ..gart() }.check(&KEEP_OUT), Err(Error::Unaligned));
    assert_eq!(Gart { bytes: 0, ..gart() }.check(&KEEP_OUT), Err(Error::Unaligned));
    assert_eq!(Gart { frag: 9, ..gart() }.check(&KEEP_OUT), Err(Error::Fragment), "ram is 1 MiB- but not 2 MiB-aligned");
}

#[test]
fn fragments_need_aligned_runs() {
    let g = Gart { ram: PhysAddr::new(0x1_2000_0000), frag: 9, ..gart() };
    assert_eq!(g.check(&KEEP_OUT), Ok(()));
    assert_eq!(Gart { bytes: (64 << 20) + 4096, ..g }.check(&KEEP_OUT), Err(Error::Fragment));
    assert_eq!(Gart { frag: 32, ..g }.check(&KEEP_OUT), Err(Error::Fragment));
}

#[test]
fn fill_is_linear() {
    let g = gart();
    let mut t = [0u64; 4];
    gart::fill(&g, 10, &mut t).unwrap();
    for (i, e) in t.iter().enumerate() {
        assert_eq!(e & pte::ADDR_MASK, g.ram.get() + (10 + i as u64) * 4096);
    }
    let pages = g.bytes / 4096;
    assert_eq!(gart::fill(&g, pages - 4, &mut t), Ok(()));
    assert_eq!(gart::fill(&g, pages - 3, &mut t), Err(Error::Table));
    assert_eq!(gart::fill(&g, u64::MAX, &mut t), Err(Error::Table));
    assert_eq!(gart::table_bytes(g.bytes), pages * 8);
    assert_eq!(g.gpu_addr(0x1234), 0x100_0000_1234);
}

#[test]
fn enable_programs_context0_and_invalidates() {
    let ip = gc();
    let mut f = File { ack: true, ..File::default() };
    yoga_regs(&mut f);
    // Context 0 as `hub_enable` left it: enabled, depth 0, a fault-retry bit to keep.
    let cntl = ip.reg(0, cr::GCVM_CONTEXT0_CNTL.1).unwrap();
    f.regs.insert(cntl, 0x0180_0001 | 0x78);
    let g = gart();
    gart::enable(&mut Block { regs: &mut f, ip: &ip }, &g).unwrap();
    let read = |f: &File, r: (usize, u32)| f.regs[&ip.reg(r.0, r.1).unwrap()];
    assert_eq!(read(&f, cr::GCVM_CONTEXT0_PAGE_TABLE_START_ADDR_LO32), (g.va >> 12) as u32);
    assert_eq!(read(&f, cr::GCVM_CONTEXT0_PAGE_TABLE_START_ADDR_HI32), (g.va >> 44) as u32);
    let last = ((g.va + g.bytes) >> 12) - 1;
    assert_eq!(read(&f, cr::GCVM_CONTEXT0_PAGE_TABLE_END_ADDR_LO32), last as u32);
    assert_eq!(read(&f, cr::GCVM_CONTEXT0_PAGE_TABLE_BASE_ADDR_LO32), (g.table as u32) | 1);
    assert_eq!(read(&f, cr::GCVM_CONTEXT0_PAGE_TABLE_BASE_ADDR_HI32), (g.table >> 32) as u32);
    assert_eq!(f.regs[&cntl], 0x0180_0001, "depth 0, block size 0, other bits kept");
    let req = ip.reg(0, regs::GCVM_INVALIDATE_ENG17_REQ.1).unwrap();
    assert_eq!(f.writes.last(), Some(&(req, gart::invalidate_request(0))));
    assert_eq!(gart::invalidate_request(0) & 0xffff, 1);
    // the engine ignores pages outside its range, which resets to 0..0
    assert_eq!(read(&f, regs::GCVM_INVALIDATE_ENG17_ADDR_RANGE_LO32), 0xffff_ffff);
    assert_eq!(read(&f, regs::GCVM_INVALIDATE_ENG17_ADDR_RANGE_HI32), 0x1f);
}

#[test]
fn enable_refuses_before_writing() {
    let ip = gc();
    let mut f = File { ack: true, ..File::default() };
    yoga_regs(&mut f);
    let bad = Gart { va: 0x80_0000_0000, ..gart() };
    assert_eq!(gart::enable(&mut Block { regs: &mut f, ip: &ip }, &bad), Err(gart::EnableError::Gart(Error::Overlap)));
    assert_eq!(f.writes, []);
}

#[test]
fn invalidate_times_out_without_ack() {
    let ip = gc();
    let mut f = File::default();
    assert_eq!(gart::invalidate(&mut Block { regs: &mut f, ip: &ip }, 0), Err(gart::EnableError::InvalidateTimeout));
}
