//! VirtIO sound (virtio-snd, device id 25): one playback and one capture stream.
//!
//! Driven in-tree since 2026-12-24 (it was `virtio-drivers`' `VirtIOSound`, which
//! has no capture path), on the same pieces as `block` and `net`: the split
//! queue is `akuma-virtqueue`'s, the messages are `akuma_virtqueue::snd`, and
//! every ring and buffer the device touches is a `DmaArray` static.
//!
//! * **Control** requests are one at a time, busy-polled to completion.
//! * **Playback** sends one period at a time and waits for the device to hand
//!   it back, which paces the writer at the stream's rate, as before.
//! * **Capture** keeps [`RX_BUFS`] periods posted while the stream runs. A
//!   completed period is read out by [`Sound::capture_read`] and posted again
//!   once drained, so the posted buffers are the capture ring and nothing is
//!   copied twice. A reader that falls more than `RX_BUFS` periods behind is an
//!   overrun: the device drops what it cannot place, as hardware does.
//!
//! Interrupts are not used; everything is polled from the caller.

use akuma_dma::DmaArray;
use akuma_dma::align::A64;
use akuma_virtqueue::snd::{self, Choice, PcmInfo, Want, code};
use akuma_virtqueue::{Buf, Layout};
use spinning_top::Spinlock;

use crate::mmio::Transport;
use crate::probe;
use crate::ring::{Queue, Ring, phys_of};

/// Bytes per playback period (the `wavplay` read size the kernel documents).
pub const TX_PERIOD: usize = 8 * 1024;
/// Bytes per capture period: 10.7 ms of 48 kHz S16 stereo.
pub const RX_PERIOD: usize = 2048;
/// Capture periods kept posted: 85 ms of 48 kHz S16 stereo.
pub const RX_BUFS: usize = 8;

const CTRL_Q: usize = 8;
const EVT_Q: usize = 8;
const TX_Q: usize = 8;
/// Each capture buffer is three descriptors (header, PCM, status).
const RX_Q: usize = 32;
const _: () = assert!(3 * RX_BUFS <= RX_Q, "the capture queue cannot hold every posted buffer");
const fn words(q: usize) -> usize {
    Layout::new(q).words()
}

static CTRL_RING: Ring<{ words(CTRL_Q) }> = Ring::new();
static EVT_RING: Ring<{ words(EVT_Q) }> = Ring::new();
static TX_RING: Ring<{ words(TX_Q) }> = Ring::new();
static RX_RING: Ring<{ words(RX_Q) }> = Ring::new();
/// Control request (0..64) and response (64..128).
static CTRL: DmaArray<u8, 128, A64> = DmaArray::new();
/// Playback header (0..4) and status (8..16).
static TX_META: DmaArray<u8, 16, A64> = DmaArray::new();
static TX_DATA: DmaArray<u8, TX_PERIOD, A64> = DmaArray::new();
/// Per capture buffer: header at `16 * i`, status at `16 * i + 8`.
static RX_META: DmaArray<u8, { 16 * RX_BUFS }, A64> = DmaArray::new();
static RX_DATA: DmaArray<u8, { RX_PERIOD * RX_BUFS }, A64> = DmaArray::new();

const RESP: usize = 64;

/// Sound device error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoundError {
    /// No such device, or it did not come up.
    NotFound,
    /// The device has no stream in that direction.
    NoStream,
    /// The device refused a request (its status code).
    Refused(u32),
    /// The queue protocol failed.
    Queue,
}

impl core::fmt::Display for SoundError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NotFound => f.write_str("sound device not found"),
            Self::NoStream => f.write_str("no stream in that direction"),
            Self::Refused(st) => write!(f, "sound device refused the request ({st:#x})"),
            Self::Queue => f.write_str("sound queue failure"),
        }
    }
}

/// A playback format request in the kernel's terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Out {
    /// A `snd::fmt` code.
    pub format: u8,
    /// Channels.
    pub channels: u8,
    /// Rate in Hz.
    pub rate: u32,
}

