//! The driver against a model of the card, from probe to the NIC capability
//! answer.
//!
//! The model has two halves:
//!
//! - **Register replay.** Every access the driver makes outside the rings and
//!   the interrupt registers is checked, in order, against
//!   `tests/golden/w0_load.txt` — what Linux's mt7925e did on yoga7 — and a
//!   read is answered with the value Linux read. A repeated read of the
//!   register just read (an extra turn of a poll) is answered with the same
//!   value again.
//! - **Rings.** A CPU-index write on ring 15 makes the model consume the
//!   commands, answer each as the firmware did (into the event ring, at its
//!   DMA index), and on ring 16 reassemble the firmware chunks against the
//!   download announced before them.
//!
//! What it checks besides the register order: the command ids and sequence
//! numbers Linux sent (FW_SCATTER consumes sequence numbers, so 2 is followed
//! by 13), the download bodies, and that every byte of both files reached
//! its address.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use akuma_mt7925::bringup::{Card, Error, Stage};
use akuma_mt7925::fw::Source;
use akuma_mt7925::mcu::Cmd;
use akuma_mt7925::{Bus, Mem, Region};

const RBASE: u32 = 0x1000_0000;
const RSPAN: u32 = 0x10_0000;

const FAKE_MAC: [u8; 6] = [0x02, 0x00, 0x00, 0x00, 0x79, 0x25];

/// Registers the replay leaves to the ring model (see the fixture header).
fn modeled(off: u32) -> bool {
    matches!(
        off,
        0xd4200 | 0xd4204 | 0xd41f0 | 0x10188 | 0xd43f8 | 0xd43fc | 0xd4408 | 0xd440c | 0xd4508 | 0xd450c | 0xd4528 | 0xd452c
    )
}

