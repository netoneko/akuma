//! A virtio microphone: a virtio-snd device (virtio 1.2 §5.14) on the
//! virtio-mmio v2 transport with one PCM **capture** stream, as a pure state
//! machine. The host owns the microphone; this crate owns the protocol.
//!
//! ```text
//! host (browser getUserMedia, a test tone, a file)
//!    │  feed(pcm bytes) / feed_f32(samples, channels)
//!    ▼
//! FIFO (16 KiB) ──pump──► rx buffers the driver posted on queue 3
//!                         ([xfer hdr][PCM ...][status]) ──► used ring, interrupt
//! ```
//!
//! The embedder supplies [`GuestMem`] (the guest's physical memory) and calls
//! three entry points:
//!
//! * [`MmioMic::read`] / [`MmioMic::write`] for every access to the 512-byte
//!   register window; a write that returns [`Write::Notify`] is a doorbell.
//! * [`MmioMic::notify`] for that doorbell.
//! * [`MmioMic::feed`] / [`MmioMic::feed_f32`] whenever the microphone has
//!   samples. Samples arriving while no stream runs are dropped, as a real
//!   microphone's would be.
//!
//! Each returns whether the interrupt line should be raised; [`MmioMic::irq_level`]
//! is its level. Nothing here allocates, blocks or knows what is around it, so
//! it builds for `wasm64-unknown-unknown` as well as for a hypervisor.
//!
//! Offered: `VIRTIO_F_VERSION_1` only, no jacks, no channel maps, one input
//! stream whose formats, rates and channel range are the host's
//! [`Caps`]. Control requests follow the stream state machine of §5.14.6.6.1
//! and answer `S_BAD_MSG` out of order. Playback (queue 2) has no stream and
//! every message is answered `S_BAD_MSG`; the event queue is left untouched
//! because the device never has an event to report.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

pub mod pcm;
pub mod queue;

use akuma_virtqueue::mmio as reg;
use akuma_virtqueue::snd::{self, code, PcmInfo};
use akuma_virtqueue::{features, status};

use queue::{Broken, Chain, Queue};

/// The guest's physical memory, as the device sees it.
pub trait GuestMem {
    /// Fill `dst` from guest-physical `gpa`. False if any of it is not RAM.
    fn read(&self, gpa: u64, dst: &mut [u8]) -> bool;
    /// Copy `src` to guest-physical `gpa`. False if any of it is not RAM.
    fn write(&self, gpa: u64, src: &[u8]) -> bool;
}

/// Vendor id reported ("AKUM").
pub const VENDOR_ID: u32 = 0x4D55_4B41;
/// Largest queue the driver may configure.
pub const QUEUE_MAX: u16 = 64;
/// Bytes of captured audio the device holds while no buffer is posted:
/// 85 ms of 48 kHz S16 stereo.
pub const FIFO_BYTES: usize = 16 * 1024;
/// The capture stream's id.
pub const STREAM: u32 = 0;

/// What the microphone can deliver; the driver chooses within it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps {
    /// `1 << snd::fmt::*`; at least one of the formats [`pcm`] converts to.
    pub formats: u64,
    /// `1 << rate code`.
    pub rates: u64,
    /// Fewest channels.
    pub channels_min: u8,
    /// Most channels.
    pub channels_max: u8,
}

impl Caps {
    /// A browser's microphone at `hz` (an `AudioContext` runs at the output
    /// device's rate, usually 48 000 or 44 100): S16, S32 or float, mono or
    /// stereo. `None` if the specification has no code for `hz`.
    #[must_use]
    pub fn browser(hz: u32) -> Option<Self> {
        let rate = snd::rate_code(hz)?;
        Some(Self {
            formats: 1 << snd::fmt::S16 | 1 << snd::fmt::S32 | 1 << snd::fmt::FLOAT,
            rates: 1 << rate,
            channels_min: 1,
            channels_max: 2,
        })
    }

    fn info(&self) -> PcmInfo {
        PcmInfo {
            hda_fn_nid: 0,
            features: 0,
            formats: self.formats,
            rates: self.rates,
            direction: snd::D_INPUT,
            channels_min: self.channels_min,
            channels_max: self.channels_max,
        }
    }
}

