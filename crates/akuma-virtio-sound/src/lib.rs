//! `/dev/dsp`: the OSS layer over whichever sound hardware the platform has.
//!
//! * **virtio-snd** (`sound` feature): the in-tree driver `akuma_virtio::sound`
//!   (playback and capture; it replaced `virtio-drivers` 2026-12-24 because that
//!   crate has no capture path). Playback is one stream with the three classic
//!   parameter ioctls; the capture stream registers as the capture backend.
//! * **A registered backend** ([`hda_backend`]): amd64's HDA, with per-open
//!   virtual playback channels and the software mixer ([`oss`]).
//! * **Capture** ([`capture`]): `read` on `/dev/dsp`, from whichever capture
//!   backend registered (HDA's input stream or virtio-snd's capture stream).
//!
//! With `sound` off the virtio half degrades to "not available" stubs, so the
//! syscall layer compiles and `/dev/dsp` opens only for a registered backend.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
extern crate alloc;
pub use akuma_primitives::safe_print;
macro_rules! impl_display {
    ($ty:ty { $($variant:ident => $msg:literal),+ $(,)? }) => {
        impl core::fmt::Display for $ty {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str(match self { $(Self::$variant => $msg,)+ })
            }
        }
    };
}

// ============================================================================
// Audio error (shared by both feature states)
// ============================================================================

/// Audio device error type
#[derive(Debug, Clone, Copy)]
// With the `sound` feature off, the stub API only ever yields `NotInitialized`;
// the other variants describe real-driver failures and would be dead code.
#[cfg_attr(any(not(feature = "sound"), feature = "platform-firecracker"), allow(dead_code))]
pub enum AudioError {
    /// Device not found on the bus
    NotFound,
    /// Device not initialized (feature off, or init failed/absent)
    NotInitialized,
    /// Underlying virtio I/O error
    IoError,
    /// Unsupported / invalid parameter (format, rate, channels)
    InvalidParam,
}

impl_display!(AudioError {
    NotFound => "Sound device not found",
    NotInitialized => "Sound device not initialized",
    IoError => "Sound I/O error",
    InvalidParam => "Invalid audio parameter",
});

// ============================================================================
// OSS ioctl constants + format codes (shared; userspace mirrors these)
// ============================================================================

/// `SNDCTL_DSP_SPEED` — set/return sample rate (Hz). Arg: *mut i32.
pub const SNDCTL_DSP_SPEED: u32 = akuma_oss::SPEED;
/// `SNDCTL_DSP_SETFMT` — set/return sample format. Arg: *mut i32 (AFMT_*).
pub const SNDCTL_DSP_SETFMT: u32 = akuma_oss::SETFMT;
/// `SNDCTL_DSP_CHANNELS` — set/return channel count. Arg: *mut i32.
pub const SNDCTL_DSP_CHANNELS: u32 = akuma_oss::CHANNELS;

/// OSS format: signed 16-bit little-endian PCM.
// Consumed only by the real driver (sound on); part of the documented ABI.
#[cfg_attr(any(not(feature = "sound"), feature = "platform-firecracker"), allow(dead_code))]
pub const AFMT_S16_LE: i32 = 0x00000010;
/// OSS format: unsigned 8-bit PCM.
#[cfg_attr(any(not(feature = "sound"), feature = "platform-firecracker"), allow(dead_code))]
pub const AFMT_U8: i32 = 0x00000008;
/// OSS format: signed 24-bit little-endian PCM, packed to 3 bytes per sample.
pub const AFMT_S24_LE: i32 = 0x00010000;
/// OSS format: signed 32-bit little-endian PCM.
pub const AFMT_S32_LE: i32 = 0x01000000;

// ============================================================================
// Feature ON: the in-tree virtio-snd driver (`akuma_virtio::sound`)
// ============================================================================

#[cfg(all(feature = "sound", not(feature = "platform-firecracker")))]
mod imp {
    use super::AudioError;
    use akuma_oss::{AFMT_S16_LE, AFMT_U8};
    use akuma_virtio::sound::{self as dev, Out};
    use akuma_virtqueue::snd::{self, Want, fmt};