fn ring_base(off: u32) -> bool {
    matches!(off, 0xd4300 | 0xd43f0 | 0xd4400 | 0xd4500 | 0xd4520)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Sent {
    cmd: Cmd,
    seq: u8,
    body: Vec<u8>,
}

#[derive(Default)]
struct Chip {
    mem: BTreeMap<usize, Vec<u8>>,
    script: Vec<(char, u32, u32)>,
    pos: usize,
    last_read: Option<(u32, u32)>,
    regs: BTreeMap<u32, u32>,
    wm_dma: u32,
    fwdl_dma: u32,
    evt_dma: u32,
    sent: Vec<Sent>,
    target: Option<(u32, u32, Vec<u8>)>,
    downloads: Vec<(u32, Vec<u8>)>,
    fw_started: bool,
    /// What `PATCH_SEM_CONTROL(get)` answers.
    sem_get: u8,
    /// Answer nothing.
    mute: bool,
}

impl Chip {
    fn load_script() -> Vec<(char, u32, u32)> {
        include_str!("golden/w0_load.txt")
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .map(|l| {
                let f: Vec<&str> = l.split_whitespace().collect();
                (f[0].chars().next().unwrap(), u32::from_str_radix(f[1], 16).unwrap(), u32::from_str_radix(f[2], 16).unwrap())
            })
            .collect()
    }

    fn new() -> Self {
        Self { script: Self::load_script(), sem_get: 2, ..Self::default() }
    }

    fn decode(addr: u32) -> (usize, usize) {
        let a = addr - RBASE;
        ((a / RSPAN) as usize, (a % RSPAN) as usize)
    }
    fn bytes(&mut self, r: usize) -> &mut Vec<u8> {
        self.mem.entry(r).or_insert_with(|| vec![0; RSPAN as usize])
    }
    fn rd32(&mut self, r: Region, off: usize) -> u32 {
        let b = self.bytes(r as usize);
        u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
    }
    fn wr32(&mut self, r: Region, off: usize, v: u32) {
        self.bytes(r as usize)[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }

    /// The buffer behind descriptor `i` of `desc`.
    fn take(&mut self, desc: Region, i: u32) -> Vec<u8> {
        let d = i as usize * 16;
        let buf = self.rd32(desc, d);
        let ctrl = self.rd32(desc, d + 4);
        assert!(ctrl & (1 << 30) != 0, "TX descriptor without LAST_SEC0");
        assert!(ctrl & (1 << 31) == 0, "TX descriptor still marked done");
        let len = ((ctrl >> 16) & 0x3fff) as usize;
        let (r, off) = Self::decode(buf);
        let out = self.bytes(r)[off..off + len].to_vec();
        self.wr32(desc, d + 4, ctrl | (1 << 31));
        out
    }

    fn post(&mut self, ev: &[u8]) {
        let cpu = *self.regs.get(&0xd4508).unwrap_or(&0);
        assert_ne!(self.evt_dma, cpu, "event ring has no free entry for the answer");
        let d = self.evt_dma as usize * 16;
        let buf = self.rd32(Region::EvtDesc, d);
        let ctrl = self.rd32(Region::EvtDesc, d + 4);
        assert!(ev.len() as u32 <= (ctrl >> 16) & 0x3fff, "event larger than the armed buffer");
        let (r, off) = Self::decode(buf);
        self.bytes(r)[off..off + ev.len()].copy_from_slice(ev);
        self.wr32(Region::EvtDesc, d + 4, ((ev.len() as u32) << 16) | (1 << 30) | (1 << 31));
        self.evt_dma = (self.evt_dma + 1) % 512;
    }

    fn event(eid: u8, seq: u8, ext: u8, payload: &[u8]) -> Vec<u8> {
        let mut e = vec![0u8; 44 + payload.len()];
        let len = e.len() as u16;
        e[32..34].copy_from_slice(&len.to_le_bytes());
        e[36] = eid;
        e[37] = seq;
        e[40] = ext;
        e[44..].copy_from_slice(payload);
        e
    }

    fn command(&mut self, d: &[u8]) {
        let seq = d[39];
        let (cmd, body) = if d[37] == 0xa0 && d[36] == 0 {
            let id = u16::from_le_bytes([d[34], d[35]]);
            (Cmd::Uni { id, query: d[43] & 4 == 0 }, d[48..].to_vec())
        } else {
            assert_eq!(d[37], 0xa0, "not an MCU packet");
            (Cmd::Legacy(d[36]), d[64..].to_vec())
        };
        let total = u32::from_le_bytes(d[0..4].try_into().unwrap()) & 0xffff;
        assert_eq!(total as usize, d.len(), "TXD length");
        self.sent.push(Sent { cmd, seq, body: body.clone() });
        if self.mute {
            return;
        }
        let le = |o: usize| u32::from_le_bytes(body[o..o + 4].try_into().unwrap());
        let ev = match cmd {
            Cmd::Legacy(0x10) => {
                let st = if le(0) == 1 { self.sem_get } else { 3 };
                Self::event(4, seq, st, &[])
            }
            Cmd::Legacy(0x05 | 0x01) => {
                assert!(self.target.is_none(), "a download announced before the previous one finished");
                self.target = Some((le(0), le(4), Vec::new()));
                assert_eq!(le(8), 0x8000_0009, "download mode");
                Self::event(1, seq, 0, &[])
            }
            Cmd::Legacy(0x07 | 0x02) => {
                assert!(self.target.is_none(), "finished with a download short");
                if cmd == Cmd::Legacy(0x02) {
                    self.fw_started = true;
                }
                Self::event(1, seq, 0, &[])
            }
            Cmd::Uni { id: akuma_mt7925::mcu::uni::SCAN_REQ, .. } => {
                let mut push = |eid, payload: &[u8]| {
                    let mut e = Self::event(eid, seq, 0, payload);
                    e[..4].copy_from_slice(&(7u32 << 27).to_le_bytes());
                    e[38] = 1 << 2;
                    self.post(&e);
                };
                push(0x0c, &[0, 0, 0, 0, 0, 0, 8, 0, 5, 1, 0, 0]);
                push(0x0c, &[1, 0, 0, 0, 0, 0, 8, 0, 6, 1, 0, 0]);
                push(0x0e, &[0, 0, 0, 0, 0, 0, 4, 0]);
                self.post(&Self::event(1, seq, 0, &[8, 0, 0, 0, 1, 0, 0, 0]));
                Self::event(1, seq, 0, &[0x16, 0, 0, 0, 0, 0, 0, 0])
            }
            Cmd::Uni { id: 0x0e, .. } => {
                assert_eq!(body, [0, 0, 0, 0, 3, 0, 4, 0], "NIC_CAPA query");
                let mut p = vec![0u8; 428 - 44];
                p[0] = 3;
                p[4..8].copy_from_slice(&[0, 0, 8, 0]);
                p[12..16].copy_from_slice(&[7, 0, 12, 0]);
                p[16..22].copy_from_slice(&FAKE_MAC);
                p[24..28].copy_from_slice(&[0x18, 0, 8, 0]);
                p[28] = 1;
                let mut e = Self::event(0x43, seq, 0, &p);
                e[38] = 2;
                e
            }
            _ => Self::event(1, seq, 0, &[]),
        };
        self.post(&ev);
    }

    fn chunk(&mut self, d: &[u8]) {
        assert!(d.len() <= 4096, "chunk over max_len");
        let (addr, len, got) = self.target.as_mut().expect("FW_SCATTER with no download announced");
        got.extend_from_slice(d);
        assert!(got.len() <= *len as usize, "more bytes than announced");
        if got.len() == *len as usize {
            let (addr, _, got) = (*addr, *len, core::mem::take(got));
            self.downloads.push((addr, got));
            self.target = None;
        }
    }

    fn script_access(&mut self, op: char, off: u32, v: u32) -> u32 {
        let Some(&(sop, soff, sval)) = self.script.get(self.pos) else {
            panic!("{op} {off:05x} after the end of the recording");
        };
        if op == 'R' && (sop != 'R' || soff != off)
            && let Some((loff, lval)) = self.last_read
            && loff == off
        {
            return lval;
        }
        assert_eq!((op, off), (sop, soff), "access {} differs from the recording", self.pos);
        self.pos += 1;
        if op == 'R' {
            if off == 0xe00f0 {
                assert!(self.fw_started, "FW_N9_RDY polled before FW_START");
            }
            self.last_read = Some((off, sval));
            sval
        } else {
            if !ring_base(off) {
                assert_eq!(v, sval, "write {} of {off:05x}: {v:#x}, Linux wrote {sval:#x}", self.pos - 1);
            }
            self.last_read = None;
            v
        }
    }
}

#[derive(Clone)]
struct Sim(Rc<RefCell<Chip>>);

impl Bus for Sim {
    fn rr(&mut self, off: u32) -> u32 {
        let mut c = self.0.borrow_mut();
        if !modeled(off) {
            return c.script_access('R', off, 0);
        }
        match off {
            0xd43fc => c.wm_dma,
            0xd440c => c.fwdl_dma,
            0xd4200 | 0xd41f0 => 0,
            _ => *c.regs.get(&off).unwrap_or(&0),
        }
    }

    fn wr(&mut self, off: u32, v: u32) {
        let mut c = self.0.borrow_mut();
        if !modeled(off) {
            c.script_access('W', off, v);
            return;
        }
        c.regs.insert(off, v);
        match off {
            0xd43f8 => {
                while c.wm_dma != v {
                    let i = c.wm_dma;
                    let d = c.take(Region::WmDesc, i);
                    c.wm_dma = (i + 1) % 256;
                    c.command(&d);
                }
            }
            0xd4408 => {
                while c.fwdl_dma != v {
                    let i = c.fwdl_dma;
                    let d = c.take(Region::FwdlDesc, i);
                    c.fwdl_dma = (i + 1) % 128;
                    c.chunk(&d);
                }
            }
            0xd43fc => c.wm_dma = v,
            0xd440c => c.fwdl_dma = v,
            0xd450c => c.evt_dma = v,
            _ => {}
        }
    }

    fn delay_us(&mut self, _: u32) {}
}

impl Mem for Sim {
    fn addr(&self, r: Region, off: usize) -> u32 {
        assert!(off < RSPAN as usize);
        RBASE + (r as u32) * RSPAN + off as u32
    }
    fn read32(&self, r: Region, off: usize) -> u32 {
        let c = self.0.borrow();
        c.mem.get(&(r as usize)).map_or(0, |b| u32::from_le_bytes(b[off..off + 4].try_into().unwrap()))
    }
    fn write32(&mut self, r: Region, off: usize, v: u32) {
        self.0.borrow_mut().wr32(r, off, v);
    }
    fn read(&self, r: Region, off: usize, out: &mut [u8]) {
        let c = self.0.borrow();
        out.copy_from_slice(&c.mem[&(r as usize)][off..off + out.len()]);
    }
    fn write(&mut self, r: Region, off: usize, d: &[u8]) {
        self.0.borrow_mut().bytes(r as usize)[off..off + d.len()].copy_from_slice(d);
    }
    fn fence(&mut self) {}
}

struct Bytes(Vec<u8>);
impl Source for Bytes {
    fn len(&self) -> usize {
        self.0.len()
    }
    fn read_at(&mut self, off: usize, out: &mut [u8]) -> bool {
        self.0.get(off..off + out.len()).map(|s| out.copy_from_slice(s)).is_some()
    }
}

fn noise(n: usize, mut s: u64) -> Vec<u8> {
    (0..n)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s as u8
        })
        .collect()
}