/// What a register write asks the embedder to do next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Write {
    /// Nothing more.
    Done,
    /// The driver rang the doorbell of this queue: call [`MmioMic::notify`].
    Notify(u16),
    /// Writing zero to Status reset the device.
    Reset,
}

/// The stream's state (§5.14.6.6.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// No parameters yet.
    Initial,
    /// `SET_PARAMS` accepted.
    Params,
    /// `PREPARE`d.
    Prepared,
    /// `START`ed: fed samples reach the driver.
    Running,
    /// `STOP`ped.
    Stopped,
    /// `RELEASE`d.
    Released,
}

/// Counters an embedder can show.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Bytes delivered to the driver.
    pub delivered: u64,
    /// Bytes dropped because the FIFO was full (the driver fell behind).
    pub overrun: u64,
    /// Bytes dropped because the stream was not running.
    pub idle: u64,
    /// Buffers completed.
    pub buffers: u64,
}

/// A posted capture buffer, and how much of it is filled.
#[derive(Clone, Copy, Debug, Default)]
struct Pending {
    chain: Chain,
    /// PCM capacity (the writable bytes before the status).
    room: u64,
    filled: u64,
}

/// The device.
#[derive(Clone, Debug)]
pub struct MmioMic {
    caps: Caps,
    status: u32,
    dev_features_sel: u32,
    drv_features_sel: u32,
    drv_features: u64,
    queue_sel: u32,
    queues: [Queue; snd::QUEUES],
    interrupt_status: u32,
    state: State,
    params: Option<snd::Params>,
    /// Posted rx buffers, oldest first: a ring of `pend_len` from `pend_head`.
    pend: [Pending; QUEUE_MAX as usize],
    pend_head: usize,
    pend_len: usize,
    fifo: [u8; FIFO_BYTES],
    fifo_head: usize,
    fifo_len: usize,
    stats: Stats,
}

impl MmioMic {
    /// A device offering `caps`, in its reset state.
    #[must_use]
    pub const fn new(caps: Caps) -> Self {
        Self {
            caps,
            status: 0,
            dev_features_sel: 0,
            drv_features_sel: 0,
            drv_features: 0,
            queue_sel: 0,
            queues: [Queue::EMPTY; snd::QUEUES],
            interrupt_status: 0,
            state: State::Initial,
            params: None,
            pend: [Pending { chain: Chain::EMPTY, room: 0, filled: 0 }; QUEUE_MAX as usize],
            pend_head: 0,
            pend_len: 0,
            fifo: [0; FIFO_BYTES],
            fifo_head: 0,
            fifo_len: 0,
            stats: Stats { delivered: 0, overrun: 0, idle: 0, buffers: 0 },
        }
    }

    fn reset(&mut self) {
        let (caps, stats) = (self.caps, self.stats);
        *self = Self::new(caps);
        self.stats = stats;
    }

    /// The stream's state.
    #[must_use]
    pub const fn state(&self) -> State {
        self.state
    }

    /// The parameters the driver set, once it has.
    #[must_use]
    pub const fn params(&self) -> Option<snd::Params> {
        self.params
    }

    /// Is the driver taking samples now?
    #[must_use]
    pub fn running(&self) -> bool {
        self.state == State::Running
    }

    /// Counters.
    #[must_use]
    pub const fn stats(&self) -> Stats {
        self.stats
    }

    /// The interrupt line's level.
    #[must_use]
    pub const fn irq_level(&self) -> bool {
        self.interrupt_status != 0
    }

    fn config_byte(off: usize) -> u8 {
        let word = match off / 4 {
            0 => 0u32, // jacks
            1 => 1,    // streams
            _ => 0,    // chmaps, and beyond
        };
        word.to_le_bytes()[off % 4]
    }

    fn sel(&self) -> Option<usize> {
        let q = self.queue_sel as usize;
        (q < snd::QUEUES).then_some(q)
    }