    /// Find the device. If it has a capture stream, it becomes the capture
    /// backend unless the platform registered another (HDA) first.
    pub fn init() -> Result<(), AudioError> {
        dev::init().map_err(|_| AudioError::NotFound)?;
        if dev::with(|s| s.input().is_some()) == Some(true) && crate::capture::backend::ops().is_none() {
            crate::capture::backend::register(crate::capture::backend::Ops {
                negotiate,
                start: capture_start,
                read: |buf| dev::with(|s| s.capture_read(buf)).unwrap_or(0),
                avail: || dev::with(|s| s.capture_avail()).unwrap_or(0),
                stop: || {
                    let _ = dev::with(dev::Sound::capture_stop);
                },
            });
        }
        Ok(())
    }

    fn negotiate(rate: u32, channels: u8) -> (u32, u8) {
        dev::with(|s| s.input().and_then(|(_, info)| snd::choose(&info, Want { rate, channels })))
            .flatten()
            .map_or((rate, channels), |c| (c.hz(), c.channels))
    }

    fn capture_start(rate: u32, channels: u8) -> Option<(u32, u8)> {
        dev::with(|s| s.capture_start(Want { rate, channels }).ok()).flatten().map(|c| (c.hz(), c.channels))
    }

    /// A device with a stream in either direction makes `/dev/dsp`.
    pub fn is_available() -> bool {
        dev::present()
    }

    fn update(f: impl FnOnce(&mut Out)) -> Result<(), AudioError> {
        dev::with(|s| {
            let mut o = s.output_params();
            f(&mut o);
            s.set_output(o)
        })
        .ok_or(AudioError::NotInitialized)?
        .then_some(())
        .ok_or(AudioError::InvalidParam)
    }

    /// OSS `SNDCTL_DSP_SETFMT`: set sample format from an AFMT_* code.
    pub fn set_format_oss(code: i32) -> Result<(), AudioError> {
        let format = match code {
            AFMT_S16_LE => fmt::S16,
            AFMT_U8 => fmt::U8,
            _ => return Err(AudioError::InvalidParam),
        };
        update(|o| o.format = format)
    }

    /// OSS `SNDCTL_DSP_CHANNELS`: set channel count.
    pub fn set_channels(channels: i32) -> Result<(), AudioError> {
        let channels = u8::try_from(channels).map_err(|_| AudioError::InvalidParam)?;
        update(|o| o.channels = channels)
    }

    /// OSS `SNDCTL_DSP_SPEED`: set sample rate in Hz.
    pub fn set_rate(rate_hz: i32) -> Result<(), AudioError> {
        let rate = u32::try_from(rate_hz).map_err(|_| AudioError::InvalidParam)?;
        update(|o| o.rate = rate)
    }

    /// Play (blocking) a buffer of PCM frames matching the current params.
    pub fn play(frames: &[u8]) -> Result<usize, AudioError> {
        if frames.is_empty() {
            return Ok(0);
        }
        dev::with(|s| s.play(frames)).ok_or(AudioError::NotInitialized)?.map_err(|_| AudioError::IoError)
    }

    /// Stop + release the playback stream (called on `/dev/dsp` close).
    pub fn stop() {
        let _ = dev::with(dev::Sound::stop_output);
    }
}

// ============================================================================
// Feature OFF: stubs so the syscall layer still compiles
// ============================================================================

#[cfg(any(not(feature = "sound"), feature = "platform-firecracker"))]
mod imp {
    use super::AudioError;

    pub fn init() -> Result<(), AudioError> {
        Err(AudioError::NotInitialized)
    }
    #[must_use]
    pub fn is_available() -> bool {
        false
    }
    pub fn set_format_oss(_fmt: i32) -> Result<(), AudioError> {
        Err(AudioError::NotInitialized)
    }
    pub fn set_channels(_channels: i32) -> Result<(), AudioError> {
        Err(AudioError::NotInitialized)
    }
    pub fn set_rate(_rate_hz: i32) -> Result<(), AudioError> {
        Err(AudioError::NotInitialized)
    }
    pub fn play(_frames: &[u8]) -> Result<usize, AudioError> {
        Err(AudioError::NotInitialized)
    }
    pub fn stop() {}
}

pub use imp::init;

// ============================================================================
// Backend override: a platform whose sound hardware is not virtio-snd
// ============================================================================

pub mod capture;
pub mod oss;

