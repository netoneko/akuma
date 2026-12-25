//! Intel HD Audio playback and capture — the metal half.
//!
//! `akuma-hda` (host-tested, `forbid(unsafe_code)`) decides *what* to say: the
//! verb words, the codec's widget graph and the route from an output pin to a
//! DAC, the stream format word, PCM conversion and the ring's arithmetic. This
//! module owns what cannot be host-tested: the BAR0 mapping, the CORB/RIRB and
//! stream DMA memory, and the registers.
//!
//! ## DMA contract
//!
//! The CORB, RIRB, buffer descriptor list and PCM ring are `static`s in `.bss`
//! (the device never sees a caller's buffer). A buffer is the device's from the
//! moment its address is published — CORBWP for a verb, `RUN` for the ring —
//! until the matching completion: RIRBWP moving, or `LPIB` having passed a
//! ring byte. x86 DMA is cache-coherent, so ordering is a `fence`, not a flush.
//!
//! ## What the first bring-up got wrong
//!
//! It hand-assembled verbs as hex literals with the node id one nibble too high
//! (so it configured a widget 0x22 that does not exist), wrote the stream
//! format at `SD+0x14` (reserved; `SDnFMT` is `+0x12`) and the last-valid-index
//! at `SD+0x10` (`SDnFIFOS`, read-only; `SDnLVI` is `+0x0C`), converted 24-bit
//! audio that `wavplay` had already converted to 16, and accepted any
//! rate/format/channel ioctl without remembering it. Every readback it used to
//! declare success read a phantom. See `docs/archive/AKUMA_AMD64_HDA_AUDIO_BRIEF.md`.

use akuma_kernel_amd64::drivers::services::{lapic, pci, sched, serial, usermode};
use akuma_hda::codec::{self, InputRole, Kind, PinRole, VerbBus, VerbList};
use akuma_hda::stream::{self, PlayRing, SampleFormat};
use akuma_dma::align::{A128, A4K};
use akuma_dma::DmaArray;
use akuma_hda::controller::{self, Family};
use akuma_hda::{quirks, reg, verb, Regs16, RegsW16};
use akuma_primitives::mmio::MmioWindow;
use core::sync::atomic::{fence, Ordering};
use spinning_top::Spinlock;


/// Stream tag used for playback (1..=15; 0 means "unbound").
const TAG: u8 = 1;
/// The DAC amplifier's level as a percentage of its 0 dB step, for a path that
/// ends at a headphone or line-out jack. 64 is the level Linux left the
/// trashcan's ALC662 at when its headphones were audible.
const DAC_PCT: u8 = 64;
/// The same for a path that ends at built-in speakers. On the ALC287 (0x57
/// steps, 0 dB at the top, about 0.75 dB a step) 85 % is 13 steps down, about
/// -10 dB: what a listener hears as half as loud as 0 dB, which the user found
/// too loud on yoga7. 64 % (about -24 dB) was too quiet. A DAC shared by a jack
/// and the speakers ends at this level, since speaker paths are set up last.
/// There is no mixer yet (FUTURE_WORK F13).
const SPEAKER_DAC_PCT: u8 = 85;

/// Ring geometry: 32 fragments of 8 KiB (256 KiB, ~1.4 s of 48 kHz stereo) —
/// larger than the buffer an ALSA program asks of `/dev/dsp`, so
/// its writes, which never exceed what that buffer has free, do not block.
const NFRAG: usize = 32;
const FRAG: usize = 8192;
const RING_BYTES: usize = NFRAG * FRAG;
/// Bytes kept between the write point and the hardware's read point.
const GUARD: u32 = 1024;

/// Stream tag used for capture. Input and output tags are separate spaces;
/// 2 keeps the two apart in a register dump anyway.
const TAG_IN: u8 = 2;
/// Capture ring: 16 fragments of 4 KiB (64 KiB, ~340 ms of 48 kHz stereo).
const IN_NFRAG: usize = 16;
const IN_FRAG: usize = 4096;
const IN_BYTES: usize = IN_NFRAG * IN_FRAG;
/// Bytes behind `LPIB` not handed to a reader: the position counts what left
/// the link, which can be ahead of what reached memory by the FIFO's worth.
const IN_HOLD: u64 = 256;

// ---------------------------------------------------------------------------
// DMA memory
// ---------------------------------------------------------------------------

/// The DMA position buffer: one 8-byte slot per stream descriptor, the first
/// word being the stream's position. Written by the controller, so it is
/// always read after a cache-line flush.
static POSBUF: DmaArray<u32, 32, A128> = DmaArray::new();
static CORB: DmaArray<u32, 256, A128> = DmaArray::new();
static RIRB: DmaArray<u64, 256, A128> = DmaArray::new();
static BDL: DmaArray<[u32; 4], NFRAG, A128> = DmaArray::new();
static RING: DmaArray<u8, RING_BYTES, A4K> = DmaArray::new();
static BDL_IN: DmaArray<[u32; 4], IN_NFRAG, A128> = DmaArray::new();
static RING_IN: DmaArray<u8, IN_BYTES, A4K> = DmaArray::new();

/// The capture route and its stream (input stream descriptor 0).
struct Capture {
    /// Offset of input stream descriptor 0.
    sd: usize,
    /// The input converter that feeds it.
    adc: u8,
    running: bool,
    /// `LPIB` when last read.
    last: u32,
    /// Bytes the controller has written since `RUN`, and bytes read out.
    produced: u64,
    consumed: u64,
    overruns: u32,
}

fn phys(addr: usize) -> u64 {
    akuma_primitives::addr::virt_to_phys(addr) as u64
}

// ---------------------------------------------------------------------------
// MMIO
// ---------------------------------------------------------------------------

/// BAR0. Every access is naturally aligned and exactly the register's width;
/// the controller answers `0xff` to a halfword read that straddles a dword.
/// The window checks both, so a stray offset panics rather than poking RAM.
struct Mmio {
    win: MmioWindow,
}

impl Mmio {
    fn r8(&self, off: usize) -> u8 {
        self.win.read(off)
    }
    fn w8(&self, off: usize, v: u8) {
        self.win.write(off, v);
    }
    fn r32(&self, off: usize) -> u32 {
        self.win.read(off)
    }
}

impl Regs16 for Mmio {
    fn r16(&self, off: usize) -> u16 {
        self.win.read(off)
    }
}

impl RegsW16 for Mmio {
    fn w16(&self, off: usize, v: u16) {
        self.win.write(off, v);
    }
    fn w32(&self, off: usize, v: u32) {
        self.win.write(off, v);
    }
}

// ---------------------------------------------------------------------------
// Time
// ---------------------------------------------------------------------------

fn now_us() -> Option<u64> {
    lapic::tsc_uptime_us()
}

/// A bounded wait. Uses the TSC when it is calibrated and a spin count when it
/// is not, so no loop in this file can outlive its budget on either path.
struct Wait {
    t0: Option<u64>,
    spins: u64,
    us: u64,
}