    /// A read of `size` bytes (1, 2, 4 or 8) at `off` into the register window.
    #[must_use]
    pub fn read(&self, off: u64, size: u8) -> u64 {
        let Ok(off) = usize::try_from(off) else { return 0 };
        if off >= reg::CONFIG {
            let base = off - reg::CONFIG;
            return (0..usize::from(size.min(8)))
                .fold(0u64, |v, k| v | u64::from(Self::config_byte(base + k)) << (8 * k));
        }
        if size != 4 || off & 3 != 0 {
            return 0;
        }
        let q = self.sel().map(|i| self.queues[i]);
        u64::from(match off {
            reg::MAGIC_VALUE => reg::MAGIC,
            reg::VERSION => reg::VERSION_MODERN,
            reg::DEVICE_ID => reg::device_id::SOUND,
            reg::VENDOR_ID => VENDOR_ID,
            reg::DEVICE_FEATURES => match self.dev_features_sel {
                1 => (features::VERSION_1 >> 32) as u32,
                _ => 0,
            },
            reg::QUEUE_NUM_MAX => q.map_or(0, |_| u32::from(QUEUE_MAX)),
            reg::QUEUE_READY => u32::from(q.is_some_and(|q| q.ready)),
            reg::INTERRUPT_STATUS => self.interrupt_status,
            reg::STATUS => self.status,
            _ => 0,
        })
    }

    /// A write of `size` bytes of `val` at `off`.
    pub fn write(&mut self, off: u64, size: u8, val: u64) -> Write {
        let Ok(off) = usize::try_from(off) else { return Write::Done };
        if off >= reg::CONFIG || size != 4 || off & 3 != 0 {
            return Write::Done;
        }
        #[allow(clippy::cast_possible_truncation)] // a 32-bit register
        let v = val as u32;
        let lo = |old: u64| (old & !0xFFFF_FFFF) | u64::from(v);
        let hi = |old: u64| (old & 0xFFFF_FFFF) | (u64::from(v) << 32);
        let sel = self.sel();
        match off {
            reg::DEVICE_FEATURES_SEL => self.dev_features_sel = v,
            reg::DRIVER_FEATURES_SEL => self.drv_features_sel = v,
            reg::DRIVER_FEATURES => match self.drv_features_sel {
                0 => self.drv_features = lo(self.drv_features),
                1 => self.drv_features = hi(self.drv_features),
                _ => {}
            },
            reg::QUEUE_SEL => self.queue_sel = v,
            reg::QUEUE_NOTIFY => return Write::Notify(u16::try_from(v).unwrap_or(u16::MAX)),
            reg::INTERRUPT_ACK => self.interrupt_status &= !v,
            reg::STATUS => {
                if v == 0 {
                    self.reset();
                    return Write::Reset;
                }
                self.status = v;
                // FEATURES_OK only with VERSION_1 and nothing that was not offered.
                if v & status::FEATURES_OK != 0 && self.drv_features != features::VERSION_1 {
                    self.status &= !status::FEATURES_OK;
                }
            }
            _ => {
                if let Some(i) = sel {
                    self.queue_write(i, off, v, lo, hi);
                }
            }
        }
        Write::Done
    }

    fn queue_write(&mut self, i: usize, off: usize, v: u32, lo: impl Fn(u64) -> u64, hi: impl Fn(u64) -> u64) {
        let q = &mut self.queues[i];
        match off {
            reg::QUEUE_NUM => {
                let ok = v <= u32::from(QUEUE_MAX) && v.is_power_of_two();
                q.num = if ok { u16::try_from(v).unwrap_or(0) } else { 0 };
            }
            reg::QUEUE_READY => {
                q.ready = v & 1 != 0 && q.num != 0;
                if q.ready {
                    q.restart();
                }
            }
            reg::QUEUE_DESC_LOW => q.desc = lo(q.desc),
            reg::QUEUE_DESC_HIGH => q.desc = hi(q.desc),
            reg::QUEUE_DRIVER_LOW => q.avail = lo(q.avail),
            reg::QUEUE_DRIVER_HIGH => q.avail = hi(q.avail),
            reg::QUEUE_DEVICE_LOW => q.used = lo(q.used),
            reg::QUEUE_DEVICE_HIGH => q.used = hi(q.used),
            _ => {}
        }
    }