/// A patch file with yoga7's layout and random contents.
fn patch_file() -> Vec<u8> {
    let mut f = noise(0x9a20 + 0x26bc0, 1);
    f[..0xe0].fill(0);
    f[..15].copy_from_slice(b"20260605184651a");
    f[44..48].copy_from_slice(&2u32.to_be_bytes());
    for (i, (offs, addr, len)) in [(0xe0u32, 0x90_0000u32, 0x9940u32), (0x9a20, 0xe000_2800, 0x26bc0)].into_iter().enumerate() {
        let s = 96 + i * 64;
        f[s..s + 4].copy_from_slice(&0x30002u32.to_be_bytes());
        f[s + 4..s + 8].copy_from_slice(&offs.to_be_bytes());
        f[s + 8..s + 12].copy_from_slice(&len.to_be_bytes());
        f[s + 12..s + 16].copy_from_slice(&addr.to_be_bytes());
        f[s + 16..s + 20].copy_from_slice(&len.to_be_bytes());
        f[s + 20..s + 24].copy_from_slice(&0x0100_0000u32.to_be_bytes());
    }
    f
}

const RAM_REGIONS: [(u32, u32, u8); 5] =
    [(0x90_d000, 0x12d90, 0x21), (0x221_2800, 0x5d7d0, 0x01), (0x40_4000, 0x7fd0, 0x01), (0xe002_9400, 0x8ebd0, 0x01), (0, 0x2b360, 0x40)];

