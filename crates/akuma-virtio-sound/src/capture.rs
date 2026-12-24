//! `/dev/dsp` capture: one open at a time reads the microphone.
//!
//! The platform registers a [`backend::Ops`] (amd64: HDA's input stream;
//! either kernel: virtio-snd's capture stream). This module holds which open
//! owns capture and that open's [`akuma_oss::capture::Stream`]; the backend
//! delivers native S16 frames and the stream converts them.
//!
//! **Who captures.** An `O_RDONLY` open claims capture at `open` and a second
//! one is refused (`EBUSY`); an `O_RDWR` open claims it on its first `read` or
//! input trigger. Parameter ioctls go to capture only on an `O_RDONLY` open,
//! so a duplex open's `SPEED` stays playback's. The stream starts on the first
//! `read`, `poll` for input, or `SETTRIGGER(PCM_ENABLE_INPUT)`, and stops when
//! the owning open is released.
//!
//! Lock order: CAPTURE, then whatever the backend takes. Backends never call
//! back into this module, and no call here waits.

use akuma_oss::capture::{self as abi, Stream};
use spinning_top::Spinlock;

/// The id `/dev/dsp` uses where opens are not per-channel (the virtio-snd
/// path on a kernel with no HDA): every such open shares it.
pub const DSP_ID: u64 = u64::MAX;

/// A capture backend.
pub mod backend {
    use spinning_top::Spinlock;

    /// Backend operations; none may wait.
    #[derive(Clone, Copy)]
    pub struct Ops {
        /// The rate and channel count the device would run at for a request.
        pub negotiate: fn(u32, u8) -> (u32, u8),
        /// Start capturing near (rate, channels); the (rate, channels) it runs
        /// at, or `None` if it could not start.
        pub start: fn(u32, u8) -> Option<(u32, u8)>,
        /// Copy captured native frames (S16_LE, interleaved) into the buffer;
        /// whole frames only, 0 if none are waiting.
        pub read: fn(&mut [u8]) -> usize,
        /// Native bytes waiting.
        pub avail: fn() -> usize,
        /// Stop capturing.
        pub stop: fn(),
    }

    static OPS: Spinlock<Option<Ops>> = Spinlock::new(None);

    /// Install the backend. A later call replaces it.
    pub fn register(ops: Ops) {
        *OPS.lock() = Some(ops);
    }

    /// The registered backend, copied out.
    #[must_use]
    pub fn ops() -> Option<Ops> {
        *OPS.lock()
    }
}

struct Owner {
    id: u64,
    read_only: bool,
    stream: Stream,
    running: bool,
}

static CAPTURE: Spinlock<Option<Owner>> = Spinlock::new(None);

/// Is there a microphone?
#[must_use]
pub fn up() -> bool {
    backend::ops().is_some()
}

fn new_owner(id: u64, read_only: bool, b: &backend::Ops) -> Owner {
    let mut stream = Stream::default();
    let (rate, ch) = (b.negotiate)(stream.rate, stream.channels);
    stream.rate = rate;
    stream.native_channels = ch;
    Owner { id, read_only, stream, running: false }
}

/// An open of `/dev/dsp` with read access. `read_only` claims capture now and
/// returns `false` if another open holds it; a duplex open claims it later.
#[must_use]
pub fn open(id: u64, read_only: bool) -> bool {
    let Some(b) = backend::ops() else { return true };
    if !read_only {
        return true;
    }
    let mut g = CAPTURE.lock();
    if g.is_some() {
        // Held, even under the same id: on the virtio path every open shares
        // `DSP_ID`, and a second recording must still be refused.
        return false;
    }
    *g = Some(new_owner(id, true, &b));
    true
}

/// Run `f` on `id`'s capture, claiming it for a duplex open if it is free.
fn with<R>(id: u64, claim: bool, f: impl FnOnce(&mut Owner, &backend::Ops) -> R) -> Option<R> {
    let b = backend::ops()?;
    let mut g = CAPTURE.lock();
    if g.is_none() && claim {
        *g = Some(new_owner(id, false, &b));
    }
    let o = g.as_mut().filter(|o| o.id == id)?;
    Some(f(o, &b))
}

fn ensure_running(o: &mut Owner, b: &backend::Ops) -> bool {
    if !o.running {
        let Some((rate, ch)) = (b.start)(o.stream.rate, o.stream.channels) else { return false };
        o.stream.rate = rate;
        o.stream.native_channels = ch;
        o.running = true;
    }
    true
}

/// Does `id` hold capture on a read-only open (so its parameter ioctls are
/// capture's)?
#[must_use]
pub fn is_reader(id: u64) -> bool {
    CAPTURE.lock().as_ref().is_some_and(|o| o.id == id && o.read_only)
}