impl Wait {
    fn new(us: u64) -> Self {
        Self { t0: now_us(), spins: 0, us }
    }
    /// `true` once the budget is spent.
    fn expired(&mut self) -> bool {
        self.spins += 1;
        match self.t0 {
            Some(t0) => now_us().is_some_and(|n| n.saturating_sub(t0) > self.us),
            None => self.spins > self.us * 200,
        }
    }
}

fn delay_us(us: u64) {
    let mut w = Wait::new(us);
    while !w.expired() {
        core::hint::spin_loop();
    }
}

// ---------------------------------------------------------------------------
// Console helpers (no allocation: `serial` writes straight to the port)
// ---------------------------------------------------------------------------

fn p(s: &str) {
    serial::puts(s);
}
fn hx(v: u64, nibbles: u32) {
    serial::put_hexn(v, nibbles);
}
fn dec(v: u64) {
    serial::put_dec(v);
}

// ---------------------------------------------------------------------------
// The controller
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum PosSrc {
    /// `SDnLPIB`, the link position register.
    Lpib,
    /// The DMA position buffer in memory.
    PosBuf,
    /// Nothing reports position: derive it from the clock.
    Clock,
}

#[allow(clippy::struct_excessive_bools, reason = "independent device-state flags (ring in use, running, ...), not a state machine")]
struct Hda {
    regs: Mmio,
    /// Codec address (lowest set bit of STATESTS).
    cad: u8,
    /// CORB/RIRB unusable; verbs go through the immediate command registers.
    use_ici: bool,
    /// RIRB entries consumed so far (the index we last saw RIRBWP at).
    rirb_rp: u8,
    /// Offset of output stream descriptor 0.
    sd: usize,
    /// DACs that carry the stream (unique).
    dacs: [u8; 4],
    ndacs: usize,
    // Playback parameters (what `/dev/dsp` last asked for).
    rate: u32,
    channels: u8,
    fmt: SampleFormat,
    // Playback state.
    configured: bool,
    running: bool,
    /// Where playback position comes from. Starts at `Lpib`; a source that has
    /// not moved 60 ms after `RUN` is replaced by the next one.
    pos_src: PosSrc,
    /// Index of output stream 0 among all stream descriptors (its slot in the
    /// DMA position buffer).
    sd_index: usize,
    /// The first DAC's supported PCM sizes/rates (parameter 0xA); 0 = unknown.
    pcm: u32,
    ring: PlayRing,
    played_frames: u64,
    output_enabled: bool,
    start_frames: u32,
    oss_drain: Option<Drain>,
    t_run: u64,
    t_obs: u64,
    underruns: u32,
    /// The codec's widget graph, kept for `dump_state`.
    graph: Option<codec::Graph>,
    /// The capture route, when the codec has a microphone or line in an ADC
    /// reaches and the controller has an input stream.
    cap: Option<Capture>,
}

/// The controller once `init` succeeded. `/dev/dsp` exists exactly when the
/// backend below is registered, which happens after this is filled.
static HDA: Spinlock<Option<Hda>> = Spinlock::new(None);

impl Hda {
    // ---- command transport ------------------------------------------------

    /// Bring up the CORB and RIRB (HDA 1.0a §4.4, the sequence Linux's
    /// `azx_init_cmd_io` uses). `false` if the rings will not start.
    fn rings_init(&mut self) -> bool {
        let r = &self.regs;
        r.w8(reg::CORBCTL, 0);
        r.w8(reg::RIRBCTL, 0);
        let mut w = Wait::new(2_000);
        while (r.r8(reg::CORBCTL) & 2 != 0 || r.r8(reg::RIRBCTL) & 2 != 0) && !w.expired() {}

        // 256-entry rings, if the controller supports them (size cap bit 6).
        if r.r8(reg::CORBSIZE) & 0x40 == 0 || r.r8(reg::RIRBSIZE) & 0x40 == 0 {
            p("[HDA] rings: no 256-entry support\n");
            return false;
        }
        r.w8(reg::CORBSIZE, 0x02);
        r.w8(reg::RIRBSIZE, 0x02);

        let (cb, rb) = (phys(CORB.addr()), phys(RIRB.addr()));
        r.w32(reg::CORBLBASE, cb as u32);
        r.w32(reg::CORBUBASE, (cb >> 32) as u32);
        r.w32(reg::RIRBLBASE, rb as u32);
        r.w32(reg::RIRBUBASE, (rb >> 32) as u32);

        // CORB read pointer reset: set the strobe, wait for it to read back,
        // clear it, wait for that to read back.
        r.w16(reg::CORBRP, 0x8000);
        let mut w = Wait::new(2_000);
        while r.r16(reg::CORBRP) & 0x8000 == 0 && !w.expired() {}
        r.w16(reg::CORBRP, 0);
        let mut w = Wait::new(2_000);
        while r.r16(reg::CORBRP) & 0x8000 != 0 && !w.expired() {}
        r.w16(reg::CORBWP, 0);

        r.w16(reg::RIRBWP, 0x8000);
        self.rirb_rp = 0;
        r.w16(reg::RINTCNT, 0xFF);
        r.w8(reg::RIRBSTS, 0x05);
        r.w8(reg::RIRBCTL, 0x03); // DMA enable + response IRQ (INTCTL stays 0: no interrupt)
        r.w8(reg::CORBCTL, 0x02); // RUN
        let mut w = Wait::new(2_000);
        while (r.r8(reg::CORBCTL) & 2 == 0 || r.r8(reg::RIRBCTL) & 2 == 0) && !w.expired() {}
        r.r8(reg::CORBCTL) & 2 != 0 && r.r8(reg::RIRBCTL) & 2 != 0
    }

    fn send_corb(&mut self, v: u32) -> Option<u32> {
        let r = &self.regs;
        let wp = (r.r16(reg::CORBWP) & 0xFF) as usize;
        let np = (wp + 1) & 0xFF;
        // The controller reads this slot only after the CORBWP write below
        // publishes it.
        CORB.set(np, v);
        CORB.flush(np * 4, 4);
        fence(Ordering::SeqCst);
        r.w16(reg::CORBWP, np as u16);

        let mut wait = Wait::new(50_000);
        loop {
            let rwp = (r.r16(reg::RIRBWP) & 0xFF) as u8;
            if rwp != self.rirb_rp {
                fence(Ordering::SeqCst);
                let mut resp = None;
                let mut k = self.rirb_rp;
                while k != rwp {
                    k = k.wrapping_add(1);
                    // The controller wrote this entry before advancing RIRBWP
                    // past it; evict our stale line first.
                    RIRB.flush(usize::from(k) * 8, 8);
                    let entry = RIRB.get(usize::from(k));
                    let ex = (entry >> 32) as u32;
                    if ex & 0x10 != 0 {
                        continue; // unsolicited: not the answer to what we sent
                    }
                    if resp.is_none() {
                        resp = Some(entry as u32);
                    }
                }
                self.rirb_rp = rwp;
                r.w8(reg::RIRBSTS, 0x05);
                return resp;
            }
            if wait.expired() {
                return None;
            }
            core::hint::spin_loop();
        }
    }