fn ram_file() -> Vec<u8> {
    let body: usize = RAM_REGIONS.iter().map(|r| r.1 as usize).sum();
    let mut f = noise(body, 2);
    f.resize(body + 5 * 40 + 36, 0);
    for (i, (addr, len, fs)) in RAM_REGIONS.into_iter().enumerate() {
        let r = body + i * 40;
        f[r + 16..r + 20].copy_from_slice(&addr.to_le_bytes());
        f[r + 20..r + 24].copy_from_slice(&len.to_le_bytes());
        f[r + 24] = fs;
    }
    let t = body + 5 * 40;
    f[t] = 24;
    f[t + 2] = 5;
    f
}

/// What each file should have put where.
fn expected(patch: &[u8], ram: &[u8]) -> Vec<(u32, Vec<u8>)> {
    let mut want = vec![(0x90_0000, patch[0xe0..0xe0 + 0x9940].to_vec()), (0xe000_2800, patch[0x9a20..0x9a20 + 0x26bc0].to_vec())];
    let mut off = 0usize;
    for (addr, len, fs) in RAM_REGIONS {
        if fs & 0x40 == 0 {
            want.push((addr, ram[off..off + len as usize].to_vec()));
        }
        off += len as usize;
    }
    want
}

fn card(chip: Chip) -> (Rc<RefCell<Chip>>, Card<Sim, Sim>) {
    let rc = Rc::new(RefCell::new(chip));
    (rc.clone(), Card::new(Sim(rc.clone()), Sim(rc)))
}

fn run(patch: Vec<u8>, ram: Vec<u8>) {
    let want = expected(&patch, &ram);
    let (chip, mut c) = card(Chip::new());
    let rep = c.bring_up(&mut Bytes(patch), &mut Bytes(ram)).expect("bring-up");
    let chip = chip.borrow();
    assert_eq!(chip.pos, chip.script.len(), "stopped short of the recording");
    assert_eq!(rep.rev, 0x7925_0000);
    assert!(!rep.patch_was_loaded);
    assert_eq!(rep.cap.mac, FAKE_MAC);
    assert_eq!(rep.unsolicited, 0);

    let seqs: Vec<(Cmd, u8)> = chip.sent.iter().map(|s| (s.cmd, s.seq)).collect();
    let l = Cmd::Legacy;
    assert_eq!(
        seqs,
        [
            (l(0x10), 1),
            (l(0x05), 2),
            (l(0x05), 13),
            (l(0x07), 8),
            (l(0x10), 9),
            (l(0x01), 10),
            (l(0x01), 15),
            (l(0x01), 5),
            (l(0x01), 14),
            (l(0x02), 8),
            (Cmd::Uni { id: 0x0e, query: false }, 9),
        ],
        "the commands and sequence numbers Linux sent"
    );
    assert_eq!(chip.sent[0].body, [1, 0, 0, 0]);
    assert_eq!(chip.sent[4].body, [0, 0, 0, 0]);
    assert_eq!(chip.sent[9].body, [1, 0, 0, 0, 0x00, 0xd0, 0x90, 0], "FW_START: override, 0x90d000");

    assert_eq!(chip.downloads.len(), want.len());
    for ((ga, gb), (wa, wb)) in chip.downloads.iter().zip(&want) {
        assert_eq!(ga, wa);
        assert!(gb == wb, "download to {ga:#x} differs");
    }
}