/// The capture stream, while it runs.
#[derive(Clone, Copy)]
struct Capture {
    choice: Choice,
    /// Head token of each posted buffer, `None` while it is with the reader.
    token: [Option<u16>; RX_BUFS],
    /// The completed buffer being read: index, PCM length, bytes already read.
    reading: Option<(usize, usize, usize)>,
}

/// The device.
pub struct Sound {
    t: Transport,
    ctrl: Queue<CTRL_Q, { words(CTRL_Q) }>,
    tx: Queue<TX_Q, { words(TX_Q) }>,
    rx: Queue<RX_Q, { words(RX_Q) }>,
    out: Option<(u32, PcmInfo)>,
    inp: Option<(u32, PcmInfo)>,
    /// Playback parameters, applied on the next [`Self::play`].
    out_want: Out,
    out_prepared: bool,
    capture: Option<Capture>,
}

fn meta(i: usize) -> usize {
    16 * i
}

impl Sound {
    fn new(mut t: Transport) -> Result<Self, SoundError> {
        let (Some(ctrl_ring), Some(evt_ring), Some(tx_ring), Some(rx_ring)) =
            (CTRL_RING.claim(), EVT_RING.claim(), TX_RING.claim(), RX_RING.claim())
        else {
            return Err(SoundError::NotFound);
        };
        t.begin(0).map_err(|_| SoundError::NotFound)?;
        let ctrl = Queue::setup(&mut t, snd::Q_CONTROL, ctrl_ring).map_err(|_| SoundError::NotFound)?;
        // The event queue is configured (a device may require every queue) but
        // never given buffers: nothing here reacts to an event.
        let _evt: Queue<EVT_Q, { words(EVT_Q) }> =
            Queue::setup(&mut t, snd::Q_EVENT, evt_ring).map_err(|_| SoundError::NotFound)?;
        let tx = Queue::setup(&mut t, snd::Q_TX, tx_ring).map_err(|_| SoundError::NotFound)?;
        let rx = Queue::setup(&mut t, snd::Q_RX, rx_ring).map_err(|_| SoundError::NotFound)?;
        t.driver_ok();
        let mut s = Self {
            t,
            ctrl,
            tx,
            rx,
            out: None,
            inp: None,
            out_want: Out { format: snd::fmt::S16, channels: 2, rate: 44100 },
            out_prepared: false,
            capture: None,
        };
        let streams = s.t.config_u32(snd::CFG_STREAMS);
        for id in 0..streams.min(8) {
            let Ok(info) = s.info(id) else { continue };
            let slot = if info.direction == snd::D_INPUT { &mut s.inp } else { &mut s.out };
            if slot.is_none() {
                *slot = Some((id, info));
            }
        }
        Ok(s)
    }

    /// One control request of `req`, waited for. Returns the response length.
    fn request(&mut self, req: &[u8], resp_len: usize) -> Result<usize, SoundError> {
        for (i, &b) in req.iter().enumerate() {
            CTRL.set(i, b);
        }
        for i in 0..4 {
            CTRL.set(RESP + i, 0xff);
        }
        #[allow(clippy::cast_possible_truncation)] // both are under 64
        let bufs = [
            Buf { addr: phys_of(CTRL.addr() as *const u8), len: req.len() as u32, device_writes: false },
            Buf { addr: phys_of(CTRL.addr_of(RESP) as *const u8), len: resp_len as u32, device_writes: true },
        ];
        let head = self.ctrl.submit(&self.t, &bufs).map_err(|_| SoundError::Queue)?;
        let len = wait(&mut self.ctrl, head)?;
        let st = u32::from_le_bytes([CTRL.get(RESP), CTRL.get(RESP + 1), CTRL.get(RESP + 2), CTRL.get(RESP + 3)]);
        if st == code::S_OK { Ok(len as usize) } else { Err(SoundError::Refused(st)) }
    }