    /// Immediate command interface: one verb at a time, no DMA. The fallback
    /// Linux takes when the rings will not answer.
    fn send_ici(&self, v: u32) -> Option<u32> {
        let r = &self.regs;
        let mut w = Wait::new(5_000);
        while r.r16(reg::IRS) & 1 != 0 {
            if w.expired() {
                return None;
            }
        }
        r.w16(reg::IRS, 0x02); // clear a stale IRV (write 1 to clear)
        r.w32(reg::ICW, v);
        r.w16(reg::IRS, 0x01); // ICB: go
        let mut w = Wait::new(50_000);
        loop {
            let s = r.r16(reg::IRS);
            if s & 1 == 0 && s & 2 != 0 {
                return Some(r.r32(reg::IRR));
            }
            if w.expired() {
                return None;
            }
        }
    }

    fn run(&mut self, list: &VerbList) -> usize {
        let mut failed = 0;
        for &v in list.as_slice() {
            if self.send(v).is_none() {
                failed += 1;
            }
        }
        failed
    }

    // ---- stream -------------------------------------------------------------

    /// Reset the stream descriptor and program it for the current parameters,
    /// and bind the DACs to it. The stream is left stopped.
    /// Stop stream descriptor `sd` and pulse its reset (HDA 1.0a §3.3.35).
    fn sd_reset(&self, sd: usize) {
        let r = &self.regs;
        r.w8(sd + reg::SD_CTL, 0);
        let mut w = Wait::new(2_000);
        while r.r8(sd + reg::SD_CTL) & 2 != 0 && !w.expired() {}
        // Stream reset: SRST high (wait for it to stick), then low.
        r.w8(sd + reg::SD_CTL, 1);
        let mut w = Wait::new(2_000);
        while r.r8(sd + reg::SD_CTL) & 1 == 0 && !w.expired() {}
        r.w8(sd + reg::SD_CTL, 0);
        let mut w = Wait::new(2_000);
        while r.r8(sd + reg::SD_CTL) & 1 != 0 && !w.expired() {}
    }

    fn stream_setup(&mut self) -> bool {
        let Some(fw) = stream::format_word(self.rate, 16, 2) else { return false };
        let sd = self.sd;
        self.sd_reset(sd);
        let r = &self.regs;

        // The stream is stopped, so the device is not reading the BDL.
        let ring = phys(RING.addr());
        {
            let mut bdl = BDL.view_mut();
            for (i, e) in bdl.iter_mut().enumerate() {
                *e = stream::bdl_entry(ring + (i * FRAG) as u64, FRAG as u32, true);
            }
        }
        let bdl = phys(BDL.addr());
        BDL.flush(0, BDL.size_bytes());
        r.w8(sd + reg::SD_STS, 0x1C); // clear BCIS | FIFOE | DESE
        r.w32(sd + reg::SD_BDPL, bdl as u32);
        r.w32(sd + reg::SD_BDPU, (bdl >> 32) as u32);
        r.w32(sd + reg::SD_CBL, RING_BYTES as u32);
        r.w16(sd + reg::SD_LVI, (NFRAG - 1) as u16);
        r.w16(sd + reg::SD_FMT, fw);
        r.w8(sd + reg::SD_CTL + 2, TAG << 4); // stream tag, bits 23:20

        let mut l = VerbList::new();
        for &dac in &self.dacs[..self.ndacs] {
            codec::stream_verbs(dac, TAG, fw, &mut l);
        }
        let failed = self.run(&l);
        RING.view_mut().fill(0);
        RING.flush(0, RING_BYTES);
        self.ring = PlayRing::new(RING_BYTES as u32);
        self.running = false;
        self.pos_src = PosSrc::Lpib;
        self.configured = true;
        failed == 0
    }

    /// Start at the OSS fragment threshold when the output trigger permits it.
    fn should_run(&self) -> bool {
        !self.running && self.output_enabled
            && self.ring.buffered() >= u64::from(self.start_frames.max(1)) * 4
    }

    fn stream_run(&mut self) {
        self.regs.w8(self.sd + reg::SD_CTL, 0x02);
        self.running = true;
        self.t_run = now_us().unwrap_or(0);
        self.t_obs = self.t_run;
    }

    fn stream_stop(&mut self) {
        self.regs.w8(self.sd + reg::SD_CTL, 0);
        self.running = false;
        self.configured = false;
    }

    // ---- capture ------------------------------------------------------------

    /// Program input stream 0 at 48 kHz S16 stereo, bind the ADC to it and
    /// set `RUN`. The ring is the device's from here until [`Self::cap_stop`].
    fn cap_start(&mut self) -> bool {
        let Some(fw) = stream::format_word(48_000, 16, 2) else { return false };
        let Some((sd, adc)) = self.cap.as_ref().map(|c| (c.sd, c.adc)) else { return false };
        self.sd_reset(sd);
        let ring = phys(RING_IN.addr());
        {
            let mut bdl = BDL_IN.view_mut();
            for (i, e) in bdl.iter_mut().enumerate() {
                *e = stream::bdl_entry(ring + (i * IN_FRAG) as u64, IN_FRAG as u32, false);
            }
        }
        BDL_IN.flush(0, BDL_IN.size_bytes());
        let bdl = phys(BDL_IN.addr());
        let r = &self.regs;
        r.w8(sd + reg::SD_STS, 0x1C);
        r.w32(sd + reg::SD_BDPL, bdl as u32);
        r.w32(sd + reg::SD_BDPU, (bdl >> 32) as u32);
        r.w32(sd + reg::SD_CBL, IN_BYTES as u32);
        r.w16(sd + reg::SD_LVI, (IN_NFRAG - 1) as u16);
        r.w16(sd + reg::SD_FMT, fw);
        r.w8(sd + reg::SD_CTL + 2, TAG_IN << 4);
        let mut l = VerbList::new();
        codec::stream_verbs(adc, TAG_IN, fw, &mut l);
        if self.run(&l) != 0 {
            return false;
        }
        fence(Ordering::SeqCst);
        self.regs.w8(sd + reg::SD_CTL, 0x02);
        if let Some(c) = self.cap.as_mut() {
            c.running = true;
            c.last = 0;
            c.produced = 0;
            c.consumed = 0;
        }
        true
    }

    /// Stop input stream 0 and unbind the ADC.
    fn cap_stop(&mut self) {
        let Some((sd, adc, overruns)) = self.cap.as_mut().map(|c| {
            c.running = false;
            (c.sd, c.adc, core::mem::take(&mut c.overruns))
        }) else {
            return;
        };
        self.regs.w8(sd + reg::SD_CTL, 0);
        let mut l = VerbList::new();
        l.push(verb::set_stream(adc, 0, 0));
        self.run(&l);
        if overruns != 0 {
            p("[HDA] capture overruns: ");
            dec(u64::from(overruns));
            p("\n");
        }
    }

    /// Fold the input stream's `LPIB` into the produced total; when the reader
    /// has fallen a whole ring behind, drop the oldest audio.
    fn cap_observe(&mut self) {
        let Some(c) = self.cap.as_mut() else { return };
        if !c.running {
            return;
        }
        let lpib = self.regs.r32(c.sd + reg::SD_LPIB);
        if lpib as usize >= IN_BYTES {
            return;
        }
        let delta = (lpib as usize + IN_BYTES - c.last as usize) % IN_BYTES;
        c.last = lpib;
        c.produced += delta as u64;
        let keep = (IN_BYTES - IN_FRAG) as u64;
        if c.produced - c.consumed > keep {
            c.consumed = (c.produced - keep) & !3;
            c.overruns = c.overruns.saturating_add(1);
        }
    }

