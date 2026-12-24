//! The device against the kernel's own driver-side queue: `akuma_virtqueue`'s
//! `SplitQueue` posts every request into the same memory the device reads.

use std::cell::RefCell;
use std::vec::Vec;

use akuma_virtqueue::snd::{self, code, fmt};
use akuma_virtqueue::{Buf, QueueMem, SplitQueue};

use super::*;

const Q: usize = 16;
type Sq = SplitQueue<Q>;
const MEM: usize = 0x20000;
const QBASE: u64 = 0x1000;
const BUF: u64 = 0x8000;

struct Mem(RefCell<Vec<u8>>);

impl GuestMem for Mem {
    fn read(&self, gpa: u64, dst: &mut [u8]) -> bool {
        let m = self.0.borrow();
        let a = gpa as usize;
        match m.get(a..a + dst.len()) {
            Some(s) => {
                dst.copy_from_slice(s);
                true
            }
            None => false,
        }
    }
    fn write(&self, gpa: u64, src: &[u8]) -> bool {
        let mut m = self.0.borrow_mut();
        let a = gpa as usize;
        match m.get_mut(a..a + src.len()) {
            Some(d) => {
                d.copy_from_slice(src);
                true
            }
            None => false,
        }
    }
}

/// One queue's memory, as `SplitQueue` sees it: 16-bit cells from `base`.
struct Cells<'a> {
    m: &'a Mem,
    base: u64,
}

impl QueueMem for Cells<'_> {
    fn read(&self, w: usize) -> u16 {
        let mut b = [0; 2];
        assert!(self.m.read(self.base + 2 * w as u64, &mut b));
        u16::from_le_bytes(b)
    }
    fn write(&self, w: usize, v: u16) {
        assert!(self.m.write(self.base + 2 * w as u64, &v.to_le_bytes()));
    }
}

/// The guest: memory, the device, and one driver-side queue per device queue.
struct Rig {
    m: Mem,
    dev: MmioMic,
    q: [Sq; snd::QUEUES],
    /// Next free byte for buffers.
    bump: u64,
}

fn qbase(i: usize) -> u64 {
    QBASE + 0x1000 * i as u64
}

impl Rig {
    fn new(caps: Caps) -> Self {
        let mut r = Self { m: Mem(RefCell::new(vec![0; MEM])), dev: MmioMic::new(caps), q: Default::default(), bump: BUF };
        r.bring_up();
        r
    }

    fn reg(&mut self, off: usize, v: u32) -> Write {
        self.dev.write(off as u64, 4, u64::from(v))
    }

    fn rd(&self, off: usize) -> u32 {
        self.dev.read(off as u64, 4) as u32
    }

    fn bring_up(&mut self) {
        assert_eq!(self.rd(reg::MAGIC_VALUE), reg::MAGIC);
        assert_eq!(self.rd(reg::DEVICE_ID), 25);
        self.reg(reg::STATUS, status::ACKNOWLEDGE | status::DRIVER);
        self.reg(reg::DEVICE_FEATURES_SEL, 1);
        assert_eq!(self.rd(reg::DEVICE_FEATURES), 1);
        self.reg(reg::DRIVER_FEATURES_SEL, 1);
        self.reg(reg::DRIVER_FEATURES, 1);
        self.reg(reg::STATUS, status::ACKNOWLEDGE | status::DRIVER | status::FEATURES_OK);
        assert_ne!(self.rd(reg::STATUS) & status::FEATURES_OK, 0);
        for i in 0..snd::QUEUES {
            let base = qbase(i);
            let l = Sq::LAYOUT;
            self.q[i].reset(&Cells { m: &self.m, base });
            self.reg(reg::QUEUE_SEL, i as u32);
            assert_eq!(self.rd(reg::QUEUE_NUM_MAX), u32::from(QUEUE_MAX));
            self.reg(reg::QUEUE_NUM, Q as u32);
            self.reg(reg::QUEUE_DESC_LOW, (base + l.desc as u64) as u32);
            self.reg(reg::QUEUE_DRIVER_LOW, (base + l.avail as u64) as u32);
            self.reg(reg::QUEUE_DEVICE_LOW, (base + l.used as u64) as u32);
            self.reg(reg::QUEUE_READY, 1);
        }
        self.reg(reg::STATUS, status::through(status::DRIVER_OK));
    }

    fn alloc(&mut self, len: usize) -> u64 {
        let a = self.bump;
        self.bump += (len as u64).next_multiple_of(16);
        a
    }