/// A `/dev/dsp` backend registered by the platform, in place of virtio-snd.
///
/// The bare-metal amd64 kernel registers Intel HDA here; it has no
/// virtio-sound device, and the seam (`open`/`write`/`ioctl` in the syscall
/// glue) only ever calls the six functions below, so one dispatch point is all
/// it takes — no `cfg` inside the drivers and no second copy of the seam.
///
/// The functions are plain safe `fn` pointers; the platform owns whatever
/// state and locking they need.
pub mod hda_backend {
    use spinning_top::Spinlock;

    /// Backend operations. Every step callback must return without yielding.
    #[derive(Clone, Copy)]
    pub struct Ops {
        /// Queue PCM for playback; blocks while the device is full. Returns the
        /// bytes consumed (0 is an error).
        pub write: fn(&[u8]) -> usize,
        /// Non-waiting PCM submission, in complete 48 kHz S16_LE stereo frames.
        pub write_step: fn(&[u8]) -> Result<usize, super::AudioError>,
        /// Monotonic consumed hardware frames (including mixed silence) and free frames.
        pub progress: fn() -> (u64, u32),
        /// Automatic start threshold, trigger enable, explicit start request.
        pub configure: fn(u32, bool, bool),
        /// Discard queued audio immediately.
        pub reset: fn(),
        /// One non-waiting drain step, true when finished (includes DAC tail).
        pub drain_step: fn() -> bool,
        /// Cooperative wait, always invoked with every audio lock dropped.
        pub pause: fn(),
        /// Current rate, OSS format, channel count.
        pub params: fn() -> (i32, i32, i32),
        /// Play out what is queued and stop.
        pub stop: fn(),
        /// `SNDCTL_DSP_SPEED`: `true` if the rate is supported (and now set).
        pub set_rate: fn(i32) -> bool,
        /// `SNDCTL_DSP_SETFMT`: `true` if the `AFMT_*` code is supported.
        pub set_format: fn(i32) -> bool,
        /// `SNDCTL_DSP_CHANNELS`: `true` if the channel count is supported.
        pub set_channels: fn(i32) -> bool,
    }

    static OPS: Spinlock<Option<Ops>> = Spinlock::new(None);

    /// Install the backend. Later calls replace it.
    pub fn register(ops: Ops) {
        *OPS.lock() = Some(ops);
    }

    /// The registered backend, if any. Copied out so callers run it unlocked.
    #[must_use]
    pub fn ops() -> Option<Ops> {
        *OPS.lock()
    }

    /// Whether a backend is registered.
    #[must_use]
    pub fn up() -> bool {
        OPS.lock().is_some()
    }
}

fn backend_result(ok: bool) -> Result<(), AudioError> {
    if ok { Ok(()) } else { Err(AudioError::InvalidParam) }
}

/// True if a sound device (virtio-snd or a registered backend) is present.
#[must_use]
pub fn is_available() -> bool {
    hda_backend::up() || imp::is_available()
}

/// OSS `SNDCTL_DSP_SETFMT`.
pub fn set_format_oss(fmt: i32) -> Result<(), AudioError> {
    match hda_backend::ops() {
        Some(b) => backend_result((b.set_format)(fmt)),
        None => imp::set_format_oss(fmt),
    }
}

/// OSS `SNDCTL_DSP_CHANNELS`.
pub fn set_channels(channels: i32) -> Result<(), AudioError> {
    match hda_backend::ops() {
        Some(b) => backend_result((b.set_channels)(channels)),
        None => imp::set_channels(channels),
    }
}

/// OSS `SNDCTL_DSP_SPEED`.
pub fn set_rate(rate_hz: i32) -> Result<(), AudioError> {
    match hda_backend::ops() {
        Some(b) => backend_result((b.set_rate)(rate_hz)),
        None => imp::set_rate(rate_hz),
    }
}

/// Play (blocking) a buffer of PCM frames matching the current params.
pub fn play(frames: &[u8]) -> Result<usize, AudioError> {
    match hda_backend::ops() {
        Some(b) => match (b.write)(frames) {
            0 if !frames.is_empty() => Err(AudioError::IoError),
            n => Ok(n),
        },
        None => imp::play(frames),
    }
}

/// A `/dev/dsp` descriptor was released: a recording open gives the microphone
/// up, any other stops playback.
pub fn close(capture: bool) {
    if capture {
        capture::release(capture::DSP_ID);
    } else {
        stop();
    }
}

/// Stop playback.
pub fn stop() {
    match hda_backend::ops() {
        Some(b) => (b.stop)(),
        None => imp::stop(),
    }
}