    /// Captured bytes a reader may take now.
    fn cap_avail(&mut self) -> usize {
        self.cap_observe();
        self.cap.as_ref().map_or(0, |c| {
            usize::try_from(c.produced.saturating_sub(c.consumed + IN_HOLD)).unwrap_or(0) & !3
        })
    }

    /// Copy captured frames into `out`; whole frames, 0 if none are waiting.
    fn cap_read(&mut self, out: &mut [u8]) -> usize {
        let n = self.cap_avail().min(out.len() & !3);
        let Some(c) = self.cap.as_mut() else { return 0 };
        let mut done = 0;
        while done < n {
            let off = ((c.consumed + done as u64) % IN_BYTES as u64) as usize;
            let len = (n - done).min(IN_BYTES - off);
            // The controller wrote these bytes; read them past any stale line.
            RING_IN.flush(off, len);
            RING_IN.read_range(off, len, |src| out[done..done + len].copy_from_slice(src));
            done += len;
        }
        c.consumed += n as u64;
        n
    }

    /// The position-buffer slot for the output stream.
    fn posbuf(&self) -> u32 {
        // `sd_index` < 16, so the slot is inside the 128-byte buffer; the
        // controller writes it, hence the flush before the read.
        let i = self.sd_index * 2;
        POSBUF.flush(i * 4, 4);
        POSBUF.get(i)
    }

    /// Zero the ring bytes the hardware consumed between totals `from` and `to`.
    ///
    /// The ring is cyclic and the hardware never stops on its own: when the
    /// writer goes away (a killed player never reaches `close`) it laps the
    /// ring forever. Leaving played audio in the ring makes that a stuttering
    /// replay of the last few hundred milliseconds; leaving zeros makes it
    /// silence. The bytes behind the play position are ones the hardware has
    /// already fetched, and the writer cannot reach them yet (it stops
    /// `GUARD` short of a full lap), so this races with neither.
    fn silence_consumed(from: u64, to: u64) {
        let n = (to - from).min(RING_BYTES as u64) as usize;
        if n == 0 {
            return;
        }
        let off = (from % RING_BYTES as u64) as usize;
        let first = n.min(RING_BYTES - off);
        // Both spans are inside the ring (`off + first` <= RING_BYTES,
        // `n - first` <= off); the slice indexing checks it.
        RING.view_mut()[off..off + first].fill(0);
        RING.view_mut()[..n - first].fill(0);
        RING.flush(off, first);
        RING.flush(0, n - first);
    }

    /// Fold the hardware position into the ring.
    fn observe(&mut self) {
        let now = now_us().unwrap_or(0);
        let pos = match self.pos_src {
            PosSrc::Lpib => self.regs.r32(self.sd + reg::SD_LPIB),
            PosSrc::PosBuf => self.posbuf(),
            PosSrc::Clock => {
                let bps = u64::from(self.rate) * 4;
                ((now.saturating_sub(self.t_run) * bps / 1_000_000) % RING_BYTES as u64) as u32
            }
        };
        let before = self.ring.consumed();
        let missed = self.running && now.saturating_sub(self.t_obs) > self.lap_us();
        self.ring.observe(pos);
        let consumed_frames = if missed {
            self.ring.written() / 4 - before.min(self.ring.written()) / 4
        } else {
            self.ring.consumed().min(self.ring.written()) / 4
                - before.min(self.ring.written()) / 4
        };
        self.played_frames += consumed_frames;
        if self.pos_src != PosSrc::Clock {
            Self::silence_consumed(before, self.ring.consumed());
        }
        // A source that has not moved 60 ms after RUN does not work on this
        // controller: move to the next.
        if self.running && self.ring.consumed() == 0 && self.pos_src != PosSrc::Clock
            && now.saturating_sub(self.t_run) > 60_000 && self.t_run != 0
        {
            if self.pos_src == PosSrc::Lpib && self.posbuf() != 0 {
                p("[HDA] LPIB not advancing; using the DMA position buffer\n");
                self.pos_src = PosSrc::PosBuf;
            } else {
                p("[HDA] no position source advancing; pacing by clock\n");
                self.pos_src = PosSrc::Clock;
            }
        }
        self.t_obs = now;
        if missed {
            self.stream_stop();
            self.ring = PlayRing::new(RING_BYTES as u32);
        }
    }

    /// One lap of the ring, in µs.
    fn lap_us(&self) -> u64 {
        RING_BYTES as u64 * 1_000_000 / (u64::from(self.rate) * 4)
    }

    /// Queue as much PCM as the ring has room for. Returns the bytes consumed
    /// from `data` (a trailing partial frame is left for the caller)
    /// and whether it stopped because the ring is full. **It never waits**: the
    /// caller drops the `HDA` lock, [`pause`]s and calls again, so no other
    /// `/dev/dsp` caller spins on the lock while this one is parked
    /// ([`dsp_write`]).
    fn write(&mut self, data: &[u8]) -> (usize, bool) {
        let mut src = data;
        let mut tmp = [0u8; 2048];
        while !src.is_empty() {
            if !self.configured && !self.stream_setup() {
                p("[HDA] stream setup failed\n");
                return (data.len() - src.len(), false);
            }
            if self.running {
                // A lap missed while nobody was writing loses count of the
                // position (LPIB only says where in the ring the hardware is),
                // and either way the hardware is replaying stale bytes.
                let missed = now_us().unwrap_or(0).saturating_sub(self.t_obs) > self.lap_us();
                self.observe();
                if self.ring.underrun() || missed {
                    self.underruns += 1;
                    self.stream_stop();
                    continue;
                }
            }
            let space = self.ring.space(GUARD) & !3;
            if space < 4 {
                return (data.len() - src.len(), true);
            }
            let room = space.min(tmp.len());
            let (ci, co) = stream::to_s16_stereo(self.fmt, self.channels, src, &mut tmp[..room]);
            if co == 0 {
                break; // the OSS adapter stages partial frames across write calls
            }
            let (off, first, second) = self.ring.reserve(co);
            // `reserve` handed out `[off, off+first)` and `[0, second)`, which
            // `space` proved the hardware has already consumed.
            {
                let mut ring = RING.view_mut();
                ring[off..off + first].copy_from_slice(&tmp[..first]);
                ring[..second].copy_from_slice(&tmp[first..first + second]);
            }
            RING.flush(off, first);
            RING.flush(0, second);
            src = &src[ci..];
            if self.should_run() {
                fence(Ordering::SeqCst);
                self.stream_run();
            }
        }
        (data.len() - src.len(), false)
    }