    /// Post `bufs` on queue `qi` and ring its doorbell. Returns the head.
    fn post(&mut self, qi: usize, bufs: &[Buf]) -> u16 {
        let head = self.q[qi].add(&Cells { m: &self.m, base: qbase(qi) }, bufs).unwrap();
        assert_eq!(self.reg(reg::QUEUE_NOTIFY, qi as u32), Write::Notify(qi as u16));
        self.dev.notify(&self.m, qi as u16);
        head
    }

    fn used(&mut self, qi: usize) -> Option<(u16, u32)> {
        self.q[qi].pop_used(&Cells { m: &self.m, base: qbase(qi) }).map(Result::unwrap)
    }

    fn put(&self, at: u64, b: &[u8]) {
        assert!(self.m.write(at, b));
    }

    fn get(&self, at: u64, n: usize) -> Vec<u8> {
        let mut v = vec![0; n];
        assert!(self.m.read(at, &mut v));
        v
    }

    /// One control request; returns the response bytes the device wrote.
    fn control(&mut self, req: &[u8], resp_len: usize) -> Vec<u8> {
        let a = self.alloc(req.len());
        let r = self.alloc(resp_len);
        self.put(a, req);
        let head = self.post(0, &[
            Buf { addr: a, len: req.len() as u32, device_writes: false },
            Buf { addr: r, len: resp_len as u32, device_writes: true },
        ]);
        let (h, len) = self.used(0).expect("control request completed at once");
        assert_eq!(h, head);
        self.get(r, len as usize)
    }

    fn status_of(&mut self, req: &[u8]) -> u32 {
        snd::code_of(&self.control(req, 4)).unwrap()
    }

    fn set_params(&mut self, p: snd::Params) -> u32 {
        self.status_of(&p.to_bytes())
    }

    fn run(&mut self, period: u32) {
        assert_eq!(self.set_params(params(period)), code::S_OK);
        assert_eq!(self.status_of(&snd::pcm_hdr(code::PCM_PREPARE, STREAM)), code::S_OK);
        assert_eq!(self.status_of(&snd::pcm_hdr(code::PCM_START, STREAM)), code::S_OK);
    }

    /// Post a capture buffer of `n` PCM bytes; returns (head, pcm addr, status addr).
    fn post_rx(&mut self, n: usize) -> (u16, u64, u64) {
        let h = self.alloc(4);
        let d = self.alloc(n);
        let s = self.alloc(8);
        self.put(h, &snd::xfer(STREAM));
        self.put(s, &[0xee; 8]);
        let head = self.post(3, &[
            Buf { addr: h, len: 4, device_writes: false },
            Buf { addr: d, len: n as u32, device_writes: true },
            Buf { addr: s, len: 8, device_writes: true },
        ]);
        (head, d, s)
    }
}

fn caps() -> Caps {
    Caps::browser(48000).unwrap()
}

fn params(period: u32) -> snd::Params {
    snd::Params {
        stream: STREAM,
        buffer_bytes: period * 4,
        period_bytes: period,
        features: 0,
        channels: 2,
        format: fmt::S16,
        rate: snd::rate_code(48000).unwrap(),
    }
}

fn ramp(n: usize, from: u8) -> Vec<u8> {
    (0..n).map(|i| from.wrapping_add(i as u8)).collect()
}

#[test]
fn identifies_as_one_input_stream_with_the_hosts_caps() {
    let mut r = Rig::new(caps());
    assert_eq!(r.dev.read(reg::CONFIG as u64, 4), 0); // jacks
    assert_eq!(r.dev.read(reg::CONFIG as u64 + 4, 4), 1); // streams
    assert_eq!(r.dev.read(reg::CONFIG as u64 + 8, 4), 0); // chmaps
    let resp = r.control(&snd::query_info(code::PCM_INFO, 0, 1, 32), 4 + 32);
    assert_eq!(snd::code_of(&resp), Some(code::S_OK));
    let info = snd::PcmInfo::parse(&resp[4..]).unwrap();
    assert_eq!(info.direction, snd::D_INPUT);
    assert_eq!(snd::choose(&info, snd::Want { rate: 44100, channels: 2 }).unwrap().hz(), 48000);
    // There is no second stream, no jack and no channel map.
    assert_eq!(r.status_of(&snd::query_info(code::PCM_INFO, 1, 1, 32)), code::S_BAD_MSG);
    assert_eq!(r.status_of(&snd::query_info(code::JACK_INFO, 0, 1, 24)), code::S_BAD_MSG);
    assert_eq!(r.status_of(&snd::query_info(code::CHMAP_INFO, 0, 0, 24)), code::S_OK);
    assert_eq!(r.status_of(&0x0300u32.to_le_bytes()), code::S_NOT_SUPP);
}