    fn info(&mut self, id: u32) -> Result<PcmInfo, SoundError> {
        #[allow(clippy::cast_possible_truncation)]
        let q = snd::query_info(code::PCM_INFO, id, 1, snd::PCM_INFO_LEN as u32);
        self.request(&q, 4 + snd::PCM_INFO_LEN)?;
        let mut b = [0u8; snd::PCM_INFO_LEN];
        for (i, v) in b.iter_mut().enumerate() {
            *v = CTRL.get(RESP + 4 + i);
        }
        PcmInfo::parse(&b).ok_or(SoundError::Queue)
    }

    fn stream_cmd(&mut self, c: u32, id: u32) -> Result<(), SoundError> {
        self.request(&snd::pcm_hdr(c, id), 4).map(|_| ())
    }

    fn set_params(&mut self, id: u32, c: Choice, period: usize, periods: usize) -> Result<(), SoundError> {
        #[allow(clippy::cast_possible_truncation)] // both are small constants
        let p = snd::Params {
            stream: id,
            buffer_bytes: (period * periods) as u32,
            period_bytes: period as u32,
            features: 0,
            channels: c.channels,
            format: c.format,
            rate: c.rate,
        };
        self.request(&p.to_bytes(), 4).map(|_| ())
    }

    /// The capture stream's id and what it offers.
    #[must_use]
    pub fn input(&self) -> Option<(u32, PcmInfo)> {
        self.inp
    }

    /// The playback stream's id and what it offers.
    #[must_use]
    pub fn output(&self) -> Option<(u32, PcmInfo)> {
        self.out
    }

    // ------------------------------------------------------------------ playback

    /// The playback parameters the next [`Self::play`] uses.
    #[must_use]
    pub const fn output_params(&self) -> Out {
        self.out_want
    }

    /// Record playback parameters for the next [`Self::play`]; `false` if the
    /// stream cannot take them.
    pub fn set_output(&mut self, o: Out) -> bool {
        let Some((_, info)) = self.out else { return false };
        let ok = snd::rate_code(o.rate).is_some_and(|r| info.has_rate(r))
            && info.has_format(o.format)
            && (info.channels_min..=info.channels_max).contains(&o.channels);
        if ok {
            self.out_want = o;
            self.out_prepared = false;
        }
        ok
    }

    fn prepare_output(&mut self) -> Result<u32, SoundError> {
        let (id, _) = self.out.ok_or(SoundError::NoStream)?;
        if self.out_prepared {
            return Ok(id);
        }
        // A stream that was running must be stopped and released first.
        let _ = self.stream_cmd(code::PCM_STOP, id);
        let _ = self.stream_cmd(code::PCM_RELEASE, id);
        let o = self.out_want;
        let rate = snd::rate_code(o.rate).ok_or(SoundError::Refused(code::S_NOT_SUPP))?;
        self.set_params(id, Choice { format: o.format, rate, channels: o.channels }, TX_PERIOD, 4)?;
        self.stream_cmd(code::PCM_PREPARE, id)?;
        self.stream_cmd(code::PCM_START, id)?;
        self.out_prepared = true;
        Ok(id)
    }

    /// Play `frames`, one period at a time, each waited for.
    pub fn play(&mut self, frames: &[u8]) -> Result<usize, SoundError> {
        let id = self.prepare_output()?;
        for chunk in frames.chunks(TX_PERIOD) {
            for (i, &b) in snd::xfer(id).iter().enumerate() {
                TX_META.set(i, b);
            }
            for (i, &b) in chunk.iter().enumerate() {
                TX_DATA.set(i, b);
            }
            #[allow(clippy::cast_possible_truncation)] // chunk <= TX_PERIOD
            let bufs = [
                Buf { addr: phys_of(TX_META.addr() as *const u8), len: 4, device_writes: false },
                Buf { addr: phys_of(TX_DATA.addr() as *const u8), len: chunk.len() as u32, device_writes: false },
                Buf { addr: phys_of(TX_META.addr_of(8) as *const u8), len: 8, device_writes: true },
            ];
            let head = self.tx.submit(&self.t, &bufs).map_err(|_| SoundError::Queue)?;
            wait(&mut self.tx, head)?;
        }
        Ok(frames.len())
    }