    /// Append up to `bytes` of digital silence (16-bit stereo zeros) to the
    /// ring; returns how many are still to go (non-zero: the ring is full).
    /// Never waits, as `write`.
    fn push_silence(&mut self, mut bytes: usize) -> usize {
        while bytes > 0 && self.configured {
            if self.running {
                self.observe();
            }
            let n = self.ring.space(GUARD).min(bytes) & !3;
            if n < 4 {
                return bytes;
            }
            let (off, first, second) = self.ring.reserve(n);
            // As in `write`; the spans are ones `space` proved consumed.
            {
                let mut ring = RING.view_mut();
                ring[off..off + first].fill(0);
                ring[..second].fill(0);
            }
            RING.flush(off, first);
            RING.flush(0, second);
            bytes -= n;
            if self.should_run() {
                fence(Ordering::SeqCst);
                self.stream_run();
            }
        }
        0
    }

    /// One step of "play out what is buffered and stop the stream": `true`
    /// once stopped. Like `write` it never waits; [`drain`] loops it with the
    /// `HDA` lock dropped between steps.
    fn drain_step(&mut self, d: &mut Drain) -> bool {
        if !self.configured {
            return true;
        }
        // The position register runs ahead of what has left the converter (an
        // emulated controller by a whole buffer, real silicon by its FIFO and
        // the DAC pipeline): stopping the moment it reaches the last real
        // sample truncates the tail. 100 ms of silence behind the audio costs
        // nothing on a path that runs once, at close.
        let silence = match d {
            Drain::Start => Some(self.rate as usize * 4 / 10),
            Drain::Silence(left) => Some(*left),
            Drain::Wait(_) => None,
        };
        if let Some(bytes) = silence {
            let left = self.push_silence(bytes);
            if left > 0 && self.configured {
                *d = Drain::Silence(left);
                return false;
            }
            if !self.running && self.ring.buffered() > 0 {
                fence(Ordering::SeqCst);
                self.stream_run();
            }
            if !self.running {
                self.stream_stop();
                return true;
            }
            *d = Drain::Wait(Wait::new(self.lap_us() + 200_000));
        }
        if let Drain::Wait(w) = d {
            self.observe();
            if !(self.ring.underrun() || w.expired()) {
                return false;
            }
        }
        self.stream_stop();
        true
    }
}

/// Where a [`Hda::drain_step`] sequence is: silence still to queue (sized on
/// the first step), then the wait for the hardware to play it out.
enum Drain {
    Start,
    Silence(usize),
    Wait(Wait),
}

/// Between two steps of a `/dev/dsp` operation that found the ring full, with
/// the `HDA` lock **not** held. A process yields (`yield_now` opens the BKL
/// window, so the core runs others); at boot, before the scheduler, it spins.
///
/// Waiting with the lock held was a whole-machine hang: the parked writer kept
/// `HDA` while it was off its core, the next `/dev/dsp` caller (a second
/// Chromium configuring the device) spun on `HDA` with the BKL held, and the
/// writer could never be scheduled again to release it
/// (`docs/archive/SOUND_DSP_LOCK_HELD_ACROSS_YIELD.md`).
fn pause() {
    if usermode::current_process().is_some() {
        sched::yield_now();
    } else {
        core::hint::spin_loop();
    }
}

/// Play out what is buffered and stop the stream, then run `f` on the stopped
/// device under the same hold (`None` without a device).
fn drain<R>(f: impl FnOnce(&mut Hda) -> R) -> Option<R> {
    let mut d = Drain::Start;
    let mut f = Some(f);
    loop {
        {
            let mut g = HDA.lock();
            let h = g.as_mut()?;
            if h.drain_step(&mut d) {
                return f.take().map(|f| f(h));
            }
        }
        pause();
    }
}

impl VerbBus for Hda {
    fn send(&mut self, v: u32) -> Option<u32> {
        let v = verb::with_cad(v, self.cad);
        if self.use_ici { self.send_ici(v) } else { self.send_corb(v) }
    }
}

// ---------------------------------------------------------------------------
// Bring-up
// ---------------------------------------------------------------------------

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::OutputConverter => "dac",
        Kind::InputConverter => "adc",
        Kind::Mixer => "mixer",
        Kind::Selector => "selector",
        Kind::Pin => "pin",
        Kind::Other(_) => "other",
        Kind::Absent => "-",
    }
}

fn role_name(r: PinRole) -> &'static str {
    match r {
        PinRole::LineOut => "line-out",
        PinRole::Speaker => "speaker",
        PinRole::Headphone => "headphone",
    }
}

/// Print the widget graph once — the runbook's step 4, which is where a wrong
/// turn is silent.
fn print_graph(g: &codec::Graph) {
    p("[HDA] graph: afg=0x");
    hx(u64::from(g.afg), 2);
    p(" widgets=");
    dec(u64::from(g.count));
    p("\n");
    for w in g.iter() {
        if matches!(w.kind, Kind::Other(_)) {
            continue;
        }
        p("[HDA]   ");
        hx(u64::from(w.nid), 2);
        p(" ");
        p(kind_name(w.kind));
        if w.kind == Kind::Pin {
            p(" cfg=");
            hx(u64::from(w.pin_cfg), 8);
            if let Some(role) = w.output_role() {
                p(" ");
                p(role_name(role));
            }
        }
        if w.nconn > 0 {
            p(" <-");
            for c in &w.conn[..usize::from(w.nconn)] {
                p(" ");
                hx(u64::from(*c), 2);
            }
        }
        p("\n");
    }
}

/// Read back and print what the codec actually holds for every DAC, mixer and
/// output pin — the evidence that separates "the verbs were wrong" from "the
/// verbs were right and the analog side is somewhere we have not looked".
fn dump_state(h: &mut Hda, when: &str) {
    let Some(g) = h.graph.take() else { return };
    p("[HDA] state ");
    p(when);
    p(":\n");
    let gpio = h.send(verb::get_param(g.afg, verb::param::GPIO_COUNT)).unwrap_or(0);
    p("[HDA]   afg power=0x");
    hx(u64::from(h.send(verb::get_power(g.afg)).unwrap_or(0xFFFF)), 2);
    p(" gpios=");
    dec(u64::from(gpio & 0xFF));
    p(" data=0x");
    hx(u64::from(h.send(verb::get_gpio_data(g.afg)).unwrap_or(0xFFFF)), 2);
    p(" enable=0x");
    hx(u64::from(h.send(verb::get_gpio_enable(g.afg)).unwrap_or(0xFFFF)), 2);
    p(" dir=0x");
    hx(u64::from(h.send(verb::get_gpio_dir(g.afg)).unwrap_or(0xFFFF)), 2);
    p("\n");
    for w in g.iter() {
        let interesting = match w.kind {
            Kind::OutputConverter | Kind::Mixer => true,
            Kind::Pin => w.output_role().is_some(),
            _ => false,
        };
        if !interesting {
            continue;
        }
        p("[HDA]   ");
        hx(u64::from(w.nid), 2);
        p(" ");
        p(kind_name(w.kind));
        p(" pwr=0x");
        hx(u64::from(h.send(verb::get_power(w.nid)).unwrap_or(0xFFFF)), 2);
        if w.kind == Kind::OutputConverter {
            p(" stream=0x");
            hx(u64::from(h.send(verb::get_stream(w.nid)).unwrap_or(0xFFFF)), 2);
            p(" fmt=0x");
            hx(u64::from(h.send(verb::get_conv_fmt(w.nid)).unwrap_or(0xFFFF)), 4);
        }
        if w.kind == Kind::Pin {
            p(" ctl=0x");
            hx(u64::from(h.send(verb::get_pin_ctrl(w.nid)).unwrap_or(0xFFFF)), 2);
            p(" eapd=0x");
            hx(u64::from(h.send(verb::get_eapd(w.nid)).unwrap_or(0xFFFF)), 2);
            p(" sense=0x");
            hx(u64::from(h.send(verb::get_pin_sense(w.nid)).unwrap_or(0xFFFF)), 8);
        }
        if w.nconn > 1 && w.kind != Kind::Mixer {
            p(" sel=");
            dec(u64::from(h.send(verb::get_conn_sel(w.nid)).unwrap_or(0xFF)));
        }
        if w.has_out_amp() {
            p(" out=");
            hx(u64::from(h.send(verb::get_amp(w.nid, true, true, 0)).unwrap_or(0xFFFF)), 2);
            p("/");
            hx(u64::from(h.send(verb::get_amp(w.nid, true, false, 0)).unwrap_or(0xFFFF)), 2);
        }
        if w.has_in_amp() {
            p(" in[");
            for i in 0..w.nconn.max(1) {
                if i > 0 {
                    p(" ");
                }
                hx(u64::from(h.send(verb::get_amp(w.nid, false, true, i)).unwrap_or(0xFFFF)), 2);
            }
            p("]");
        }
        p("\n");
    }
    h.graph = Some(g);
}