#[test]
fn features_ok_is_refused_without_version_1() {
    let mut d = MmioMic::new(caps());
    d.write(reg::STATUS as u64, 4, 3);
    d.write(reg::STATUS as u64, 4, 0xb);
    assert_eq!(d.read(reg::STATUS as u64, 4) as u32 & status::FEATURES_OK, 0);
}

#[test]
fn requests_out_of_order_are_bad_messages() {
    let mut r = Rig::new(caps());
    for c in [code::PCM_PREPARE, code::PCM_START, code::PCM_STOP, code::PCM_RELEASE] {
        assert_eq!(r.status_of(&snd::pcm_hdr(c, STREAM)), code::S_BAD_MSG, "{c:#x} before SET_PARAMS");
    }
    assert_eq!(r.set_params(params(1024)), code::S_OK);
    assert_eq!(r.status_of(&snd::pcm_hdr(code::PCM_START, STREAM)), code::S_BAD_MSG);
    assert_eq!(r.status_of(&snd::pcm_hdr(code::PCM_PREPARE, STREAM)), code::S_OK);
    assert_eq!(r.status_of(&snd::pcm_hdr(code::PCM_START, STREAM)), code::S_OK);
    assert!(r.dev.running());
    // Running: parameters are frozen and release needs a stop first.
    assert_eq!(r.set_params(params(1024)), code::S_BAD_MSG);
    assert_eq!(r.status_of(&snd::pcm_hdr(code::PCM_RELEASE, STREAM)), code::S_BAD_MSG);
    assert_eq!(r.status_of(&snd::pcm_hdr(code::PCM_STOP, STREAM)), code::S_OK);
    assert_eq!(r.status_of(&snd::pcm_hdr(code::PCM_START, STREAM)), code::S_OK); // restart after stop
    assert_eq!(r.status_of(&snd::pcm_hdr(code::PCM_STOP, STREAM)), code::S_OK);
    assert_eq!(r.status_of(&snd::pcm_hdr(code::PCM_RELEASE, STREAM)), code::S_OK);
    assert_eq!(r.dev.state(), State::Released);
    assert_eq!(r.status_of(&snd::pcm_hdr(code::PCM_PREPARE, 7)), code::S_BAD_MSG); // no such stream
}

#[test]
fn parameters_outside_the_caps_are_not_supported() {
    let mut r = Rig::new(caps());
    let mut p = params(1024);
    p.rate = snd::rate_code(44100).unwrap();
    assert_eq!(r.set_params(p), code::S_NOT_SUPP);
    let mut p = params(1024);
    p.channels = 3;
    assert_eq!(r.set_params(p), code::S_NOT_SUPP);
    let mut p = params(1024);
    p.format = fmt::U8; // the browser caps do not offer U8
    assert_eq!(r.set_params(p), code::S_NOT_SUPP);
    let mut p = params(1024);
    p.period_bytes = 0;
    assert_eq!(r.set_params(p), code::S_NOT_SUPP);
    assert!(r.dev.params().is_none());
}

#[test]
fn fed_bytes_fill_posted_buffers_in_order() {
    let mut r = Rig::new(caps());
    r.run(256);
    let (h0, d0, s0) = r.post_rx(256);
    let (h1, d1, s1) = r.post_rx(256);
    assert!(r.used(3).is_none(), "nothing captured yet");
    let audio = ramp(600, 1);
    // Fed in odd pieces: the device does not care where the host cuts.
    assert!(!r.dev.feed(&r.m, &audio[..100]));
    assert!(r.dev.feed(&r.m, &audio[100..300]));
    assert_eq!(r.used(3), Some((h0, 256 + 8)));
    r.dev.feed(&r.m, &audio[300..]);
    assert_eq!(r.used(3), Some((h1, 256 + 8)));
    assert_eq!(r.get(d0, 256), audio[..256]);
    assert_eq!(r.get(d1, 256), audio[256..512]);
    for s in [s0, s1] {
        assert_eq!(snd::code_of(&r.get(s, 8)), Some(code::S_OK));
    }
    assert!(r.dev.irq_level());
    r.reg(reg::INTERRUPT_ACK, 1);
    assert!(!r.dev.irq_level());
    // The remaining 88 bytes wait in the FIFO for the next buffer.
    let (h2, d2, _) = r.post_rx(88);
    assert_eq!(r.used(3), Some((h2, 88 + 8)));
    assert_eq!(r.get(d2, 88), audio[512..]);
    assert_eq!(r.dev.stats().delivered, 600);
}