    fn operational(&self) -> bool {
        self.status & status::DRIVER_OK != 0 && self.status & status::DEVICE_NEEDS_RESET == 0
    }

    /// Serve the doorbell of queue `q`. Returns whether to raise the interrupt.
    pub fn notify(&mut self, mem: &dyn GuestMem, q: u16) -> bool {
        if !self.operational() {
            return false;
        }
        let r = match q {
            snd::Q_CONTROL => self.control(mem),
            snd::Q_TX => self.refuse_tx(mem),
            snd::Q_RX => self.take_rx(mem).and_then(|irq| Ok(self.pump(mem)? | irq)),
            _ => Ok(false),
        };
        self.settle(r)
    }

    fn settle(&mut self, r: Result<bool, Broken>) -> bool {
        let Ok(irq) = r else {
            self.status |= status::DEVICE_NEEDS_RESET;
            // Configuration-change interrupt: the driver should reset us.
            self.interrupt_status |= 2;
            return true;
        };
        if irq {
            self.interrupt_status |= 1;
        }
        irq
    }

    /// Hand the microphone's bytes, in the format the driver set, to the
    /// device. Returns whether to raise the interrupt.
    pub fn feed(&mut self, mem: &dyn GuestMem, pcm: &[u8]) -> bool {
        if !self.operational() || !self.running() {
            self.stats.idle += pcm.len() as u64;
            return false;
        }
        self.push_fifo(pcm);
        let r = self.pump(mem);
        self.settle(r)
    }

    /// [`Self::feed`] from float samples in `[-1, 1]`, interleaved over
    /// `channels` (1 or 2): converted to the stream's format and channel count.
    pub fn feed_f32(&mut self, mem: &dyn GuestMem, samples: &[f32], channels: u8) -> bool {
        let Some(p) = self.params.filter(|_| self.running()) else {
            self.stats.idle += samples.len() as u64 * 4;
            return false;
        };
        let mut irq = false;
        let mut out = [0u8; 1024];
        let step = usize::from(channels.max(1));
        for frames in samples.chunks(64 * step) {
            let n = pcm::convert_f32(frames, channels, &p, &mut out);
            irq |= self.feed(mem, &out[..n]);
        }
        irq
    }

    fn push_fifo(&mut self, mut pcm: &[u8]) {
        // A burst larger than the FIFO keeps only its newest bytes.
        if pcm.len() > FIFO_BYTES {
            let drop = pcm.len() - FIFO_BYTES;
            self.stats.overrun += drop as u64;
            pcm = &pcm[drop..];
        }
        let free = FIFO_BYTES - self.fifo_len;
        if pcm.len() > free {
            let drop = pcm.len() - free;
            self.stats.overrun += drop as u64;
            self.fifo_head = (self.fifo_head + drop) % FIFO_BYTES;
            self.fifo_len -= drop;
        }
        for &b in pcm {
            self.fifo[(self.fifo_head + self.fifo_len) % FIFO_BYTES] = b;
            self.fifo_len += 1;
        }
    }

    /// Move FIFO bytes into posted buffers, completing each one that fills.
    fn pump(&mut self, mem: &dyn GuestMem) -> Result<bool, Broken> {
        let mut irq = false;
        while self.running() && self.fifo_len > 0 && self.pend_len > 0 {
            let slot = self.pend_head;
            let p = self.pend[slot];
            let want = usize::try_from(p.room - p.filled).unwrap_or(usize::MAX);
            // The FIFO's bytes up to its wrap point, then the rest next turn.
            let contiguous = (FIFO_BYTES - self.fifo_head).min(self.fifo_len);
            let n = want.min(contiguous);
            let src = &self.fifo[self.fifo_head..self.fifo_head + n];
            if !p.chain.write_at(mem, p.filled, src) {
                return Err(Broken);
            }
            self.fifo_head = (self.fifo_head + n) % FIFO_BYTES;
            self.fifo_len -= n;
            self.stats.delivered += n as u64;
            self.pend[slot].filled += n as u64;
            if self.pend[slot].filled == p.room {
                irq |= self.finish_front(mem, code::S_OK)?;
            }
        }
        Ok(irq)
    }