fn print_verify(h: &mut Hda, pin: u8, dac: u8) {
    let stream = h.send(verb::get_stream(dac)).unwrap_or(0xFFFF);
    let fmt = h.send(verb::get_conv_fmt(dac)).unwrap_or(0xFFFF);
    let amp = h.send(verb::get_amp(dac, true, true, 0)).unwrap_or(0xFFFF);
    let pctl = h.send(verb::get_pin_ctrl(pin)).unwrap_or(0xFFFF);
    let pow = h.send(verb::get_power(dac)).unwrap_or(0xFFFF);
    p("[HDA] verify dac 0x");
    hx(u64::from(dac), 2);
    p(": stream=0x");
    hx(u64::from(stream), 2);
    p(" fmt=0x");
    hx(u64::from(fmt), 4);
    p(" amp=0x");
    hx(u64::from(amp), 2);
    p(" power=0x");
    hx(u64::from(pow), 2);
    p("  pin 0x");
    hx(u64::from(pin), 2);
    p(" ctl=0x");
    hx(u64::from(pctl), 2);
    p("\n");
}

// Keep the PCI enumeration temporaries off the codec graph's stack frame.
#[inline(never)]
fn find_controller() -> Option<(pci::Device, Family)> {
    // The census, and the first function this driver takes: a GPU's HDMI
    // function is class 04:03 too (NVIDIA on the trashcan, Radeon on yoga7).
    let mut pick: Option<(pci::Device, Family)> = None;
    pci::for_each(|d| {
        if d.header.is_audio() {
            p("[HDA] audio function ");
            hx(u64::from(d.header.vendor_id), 4);
            p(":");
            hx(u64::from(d.header.device_id), 4);
            p("\n");
            if pick.is_none()
                && let Some(f) = controller::family(d.header.vendor_id)
            {
                pick = Some((*d, f));
            }
        }
    });
    pick
}