#[test]
fn bring_up_replays_linux_and_delivers_every_byte() {
    run(patch_file(), ram_file());
}

/// With the real files (`AKUMA_MT7925_FW=<dir holding mediatek/mt7925/>`),
/// the same run. Skipped silently without it; the files are not in the tree.
#[test]
fn bring_up_with_the_real_firmware() {
    let Ok(dir) = std::env::var("AKUMA_MT7925_FW") else {
        return;
    };
    let p = std::fs::read(format!("{dir}/{}", akuma_mt7925::fw::PATCH_NAME)).expect("patch");
    let r = std::fs::read(format!("{dir}/{}", akuma_mt7925::fw::RAM_NAME)).expect("ram code");
    let pp = akuma_mt7925::fw::patch_plan(&mut Bytes(p.clone())).unwrap();
    let rp = akuma_mt7925::fw::ram_plan(&mut Bytes(r.clone())).unwrap();
    assert_eq!(pp.chunks() + rp.chunks(), 313);
    assert_eq!(pp.bytes() + rp.bytes(), 1_275_392);
    run(p, r);
}

#[test]
fn a_patch_already_in_is_not_sent_again() {
    let (chip, mut c) = card(Chip { sem_get: 1, ..Chip::new() });
    let rev = c.probe().unwrap();
    // The recording has a patch download; stop comparing after probe.
    let pos = chip.borrow().pos;
    chip.borrow_mut().script.truncate(pos);
    chip.borrow_mut().script.extend([('W', 0xe0010, 1), ('R', 0xe0010, 4), ('W', 0xe0010, 2), ('R', 0xe0010, 0), ('R', 0x10194, 0x10f), ('W', 0x10194, 0x10f), ('R', 0xe00f0, 3)]);
    let rep = c.run_firmware(&mut Bytes(patch_file()), &mut Bytes(ram_file()), rev).unwrap();
    assert!(rep.patch_was_loaded);
    let chip = chip.borrow();
    assert!(chip.downloads.iter().all(|(a, _)| *a != 0x90_0000 && *a != 0xe000_2800));
    assert_eq!(chip.downloads.len(), 4);
}

#[test]
fn a_refused_semaphore_stops_the_bring_up() {
    let (_, mut c) = card(Chip { sem_get: 0, ..Chip::new() });
    assert_eq!(c.bring_up(&mut Bytes(patch_file()), &mut Bytes(ram_file())), Err(Error::Refused(Stage::PatchSem, 0)));
}

#[test]
fn a_silent_firmware_times_out() {
    let (_, mut c) = card(Chip { mute: true, ..Chip::new() });
    assert_eq!(
        c.bring_up(&mut Bytes(patch_file()), &mut Bytes(ram_file())).map(|r| r.rev),
        Err(Error::Timeout(Stage::PatchSem, Cmd::Legacy(0x10)))
    );
}


#[test]
fn scan_wait_keeps_unsolicited_events_and_rejects_a_result_for_another_command() {
    let (chip, mut card) = card(Chip::new());
    card.bring_up(&mut Bytes(patch_file()), &mut Bytes(ram_file())).unwrap();
    let before = card.evt_packets;
    card.scan(1, &[]).unwrap();
    assert_eq!(card.evt_packets - before, 5);
    assert_eq!(card.last_eid, 0x0e);
    assert_eq!(card.take_beacon_loss(), Some(akuma_mt7925::mcu::BeaconLoss { bss_index: 0, reason: 5 }));
    assert_eq!(card.take_beacon_loss(), None);
    assert!(card.take_scan_done());
    assert!(!card.take_scan_done());
    // The event ring also carries ordinary 802.11 frames: their byte 36
    // must not masquerade as a firmware event ID.
    let mut frame = [0u8; 64];
    frame[..4].copy_from_slice(&((7u32 << 27) | (1 << 16)).to_le_bytes());
    frame[36] = 0xee;
    chip.borrow_mut().post(&frame);
    assert!(card.next_event().is_some());
    assert_eq!(card.evt_packets - before, 6);
    assert_eq!(card.last_eid, 0x0e);
}