    /// Complete the oldest posted buffer with what it holds.
    fn finish_front(&mut self, mem: &dyn GuestMem, st: u32) -> Result<bool, Broken> {
        let p = self.pend[self.pend_head];
        self.pend_head = (self.pend_head + 1) % self.pend.len();
        self.pend_len -= 1;
        self.stats.buffers += 1;
        let pcm = if st == code::S_OK { p.filled } else { 0 };
        let len = finish(mem, &p.chain, p.room, pcm, st)?;
        self.queues[usize::from(snd::Q_RX)].complete(mem, p.chain.head, len)
    }

    /// Take every buffer the driver posted on the capture queue.
    fn take_rx(&mut self, mem: &dyn GuestMem) -> Result<bool, Broken> {
        let mut irq = false;
        let qi = usize::from(snd::Q_RX);
        while let Some(chain) = self.queues[qi].take(mem)? {
            let (_, w) = chain.lens();
            let mut hdr = [0u8; snd::XFER_LEN];
            let ok_hdr = chain.read(mem, &mut hdr) == Some(snd::XFER_LEN) && u32::from_le_bytes(hdr) == STREAM;
            let room = w.saturating_sub(snd::PCM_STATUS_LEN as u64);
            let usable = ok_hdr && w >= snd::PCM_STATUS_LEN as u64 && self.params.is_some() && room > 0;
            if !usable || self.pend_len == self.pend.len() {
                let len = finish(mem, &chain, room, 0, code::S_BAD_MSG)?;
                irq |= self.queues[qi].complete(mem, chain.head, len)?;
                continue;
            }
            let at = (self.pend_head + self.pend_len) % self.pend.len();
            self.pend[at] = Pending { chain, room, filled: 0 };
            self.pend_len += 1;
        }
        Ok(irq)
    }

    /// Playback has no stream here: every message is a bad message.
    fn refuse_tx(&mut self, mem: &dyn GuestMem) -> Result<bool, Broken> {
        let mut irq = false;
        let qi = usize::from(snd::Q_TX);
        while let Some(chain) = self.queues[qi].take(mem)? {
            let (_, w) = chain.lens();
            let len = finish(mem, &chain, w.saturating_sub(snd::PCM_STATUS_LEN as u64), 0, code::S_BAD_MSG)?;
            irq |= self.queues[qi].complete(mem, chain.head, len)?;
        }
        Ok(irq)
    }

    /// Serve every control request.
    fn control(&mut self, mem: &dyn GuestMem) -> Result<bool, Broken> {
        let mut irq = false;
        let qi = usize::from(snd::Q_CONTROL);
        while let Some(chain) = self.queues[qi].take(mem)? {
            let mut req = [0u8; 64];
            let n = chain.read(mem, &mut req).ok_or(Broken)?;
            let mut resp = [0u8; 4 + snd::PCM_INFO_LEN];
            let (len, released) = self.request(mem, &req[..n], &mut resp)?;
            irq |= released;
            let (_, w) = chain.lens();
            let len = len.min(usize::try_from(w).unwrap_or(usize::MAX));
            if !chain.write_at(mem, 0, &resp[..len]) {
                return Err(Broken);
            }
            irq |= self.queues[qi].complete(mem, chain.head, u32::try_from(len).unwrap_or(0))?;
        }
        Ok(irq)
    }

    /// Answer one control request into `resp`. Returns the response length,
    /// and whether completing capture buffers (on `RELEASE`) wants an interrupt.
    fn request(&mut self, mem: &dyn GuestMem, req: &[u8], resp: &mut [u8; 4 + snd::PCM_INFO_LEN]) -> Result<(usize, bool), Broken> {
        let mut irq = false;
        let len = self.answer(mem, req, resp, &mut irq)?;
        Ok((len, irq))
    }