/// Find the Intel HDA controller, bring it and its codec up, and register
/// `/dev/dsp`. Best-effort: on any failure it prints one line and returns, and
/// the box boots without sound. `selftest` plays a one-second tone through the
/// same write path `wavplay` uses.
pub fn init(selftest: bool) {
    let Some((dev, family)) = find_controller() else {
        p("[HDA] no Intel or AMD audio controller; leaving audio off\n");
        return;
    };
    let addr = dev.addr;
    pci::enable(addr, true);

    match family {
        Family::Intel => {
            // What Linux's `azx_init_pci` does for every Intel controller: route all
            // controller traffic through traffic class 0 (config 0x44 TCSEL[2:0]) and
            // turn off no-snoop (config 0x78 DEVC bit 11), so that device DMA is
            // coherent with the CPU caches. Firmware may leave either set.
            let tcsel = pci::read_u16_config(addr, 0x44);
            let devc = pci::read_u16_config(addr, 0x78);
            pci::write_u16_config(addr, 0x44, tcsel & !0x7);
            pci::write_u16_config(addr, 0x78, devc & !(1 << 11));
            p("[HDA] pci tcsel 0x");
            hx(u64::from(tcsel), 4);
            p("->0x");
            hx(u64::from(pci::read_u16_config(addr, 0x44)), 4);
            p(" devc 0x");
            hx(u64::from(devc), 4);
            p("->0x");
            hx(u64::from(pci::read_u16_config(addr, 0x78)), 4);
            p("\n");
        }
        Family::Amd => {
            // PCIe snoop on (`akuma_hda::controller::amd_snoop`). The driver
            // flushes every span either side reads anyway; this is the belt.
            let r = controller::AMD_SNOOP_REG;
            let w = pci::read_u16_config(addr, r);
            pci::write_u16_config(addr, r, (w & 0xff00) | u16::from(controller::amd_snoop(w as u8)));
            p("[HDA] pci amd snoop 0x");
            hx(u64::from(w & 0xff), 2);
            p("->0x");
            hx(u64::from(pci::read_u16_config(addr, r) & 0xff), 2);
            p("\n");
        }
    }

    // Power: a healthy controller is already D0. Cycling D3->D0 on one that is
    // wedges it (every BAR0 byte then reads 0xff), so only ever write D0 back
    // when PMCSR says it is something else.
    let cfg = pci::config_space(addr);
    for cap in akuma_pci::capabilities(&cfg, dev.header.capabilities_pointer) {
        if cap.id == akuma_pci::capability_id::POWER_MANAGEMENT {
            let pmcsr = pci::read_u16_config(addr, cap.offset + 4);
            if akuma_pci::pm::power_state(pmcsr) != akuma_pci::pm::D0 {
                pci::write_u16_config(addr, cap.offset + 4, pmcsr & !akuma_pci::pm::POWER_STATE_MASK);
                delay_us(10_000);
                p("[HDA] PCI power state was not D0; wrote D0\n");
            }
            break;
        }
    }

    let Some(bar) = dev.bars.into_iter().next().flatten() else {
        p("[HDA] BAR0 absent\n");
        return;
    };
    let (size, _) = pci::probe_bar_size(addr, 0);
    let Some(win) = pci::map_bar_window(bar, size.max(0x4000)) else {
        p("[HDA] BAR0 map failed\n");
        return;
    };
    let regs = Mmio { win };
    let Some(info) = akuma_hda::discover(&regs) else {
        p("[HDA] BAR0 reads 0xffff: not decoded\n");
        return;
    };
    p("[HDA] ");
    hx(u64::from(dev.header.vendor_id), 4);
    p(":");
    hx(u64::from(dev.header.device_id), 4);
    p(" version=");
    dec(u64::from(info.vmaj));
    p(".");
    dec(u64::from(info.vmin));
    p(" oss=");
    dec(u64::from(info.gcap.output_streams()));
    p(" iss=");
    dec(u64::from(info.gcap.input_streams()));
    p(" 64bit=");
    dec(u64::from(info.gcap.supports_64bit()));
    p("\n");
    if info.gcap.output_streams() == 0 {
        p("[HDA] no output streams\n");
        return;
    }

    // Reset, then wait for the codecs to announce themselves (they need
    // ~521 us after the link comes up, and STATESTS is only valid after that).
    if !akuma_hda::reset(&regs, 1 << 16, || delay_us(1)) {
        p("[HDA] CRST handshake failed\n");
        return;
    }
    regs.w32(reg::INTCTL, 0);
    // DMA position buffer (an independent view of stream position).
    let pb = phys(POSBUF.addr());
    regs.w32(reg::DPUBASE, (pb >> 32) as u32);
    regs.w32(reg::DPLBASE, (pb as u32) | 1);
    delay_us(1_000);
    let mut w = Wait::new(100_000);
    let mut states = regs.r16(reg::STATESTS) & 0x7FFF;
    while states == 0 && !w.expired() {
        states = regs.r16(reg::STATESTS) & 0x7FFF;
    }
    if states == 0 {
        p("[HDA] no codec answered the link wake-up\n");
        return;
    }
    regs.w16(reg::STATESTS, states);
    let cad = states.trailing_zeros() as u8;
    p("[HDA] codec address ");
    dec(u64::from(cad));
    p(" (statests 0x");
    hx(u64::from(states), 4);
    p(")\n");

    let mut h = Hda {
        regs,
        cad,
        use_ici: false,
        rirb_rp: 0,
        sd: reg::output_sd(info.gcap.input_streams(), 0),
        dacs: [0; 4],
        ndacs: 0,
        rate: 44_100,
        channels: 2,
        fmt: SampleFormat::S16,
        configured: false,
        running: false,
        pos_src: PosSrc::Lpib,
        sd_index: usize::from(info.gcap.input_streams()),
        pcm: 0,
        ring: PlayRing::new(RING_BYTES as u32),
        played_frames: 0,
        output_enabled: true,
        start_frames: (RING_BYTES / 8) as u32,
        oss_drain: None,
        t_run: 0,
        t_obs: 0,
        underruns: 0,
        graph: None,
        cap: None,
    };

    // Transport: the rings, else the immediate command registers.
    let ring_ok = h.rings_init();
    let vendor = if ring_ok { h.send(verb::get_param(0, verb::param::VENDOR_ID)) } else { None };
    let vendor = match vendor {
        Some(v) if v != 0 => Some(v),
        _ => {
            p("[HDA] CORB/RIRB silent; trying the immediate command interface\n");
            h.use_ici = true;
            h.send(verb::get_param(0, verb::param::VENDOR_ID)).filter(|v| *v != 0)
        }
    };
    let Some(vendor) = vendor else {
        p("[HDA] codec does not answer verbs on either path\n");
        return;
    };
    p("[HDA] codec vendor/device 0x");
    hx(u64::from(vendor), 8);
    p(if h.use_ici { " via ICI\n" } else { " via CORB/RIRB\n" });

    let Some(mut g) = codec::discover(&mut h) else {
        p("[HDA] no audio function group\n");
        return;
    };
    let subsystem = h.send(verb::get_subsystem(g.afg)).unwrap_or(0);
    p("[HDA] subsystem 0x");
    hx(u64::from(subsystem), 8);
    let n = quirks::apply(&mut g, vendor, subsystem);
    if n != 0 {
        p(" pin overrides ");
        dec(n as u64);
    }
    p("\n");
    print_graph(&g);

    // Route every connected output pin to a DAC, headphones first.
    let mut list = VerbList::new();
    codec::afg_verbs(&g, &mut list);
    let mut first_pin = 0u8;
    for want in [PinRole::Headphone, PinRole::LineOut, PinRole::Speaker] {
        for w in g.iter().filter(|w| w.output_role() == Some(want)) {
            let Some(path) = codec::find_path(&g, w.nid, &h.dacs[..h.ndacs]) else {
                p("[HDA] pin 0x");
                hx(u64::from(w.nid), 2);
                p(": no route to a DAC\n");
                continue;
            };
            let pct = if want == PinRole::Speaker { SPEAKER_DAC_PCT } else { DAC_PCT };
            codec::path_verbs(&g, &path, pct, &mut list);
            p("[HDA] route ");
            p(role_name(want));
            p(":");
            for &nid in &path.nid[..usize::from(path.len)] {
                p(" ");
                hx(u64::from(nid), 2);
            }
            p("\n");
            if first_pin == 0 {
                first_pin = w.nid;
            }
            let dac = path.converter();
            if !h.dacs[..h.ndacs].contains(&dac) && h.ndacs < h.dacs.len() {
                h.dacs[h.ndacs] = dac;
                h.ndacs += 1;
            }
        }
    }
    if h.ndacs == 0 {
        p("[HDA] no output route found\n");
        return;
    }
    // Capture: the best microphone (or line in) an ADC reaches, if the
    // controller has an input stream to carry it.
    if info.gcap.input_streams() == 0 {
        p("[HDA] no input streams; no capture\n");
    } else if let Some((role, path)) = codec::pick_input(&g) {
        codec::input_path_verbs(&g, &path, role, &mut list);
        p("[HDA] capture ");
        p(if role == InputRole::Mic { "mic" } else { "line-in" });
        p(":");
        for &nid in &path.0.nid[..usize::from(path.0.len)] {
            p(" ");
            hx(u64::from(nid), 2);
        }
        p("\n");
        h.cap = Some(Capture {
            sd: reg::input_sd(0),
            adc: path.adc(),
            running: false,
            last: 0,
            produced: 0,
            consumed: 0,
            overruns: 0,
        });
    } else {
        p("[HDA] no microphone or line-in an ADC reaches; no capture\n");
    }
    let failed = h.run(&list);
    if failed != 0 {
        p("[HDA] verbs without a response: ");
        dec(failed as u64);
        p("\n");
    }
    // Read back what the codec says it holds, using the same encoders.
    let dac0 = h.dacs[0];
    h.pcm = h.send(verb::get_param(dac0, verb::param::PCM)).unwrap_or(0);
    p("[HDA] dac pcm caps 0x");
    hx(u64::from(h.pcm), 8);
    p("\n");
    // All virtual channels convert to this one hardware clock and layout.
    h.rate = 48_000;
    h.fmt = SampleFormat::S16;
    h.channels = 2;
    if h.stream_setup() {
        print_verify(&mut h, first_pin, dac0);
    } else {
        p("[HDA] stream setup failed\n");
        return;
    }
    h.stream_stop();
    h.graph = Some(g);
    dump_state(&mut h, "after init");

    let capture = h.cap.is_some();
    *HDA.lock() = Some(h);
    if capture {
        akuma_virtio_sound::capture::backend::register(akuma_virtio_sound::capture::backend::Ops {
            negotiate: cap_negotiate,
            start: cap_start,
            read: cap_read,
            avail: cap_avail,
            stop: cap_stop,
        });
    }
    akuma_virtio_sound::hda_backend::register(akuma_virtio_sound::hda_backend::Ops {
        write: dsp_write,
        write_step: dsp_write_step,
        progress: dsp_progress,
        configure: dsp_configure,
        reset: dsp_reset,
        drain_step: dsp_drain_step,
        pause,
        params: dsp_params,
        stop: dsp_stop,
        set_rate: dsp_set_rate,
        set_format: dsp_set_format,
        set_channels: dsp_set_channels,
    });
    akuma_kernel_amd64::drivers::services::vfs::set_mixer_present(true);
    p("[HDA] ready (/dev/dsp)\n");

    if selftest {
        tone(1_000);
    }
}