/// `read`: converted frames into `out`, without waiting. `None` if `id` cannot
/// capture (another open holds it, or there is no microphone); `Some(0)` when
/// nothing is captured yet.
pub fn read(id: u64, out: &mut [u8]) -> Option<usize> {
    with(id, true, |o, b| {
        if !ensure_running(o, b) {
            return 0;
        }
        let mut native = [0u8; 1024];
        let mut at = 0;
        while at + o.stream.frame() <= out.len() {
            let want = o.stream.native_for(out.len() - at).min(native.len() / o.stream.native_frame() * o.stream.native_frame());
            if want == 0 {
                break;
            }
            let n = (b.read)(&mut native[..want]);
            if n == 0 {
                break;
            }
            at += o.stream.convert(&native[..n], &mut out[at..]);
        }
        o.stream.bytes = o.stream.bytes.wrapping_add(at as u64);
        at
    })
}

/// Is captured audio waiting for `id`? Starts the stream, as a `poll` for
/// input means the program is about to read.
#[must_use]
pub fn readable(id: u64) -> bool {
    with(id, false, |o, b| ensure_running(o, b) && (b.avail)() >= o.stream.native_frame()).unwrap_or(false)
}

/// `SETTRIGGER`: the input bit starts capture for `id` (claiming it on a duplex
/// open). Returns whether it is running.
pub fn trigger(id: u64, enable: bool) -> bool {
    if !enable {
        return false;
    }
    with(id, true, ensure_running).unwrap_or(false)
}

/// Is `id` capturing?
#[must_use]
pub fn running(id: u64) -> bool {
    CAPTURE.lock().as_ref().is_some_and(|o| o.id == id && o.running)
}

/// A parameter ioctl on a read-only capture open: `SPEED`, `SETFMT`,
/// `CHANNELS`, `STEREO`, `GETFMTS` and the `READ_*` queries. `None` for any
/// other request or open.
#[must_use]
pub fn scalar(id: u64, cmd: u32, value: i32) -> Option<i32> {
    use akuma_oss as oss;
    with(id, false, |o, b| {
        if !o.read_only {
            return None;
        }
        let s = &mut o.stream;
        Some(match cmd {
            oss::SPEED => {
                if value > 0 && !o.running {
                    let (rate, ch) = (b.negotiate)(u32::try_from(value).unwrap_or(0), s.channels);
                    s.rate = rate;
                    s.native_channels = ch;
                }
                i32::try_from(s.rate).unwrap_or(i32::MAX)
            }
            oss::SETFMT => s.set_format(value),
            oss::CHANNELS => s.set_channels(value),
            oss::STEREO => s.set_channels(value + 1) - 1,
            oss::GETFMTS => abi::FORMATS,
            oss::READ_RATE => i32::try_from(s.rate).unwrap_or(i32::MAX),
            oss::READ_CHANNELS => i32::from(s.channels),
            oss::READ_BITS => match s.format {
                oss::AFMT_U8 => 8,
                oss::AFMT_S32_LE => 32,
                _ => 16,
            },
            oss::GETBLKSIZE => abi::FRAGMENT.cast_signed(),
            _ => return None,
        })
    })
    .flatten()
}

/// `GETISPACE` for `id`: what can be read now without waiting.
#[must_use]
pub fn space(id: u64) -> akuma_oss::AudioBufInfo {
    with(id, true, |o, b| {
        ensure_running(o, b);
        let bytes = o.stream.app_for((b.avail)());
        akuma_oss::AudioBufInfo {
            fragments: i32::try_from(bytes / abi::FRAGMENT as usize).unwrap_or(0),
            fragstotal: 8,
            fragsize: abi::FRAGMENT.cast_signed(),
            bytes: i32::try_from(bytes).unwrap_or(i32::MAX),
        }
    })
    .unwrap_or_default()
}

/// `GETIPTR` for `id`: application bytes captured so far.
#[must_use]
pub fn position(id: u64) -> akuma_oss::CountInfo {
    with(id, false, |o, _| {
        let bytes = o.stream.bytes;
        #[allow(clippy::cast_possible_truncation)] // OSS's count wraps at 2^32
        akuma_oss::CountInfo {
            bytes: bytes as u32,
            blocks: i32::try_from(bytes / u64::from(abi::FRAGMENT)).unwrap_or(0),
            ptr: i32::try_from(bytes % u64::from(abi::FRAGMENT * 8)).unwrap_or(0),
        }
    })
    .unwrap_or_default()
}

/// `RESET`/`HALT` on `id`: stop capturing; the next read starts again.
pub fn halt(id: u64) {
    let _ = with(id, false, |o, b| {
        if o.running {
            (b.stop)();
            o.running = false;
        }
    });
}

/// The open `id` is gone: give capture up.
pub fn release(id: u64) {
    let Some(b) = backend::ops() else { return };
    let mut g = CAPTURE.lock();
    if g.as_ref().is_some_and(|o| o.id == id) {
        if g.as_ref().is_some_and(|o| o.running) {
            (b.stop)();
        }
        *g = None;
    }
}