#[test]
fn samples_while_stopped_are_dropped_not_delivered_later() {
    let mut r = Rig::new(caps());
    r.run(64);
    assert_eq!(r.status_of(&snd::pcm_hdr(code::PCM_STOP, STREAM)), code::S_OK);
    let (_, d, _) = r.post_rx(64);
    r.dev.feed(&r.m, &[9; 64]);
    assert!(r.used(3).is_none());
    assert_eq!(r.dev.stats().idle, 64);
    assert_eq!(r.status_of(&snd::pcm_hdr(code::PCM_START, STREAM)), code::S_OK);
    r.dev.feed(&r.m, &ramp(64, 0));
    assert!(r.used(3).is_some());
    assert_eq!(r.get(d, 64), ramp(64, 0));
}

#[test]
fn a_full_fifo_keeps_the_newest_audio() {
    let mut r = Rig::new(caps());
    r.run(64);
    let audio = ramp(FIFO_BYTES + 100, 0);
    r.dev.feed(&r.m, &audio);
    assert_eq!(r.dev.stats().overrun, 100);
    let (_, d, _) = r.post_rx(64);
    assert!(r.used(3).is_some());
    assert_eq!(r.get(d, 64), audio[100..164]);
}

#[test]
fn release_completes_a_partly_filled_buffer_with_what_it_holds() {
    let mut r = Rig::new(caps());
    r.run(256);
    let (h, d, s) = r.post_rx(256);
    r.dev.feed(&r.m, &ramp(40, 5));
    assert!(r.used(3).is_none());
    assert_eq!(r.status_of(&snd::pcm_hdr(code::PCM_STOP, STREAM)), code::S_OK);
    assert_eq!(r.status_of(&snd::pcm_hdr(code::PCM_RELEASE, STREAM)), code::S_OK);
    assert_eq!(r.used(3), Some((h, 40 + 8)));
    assert_eq!(r.get(d, 40), ramp(40, 5));
    // The status follows the buffer's full PCM room, where the driver looks.
    assert_eq!(snd::code_of(&r.get(s, 8)), Some(code::S_OK));
}

#[test]
fn a_capture_buffer_naming_another_stream_is_refused() {
    let mut r = Rig::new(caps());
    r.run(64);
    let h = r.alloc(4);
    let d = r.alloc(64);
    let s = r.alloc(8);
    r.put(h, &snd::xfer(3));
    let head = r.post(3, &[
        Buf { addr: h, len: 4, device_writes: false },
        Buf { addr: d, len: 64, device_writes: true },
        Buf { addr: s, len: 8, device_writes: true },
    ]);
    assert_eq!(r.used(3), Some((head, 8)));
    assert_eq!(snd::code_of(&r.get(s, 8)), Some(code::S_BAD_MSG));
}

#[test]
fn playback_is_refused() {
    let mut r = Rig::new(caps());
    let h = r.alloc(4);
    let d = r.alloc(64);
    let s = r.alloc(8);
    r.put(h, &snd::xfer(STREAM));
    let head = r.post(2, &[
        Buf { addr: h, len: 4, device_writes: false },
        Buf { addr: d, len: 64, device_writes: false },
        Buf { addr: s, len: 8, device_writes: true },
    ]);
    assert_eq!(r.used(2), Some((head, 8)));
    assert_eq!(snd::code_of(&r.get(s, 8)), Some(code::S_BAD_MSG));
}

#[test]
fn feed_f32_converts_to_the_streams_format() {
    let mut r = Rig::new(caps());
    r.run(8); // two S16 stereo frames
    let (_, d, _) = r.post_rx(8);
    r.dev.feed_f32(&r.m, &[0.5, -0.5], 1);
    assert!(r.used(3).is_some());
    let s: Vec<i16> = r.get(d, 8).chunks(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    assert_eq!(s, [16383, 16383, -16383, -16383]);
}

#[test]
fn a_driver_claiming_more_than_the_ring_holds_breaks_the_device() {
    let mut r = Rig::new(caps());
    // Scribble the available index of queue 0 a whole ring ahead.
    let avail = qbase(0) + Sq::LAYOUT.avail as u64;
    r.put(avail + 2, &(Q as u16 * 4).to_le_bytes());
    assert!(r.dev.notify(&r.m, 0));
    assert_ne!(r.rd(reg::STATUS) & status::DEVICE_NEEDS_RESET, 0);
    assert_eq!(r.rd(reg::INTERRUPT_STATUS) & 2, 2);
    // Reset brings it back.
    assert_eq!(r.reg(reg::STATUS, 0), Write::Reset);
    assert_eq!(r.rd(reg::STATUS), 0);
    assert_eq!(r.dev.state(), State::Initial);
}

#[test]
fn a_mic_with_no_driver_drops_everything() {
    let mut d = MmioMic::new(caps());
    let m = Mem(RefCell::new(vec![0; 64]));
    assert!(!d.feed(&m, &[1; 32]));
    assert_eq!(d.stats().idle, 32);
    assert!(!d.notify(&m, 3));
}