/// Play `ms` of a 440 Hz triangle wave through the `/dev/dsp` write path.
fn tone(ms: u32) {
    p("[HDA] selftest tone\n");
    let mut buf = [0u8; 4096];
    let frames_total = 44_100 * ms / 1000;
    let mut done = 0u32;
    let mut phase = 0u32;
    while done < frames_total {
        let n = ((frames_total - done) as usize).min(buf.len() / 4);
        for f in 0..n {
            // Triangle, period 100 frames (441 Hz at 44.1 kHz), +-8000.
            let x = (phase % 100).cast_signed();
            let s = (if x < 50 { x * 320 - 8000 } else { (100 - x) * 320 - 8000 }) as i16;
            buf[f * 4..f * 4 + 2].copy_from_slice(&s.to_le_bytes());
            buf[f * 4 + 2..f * 4 + 4].copy_from_slice(&s.to_le_bytes());
            phase += 1;
        }
        dsp_write(&buf[..n * 4]);
        done += n as u32;
    }
    dsp_stop();
    p("[HDA] selftest tone done\n");
}

// ---------------------------------------------------------------------------
// /dev/dsp backend (registered into `akuma_virtio_sound::hda_backend`)
// ---------------------------------------------------------------------------

/// Blocks until all of `data` is queued, holding `HDA` only for each step
/// ([`pause`]); returns the bytes consumed.
fn dsp_write(data: &[u8]) -> usize {
    let mut done = 0;
    loop {
        let (n, full) = match HDA.lock().as_mut() {
            Some(h) => h.write(&data[done..]),
            None => return done,
        };
        done += n;
        if !full || done >= data.len() {
            return done;
        }
        pause();
    }
}

fn dsp_stop() {
    let underruns = drain(|h| core::mem::take(&mut h.underruns)).unwrap_or(0);
    if underruns != 0 {
        p("[HDA] playback underruns: ");
        dec(u64::from(underruns));
        p("\n");
    }
}

// The physical clock/layout never follows virtual-channel negotiations.
fn dsp_set_rate(rate: i32) -> bool { rate == 48000 }
fn dsp_set_format(fmt: i32) -> bool { fmt == stream::AFMT_S16_LE }
fn dsp_set_channels(ch: i32) -> bool { ch == 2 }

// Each callback takes HDA for one bounded step. No callback below yields.
fn dsp_write_step(data: &[u8]) -> Result<usize, akuma_virtio_sound::AudioError> {
    let mut g = HDA.lock();
    let h = g.as_mut().ok_or(akuma_virtio_sound::AudioError::IoError)?;
    let (n, full) = h.write(data);
    if n == 0 && !full && !data.is_empty() {
        Err(akuma_virtio_sound::AudioError::IoError)
    } else { Ok(n) }
}

fn dsp_progress() -> (u64, u32) {
    let mut g = HDA.lock();
    let Some(h) = g.as_mut() else { return (0, 0) };
    if h.running { h.observe(); }
    let free = if !h.configured || h.ring.underrun() {
        (RING_BYTES - GUARD as usize) / 4
    } else { h.ring.space(GUARD) / 4 };
    (h.played_frames, free as u32)
}

fn dsp_configure(fragment_frames: u32, enabled: bool, force: bool) {
    let mut g = HDA.lock();
    if let Some(h) = g.as_mut() {
        h.start_frames = fragment_frames;
        h.output_enabled = enabled;
        if enabled && !h.running && h.configured && h.ring.buffered() != 0
            && (force || h.should_run()) {
            h.stream_run();
        }
    }
}

fn dsp_reset() {
    if let Some(h) = HDA.lock().as_mut() {
        if h.running { h.observe(); }
        h.stream_stop();
        h.ring = PlayRing::new(RING_BYTES as u32);
        h.oss_drain = None;
        h.output_enabled = true;
    }
}

fn dsp_drain_step() -> bool {
    let mut g = HDA.lock();
    let Some(h) = g.as_mut() else { return true };
    h.output_enabled = true;
    let mut d = h.oss_drain.take().unwrap_or(Drain::Start);
    if h.drain_step(&mut d) { true } else { h.oss_drain = Some(d); false }
}

fn dsp_params() -> (i32, i32, i32) {
    HDA.lock().as_ref().map_or((48000, 16, 2), |h| {
        let fmt = match h.fmt {
            SampleFormat::U8 => stream::AFMT_U8,
            SampleFormat::S16 => stream::AFMT_S16_LE,
            SampleFormat::S24 => stream::AFMT_S24_LE,
            SampleFormat::S32 => stream::AFMT_S32_LE,
        };
        (h.rate.cast_signed(), fmt, i32::from(h.channels))
    })
}

// Capture backend (`akuma_virtio_sound::capture::backend`). The converter runs
// at one clock and layout, like playback; the OSS layer converts channels and
// format, and `SPEED` reads back 48000.
fn cap_negotiate(_rate: u32, _channels: u8) -> (u32, u8) {
    (48_000, 2)
}

fn cap_start(_rate: u32, _channels: u8) -> Option<(u32, u8)> {
    let mut g = HDA.lock();
    let h = g.as_mut()?;
    if h.cap.as_ref().is_some_and(|c| c.running) || h.cap_start() {
        Some((48_000, 2))
    } else {
        p("[HDA] capture did not start\n");
        None
    }
}

fn cap_read(out: &mut [u8]) -> usize {
    HDA.lock().as_mut().map_or(0, |h| h.cap_read(out))
}

fn cap_avail() -> usize {
    HDA.lock().as_mut().map_or(0, Hda::cap_avail)
}

fn cap_stop() {
    if let Some(h) = HDA.lock().as_mut() {
        h.cap_stop();
    }
}

/// Dedicated kernel task: never mixes in an interrupt or while holding HDA.
extern "C" fn mixer_daemon() -> ! {
    loop {
        let submitted = akuma_virtio_sound::oss::service().unwrap_or(false);
        // Refill in bounded turns, then park when at the target or idle. A late
        // scheduler tick is covered by the 85.3 ms queue; catch-up never holds
        // one lock across multiple quanta. No guard survives the wait.
        if !submitted && let Some(now) = now_us() {
            sched::block_until_deadline(now + 1000);
        } else { sched::yield_now(); }
    }
}

pub fn spawn() {
    if akuma_virtio_sound::hda_backend::up() && sched::spawn_daemon(mixer_daemon).is_none() {
        p("[HDA] no task slot for mixer refill\n");
    }
}