    /// Stop and release playback, so the next [`Self::play`] starts clean.
    pub fn stop_output(&mut self) {
        if let (true, Some((id, _))) = (self.out_prepared, self.out) {
            let _ = self.stream_cmd(code::PCM_STOP, id);
            let _ = self.stream_cmd(code::PCM_RELEASE, id);
            self.out_prepared = false;
        }
    }

    // ------------------------------------------------------------------- capture

    /// Start capturing near `want`, S16. Returns what the device runs at.
    pub fn capture_start(&mut self, want: Want) -> Result<Choice, SoundError> {
        if let Some(c) = self.capture {
            return Ok(c.choice);
        }
        let (id, info) = self.inp.ok_or(SoundError::NoStream)?;
        let choice = snd::choose(&info, want).ok_or(SoundError::Refused(code::S_NOT_SUPP))?;
        // Whole frames per period, so a period never splits a frame.
        let frame = 2 * usize::from(choice.channels);
        let period = RX_PERIOD - RX_PERIOD % frame;
        self.set_params(id, choice, period, RX_BUFS)?;
        self.stream_cmd(code::PCM_PREPARE, id)?;
        let mut c = Capture { choice, token: [None; RX_BUFS], reading: None };
        let mut posted = Ok(());
        for (i, slot) in c.token.iter_mut().enumerate() {
            match self.post_rx(id, i, period) {
                Ok(t) => *slot = Some(t),
                Err(e) => {
                    posted = Err(e);
                    break;
                }
            }
        }
        if let Err(e) = posted.and_then(|()| self.stream_cmd(code::PCM_START, id)) {
            // Take back what was posted, so a later start finds the queue empty.
            self.capture = Some(c);
            self.capture_stop();
            return Err(e);
        }
        crate::safe_print!(96, "[SND] capture started: {} Hz {} ch period {}\n", choice.hz(), choice.channels, period);
        self.capture = Some(c);
        Ok(choice)
    }

    fn post_rx(&mut self, id: u32, i: usize, period: usize) -> Result<u16, SoundError> {
        for (k, &b) in snd::xfer(id).iter().enumerate() {
            RX_META.set(meta(i) + k, b);
        }
        #[allow(clippy::cast_possible_truncation)] // period <= RX_PERIOD
        let bufs = [
            Buf { addr: phys_of(RX_META.addr_of(meta(i)) as *const u8), len: 4, device_writes: false },
            Buf { addr: phys_of(RX_DATA.addr_of(i * RX_PERIOD) as *const u8), len: period as u32, device_writes: true },
            Buf { addr: phys_of(RX_META.addr_of(meta(i) + 8) as *const u8), len: 8, device_writes: true },
        ];
        self.rx.submit(&self.t, &bufs).map_err(|_| SoundError::Queue)
    }

    /// The running capture's parameters.
    #[must_use]
    pub fn capture_params(&self) -> Option<Choice> {
        self.capture.map(|c| c.choice)
    }

    /// Copy captured S16 frames into `out`, without waiting. Returns the bytes
    /// copied (0: nothing captured yet).
    pub fn capture_read(&mut self, out: &mut [u8]) -> usize {
        let Some((id, _)) = self.inp else { return 0 };
        let Some(mut c) = self.capture else { return 0 };
        let frame = 2 * usize::from(c.choice.channels);
        let period = RX_PERIOD - RX_PERIOD % frame;
        let mut at = 0;
        while at < out.len() {
            if c.reading.is_none() {
                c.reading = self.next_completed(&mut c);
            }
            let Some((i, len, done)) = c.reading else { break };
            let n = (len - done).min(out.len() - at);
            for k in 0..n {
                out[at + k] = RX_DATA.get(i * RX_PERIOD + done + k);
            }
            at += n;
            if done + n < len {
                c.reading = Some((i, len, done + n));
                break;
            }
            c.reading = None;
            if let Ok(t) = self.post_rx(id, i, period) {
                c.token[i] = Some(t);
            }
        }
        self.capture = Some(c);
        at
    }