    fn answer(&mut self, mem: &dyn GuestMem, req: &[u8], resp: &mut [u8; 4 + snd::PCM_INFO_LEN], irq: &mut bool) -> Result<usize, Broken> {
        let answer = |resp: &mut [u8; 4 + snd::PCM_INFO_LEN], st: u32| {
            resp[..4].copy_from_slice(&st.to_le_bytes());
            4
        };
        let Some(c) = snd::code_of(req) else { return Ok(answer(resp, code::S_BAD_MSG)) };
        Ok(match c {
            code::PCM_INFO => match snd::QueryInfo::parse(req) {
                Some(q) if q.start == STREAM && q.count == 1 && q.size as usize >= snd::PCM_INFO_LEN => {
                    resp[4..].copy_from_slice(&self.caps.info().to_bytes());
                    answer(resp, code::S_OK);
                    4 + snd::PCM_INFO_LEN
                }
                Some(q) if q.count == 0 => answer(resp, code::S_OK),
                _ => answer(resp, code::S_BAD_MSG),
            },
            code::JACK_INFO | code::CHMAP_INFO => match snd::QueryInfo::parse(req) {
                Some(q) if q.count == 0 => answer(resp, code::S_OK),
                _ => answer(resp, code::S_BAD_MSG),
            },
            code::PCM_SET_PARAMS => {
                let st = match snd::Params::parse(req) {
                    Some(p) if self.may(c) && self.acceptable(&p) => {
                        self.params = Some(p);
                        self.state = State::Params;
                        code::S_OK
                    }
                    Some(p) if p.stream == STREAM && self.may(c) => code::S_NOT_SUPP,
                    _ => code::S_BAD_MSG,
                };
                answer(resp, st)
            }
            code::PCM_PREPARE | code::PCM_START | code::PCM_STOP | code::PCM_RELEASE => {
                let st = if snd::pcm_hdr_stream(req) == Some(STREAM) && self.may(c) {
                    *irq |= self.transition(mem, c)?;
                    code::S_OK
                } else {
                    code::S_BAD_MSG
                };
                answer(resp, st)
            }
            _ => answer(resp, code::S_NOT_SUPP),
        })
    }

    /// Is request `c` valid in the current state (§5.14.6.6.1)?
    fn may(&self, c: u32) -> bool {
        use State::{Initial, Params, Prepared, Released, Running, Stopped};
        match c {
            code::PCM_SET_PARAMS => matches!(self.state, Initial | Params | Prepared | Released),
            code::PCM_PREPARE => matches!(self.state, Params | Prepared | Released),
            code::PCM_START => matches!(self.state, Prepared | Stopped),
            code::PCM_STOP => self.state == Running,
            code::PCM_RELEASE => matches!(self.state, Prepared | Stopped),
            _ => false,
        }
    }

    fn acceptable(&self, p: &snd::Params) -> bool {
        let info = self.caps.info();
        p.stream == STREAM
            && p.features == 0
            && info.has_format(p.format)
            && pcm::converts_to(p.format)
            && info.has_rate(p.rate)
            && (info.channels_min..=info.channels_max).contains(&p.channels)
            && p.period_bytes > 0
            && p.buffer_bytes >= p.period_bytes
    }

    fn transition(&mut self, mem: &dyn GuestMem, c: u32) -> Result<bool, Broken> {
        let mut irq = false;
        self.state = match c {
            code::PCM_PREPARE => State::Prepared,
            code::PCM_START => State::Running,
            code::PCM_STOP => State::Stopped,
            _ => {
                // RELEASE: the device completes every pending message with what
                // it holds, and what was captured but not delivered goes with
                // the stream.
                while self.pend_len > 0 {
                    irq |= self.finish_front(mem, code::S_OK)?;
                }
                self.fifo_len = 0;
                State::Released
            }
        };
        Ok(irq)
    }
}

/// Write the status after `pcm` bytes of PCM in a chain whose PCM room is
/// `room`; returns the used length (the PCM written plus the status).
fn finish(mem: &dyn GuestMem, chain: &Chain, room: u64, pcm: u64, st: u32) -> Result<u32, Broken> {
    let (_, w) = chain.lens();
    if w < snd::PCM_STATUS_LEN as u64 {
        return Ok(0);
    }
    if !chain.write_at(mem, room, &snd::pcm_status(st, 0)) {
        return Err(Broken);
    }
    u32::try_from(pcm + snd::PCM_STATUS_LEN as u64).map_err(|_| Broken)
}

#[cfg(test)]
mod tests;
