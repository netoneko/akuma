//! `Card::mac_init` against Linux's: the same registers written with the same
//! values in the same order, each register starting from the value Linux
//! first read from it (`tests/golden/mac_init.rs`, from the W0 load run).
//!
//! The model is a register file that keeps what is written, except that a
//! WTBL update finishes at once (`ADM_COUNT_CLEAR` and `BUSY` read back as 0,
//! as they did on yoga7).

use std::collections::BTreeMap;

use akuma_mt7925::bringup::Card;
use akuma_mt7925::{Bus, Mem, Region};

mod golden {
    include!("golden/mac_init.rs");
}

struct File {
    regs: BTreeMap<u32, u32>,
    writes: Vec<(u32, u32)>,
}

const WTBL_UPDATE: u32 = 0x34380;

impl Bus for File {
    fn rr(&mut self, off: u32) -> u32 {
        self.regs.get(&off).copied().unwrap_or(0)
    }
    fn wr(&mut self, off: u32, v: u32) {
        self.writes.push((off, v));
        let kept = if off == WTBL_UPDATE { v & !((1 << 14) | (1 << 31)) } else { v };
        self.regs.insert(off, kept);
    }
    fn delay_us(&mut self, _: u32) {}
}

struct NoMem;
impl Mem for NoMem {
    fn addr(&self, _: Region, _: usize) -> u32 {
        0
    }
    fn read32(&self, _: Region, _: usize) -> u32 {
        0
    }
    fn write32(&mut self, _: Region, _: usize, _: u32) {}
    fn read(&self, _: Region, _: usize, _: &mut [u8]) {}
    fn write(&mut self, _: Region, _: usize, _: &[u8]) {}
    fn fence(&mut self) {}
}

#[test]
fn mac_init_writes_what_linux_wrote() {
    let regs = golden::MAC_INIT_READS.iter().copied().collect();
    let mut card = Card::new(File { regs, writes: Vec::new() }, NoMem);
    card.mac_init().unwrap();
    let got = &card.hw.bus.writes;
    for (i, (g, w)) in got.iter().zip(golden::MAC_INIT_WRITES).enumerate() {
        assert_eq!(g, w, "write {i}: got {:#x}={:#x}, Linux wrote {:#x}={:#x}", g.0, g.1, w.0, w.1);
    }
    assert_eq!(got.len(), golden::MAC_INIT_WRITES.len());
}