    /// Captured bytes waiting: the rest of the period being read, plus a
    /// period if the device has completed another (an under-estimate when it
    /// has completed several, which is what a readiness check needs).
    #[must_use]
    pub fn capture_avail(&self) -> usize {
        let Some(c) = self.capture else { return 0 };
        let rest = c.reading.map_or(0, |(_, len, done)| len - done);
        let frame = 2 * usize::from(c.choice.channels);
        rest + if self.rx.sq.has_used(self.rx.mem) { RX_PERIOD - RX_PERIOD % frame } else { 0 }
    }

    /// Take the next completed capture buffer: (index, PCM bytes, 0). An empty
    /// or failed period is posted straight back; at most one pass over the
    /// buffers, so a device returning nothing cannot hold the caller here.
    fn next_completed(&mut self, c: &mut Capture) -> Option<(usize, usize, usize)> {
        for _ in 0..RX_BUFS {
            let (head, len) = self.rx.sq.pop_used(self.rx.mem)?.ok()?;
            let Some(i) = c.token.iter().position(|t| *t == Some(head)) else { continue };
            c.token[i] = None;
            let st = u32::from_le_bytes(core::array::from_fn(|k| RX_META.get(meta(i) + 8 + k)));
            let pcm = (len as usize).saturating_sub(snd::PCM_STATUS_LEN).min(RX_PERIOD);
            if st == code::S_OK && pcm > 0 {
                return Some((i, pcm, 0));
            }
            // An empty or failed period: give the buffer straight back.
            let frame = 2 * usize::from(c.choice.channels);
            if let Some((id, _)) = self.inp
                && let Ok(tok) = self.post_rx(id, i, RX_PERIOD - RX_PERIOD % frame)
            {
                c.token[i] = Some(tok);
            }
        }
        None
    }

    /// Stop capturing and take every buffer back from the device.
    pub fn capture_stop(&mut self) {
        let (Some((id, _)), Some(mut c)) = (self.inp, self.capture.take()) else { return };
        let _ = self.stream_cmd(code::PCM_STOP, id);
        // RELEASE makes the device complete every pending buffer.
        let _ = self.stream_cmd(code::PCM_RELEASE, id);
        for _ in 0..1_000_000 {
            if c.token.iter().all(Option::is_none) {
                break;
            }
            match self.rx.sq.pop_used(self.rx.mem) {
                Some(Ok((head, _))) => {
                    if let Some(i) = c.token.iter().position(|t| *t == Some(head)) {
                        c.token[i] = None;
                    }
                }
                Some(Err(_)) => {}
                None => core::hint::spin_loop(),
            }
        }
    }
}

/// Spin until `head` comes back on `q`; its used length.
fn wait<const Q: usize, const W: usize>(q: &mut Queue<Q, W>, head: u16) -> Result<u32, SoundError> {
    for _ in 0..200_000_000u64 {
        match q.sq.pop_used(q.mem) {
            Some(Ok((h, len))) if h == head => return Ok(len),
            Some(_) => {}
            None => core::hint::spin_loop(),
        }
    }
    Err(SoundError::Queue)
}

static SOUND: Spinlock<Option<Sound>> = Spinlock::new(None);

/// Find the first virtio-snd device and bring it up. Prints one line.
pub fn init() -> Result<(), SoundError> {
    let dev = probe::probe_with(probe::device_id::SOUND, |i, transport| if let Ok(s) = Sound::new(transport) {
            crate::safe_print!(
                96,
                "[SND] virtio-snd at slot {}: output={} input={}\n",
                i,
                s.out.map_or(-1, |(id, _)| i64::from(id)),
                s.inp.map_or(-1, |(id, _)| i64::from(id))
            );
            Some(s)
        } else {
            crate::safe_print!(64, "[SND] virtio-snd at slot {}: did not come up\n", i);
            None
        });
    let dev = dev.ok_or(SoundError::NotFound)?;
    *SOUND.lock() = Some(dev);
    Ok(())
}

/// Run `f` on the device, if there is one.
pub fn with<R>(f: impl FnOnce(&mut Sound) -> R) -> Option<R> {
    SOUND.lock().as_mut().map(f)
}

/// Is there a device?
#[must_use]
pub fn present() -> bool {
    SOUND.lock().is_some()
}
