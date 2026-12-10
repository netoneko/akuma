//! VirtIO Sound Output Driver
//!
//! Wraps `virtio_drivers`' `VirtIOSound` device to expose a single PCM **output**
//! stream to userspace via `/dev/dsp` (OSS-style). Modeled structurally on
//! `src/block.rs`: probe the shared 8-slot virtio-mmio scan for device id 25,
//! build an `MmioTransport`, and drive the crate.
//!
//! Memory model: DMA stays bounded. `pcm_xfer` shares the caller's PCM buffer in
//! place (no megabyte-sized device buffer), and we pick small period/buffer
//! sizes so the driver stays small. The userspace player (`wavplay`) streams the
//! file through a small fixed buffer, so end-to-end RAM is independent of song
//! length.
//!
//! I/O model: polling (the crate's `pcm_xfer` is blocking), matching block/rng.
//! The whole module is gated behind the `sound` Cargo feature; when off, the
//! public API degrades to "not available" stubs so the syscall layer compiles
//! and `/dev/dsp` simply does not open.

#![cfg_attr(not(test), no_std)]
extern crate alloc;
pub use akuma_primitives::safe_print;
#[cfg(all(feature = "sound", not(feature = "platform-firecracker")))]
mod hal;
#[cfg(all(feature = "sound", not(feature = "platform-firecracker")))]
pub mod transport;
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
// Feature ON: real driver
// ============================================================================

#[cfg(all(feature = "sound", not(feature = "platform-firecracker")))]
mod imp {
    use super::{AudioError, AFMT_S16_LE, AFMT_U8};

    use spinning_top::Spinlock;
    use virtio_drivers::device::sound::{PcmFeatures, PcmFormat, PcmRate, VirtIOSound};
    use crate::transport::SteppedMmioTransport;

    use crate::hal::VirtioHal;
    use akuma_virtio::probe;



    /// Bytes per PCM period. Small + bounded so total in-flight DMA stays well
    /// under ~128 KB even with the crate's 32-entry tx queue. This is the kernel's
    /// contract for `wavplay`'s read-buffer size.
    const PERIOD_BYTES: u32 = 8 * 1024;
    /// Ring buffer size advertised to the device: a few periods.
    const BUFFER_BYTES: u32 = PERIOD_BYTES * 4;

    /// Cached PCM parameters set via ioctl, applied lazily on first `play`.
    #[derive(Clone, Copy)]
    struct Params {
        channels: u8,
        format: PcmFormat,
        rate: PcmRate,
    }

    impl Default for Params {
        fn default() -> Self {
            Self { channels: 2, format: PcmFormat::S16, rate: PcmRate::Rate44100 }
        }
    }

    /// VirtIO sound device wrapper.
    ///
    /// Like `VirtioBlockDevice`, all access is serialized through the global
    /// `SOUND_DEVICE` Spinlock, which hands out the `&mut`.
    pub struct VirtioSoundDevice {
        inner: VirtIOSound<VirtioHal, SteppedMmioTransport<'static>>,
        out_stream: u32,
        params: Params,
        /// True once set_params+prepare+start have run for the current params.
        prepared: bool,
    }

    impl VirtioSoundDevice {
        /// Update one cached PCM field; invalidates the prepared stream so the
        /// next `play` re-applies the full parameter set. OSS apps set format,
        /// channels, and rate via independent ioctls, so each is applied alone
        /// against the retained defaults.
        fn update_params<F: FnOnce(&mut Params)>(&mut self, f: F) {
            f(&mut self.params);
            self.prepared = false;
        }

        /// Ensure the stream is configured + started for the current params.
        fn ensure_prepared(&mut self) -> Result<(), AudioError> {
            if self.prepared {
                return Ok(());
            }
            let p = self.params;
            let dev = &mut self.inner;
            dev.pcm_set_params(
                self.out_stream,
                BUFFER_BYTES,
                PERIOD_BYTES,
                PcmFeatures::empty(),
                p.channels,
                p.format,
                p.rate,
            )
            .map_err(|_| AudioError::InvalidParam)?;
            dev.pcm_prepare(self.out_stream).map_err(|_| AudioError::IoError)?;
            dev.pcm_start(self.out_stream).map_err(|_| AudioError::IoError)?;
            self.prepared = true;
            Ok(())
        }

        /// Play (blocking) a buffer of PCM frames matching the current params.
        fn play(&mut self, frames: &[u8]) -> Result<usize, AudioError> {
            if frames.is_empty() {
                return Ok(0);
            }
            self.ensure_prepared()?;
            self.inner
                .pcm_xfer(self.out_stream, frames)
                .map_err(|_| AudioError::IoError)?;
            Ok(frames.len())
        }

        /// Stop + release the stream so the next file starts clean.
        fn stop(&mut self) {
            if self.prepared {
                let dev = &mut self.inner;
                let _ = dev.pcm_stop(self.out_stream);
                let _ = dev.pcm_release(self.out_stream);
                self.prepared = false;
            }
        }
    }

    static SOUND_DEVICE: Spinlock<Option<VirtioSoundDevice>> = Spinlock::new(None);

    /// Initialize the sound driver: scan for virtio-snd (id 25), pick the first
    /// output stream. Non-fatal: returns Err if no device / no output stream.
    pub fn init() -> Result<(), AudioError> {
        // `probe_with` keeps scanning when a matching slot does not yield a
        // usable device, which is what the hand-rolled loop did.
        let device = probe::probe_with(probe::device_id::SOUND, |i, transport| {
            crate::safe_print!(48, "[SND] Found virtio-snd at slot {}\n", i);

            let transport = SteppedMmioTransport::over(&transport)?;
            let Ok(mut snd) = VirtIOSound::<VirtioHal, SteppedMmioTransport<'static>>::new(transport) else {
                akuma_primitives::console::print_str("[SND] Failed to init virtio-snd device\n");
                return None;
            };

            let Ok(outputs) = snd.output_streams() else {
                akuma_primitives::console::print_str("[SND] Failed to query output streams\n");
                return None;
            };

            let Some(&out_stream) = outputs.first() else {
                akuma_primitives::console::print_str("[SND] No output streams advertised\n");
                return None;
            };

            crate::safe_print!(
                96,
                "[SND] jacks={} streams={} chmaps={} output_stream={}\n",
                snd.jacks(),
                snd.streams(),
                snd.chmaps(),
                out_stream
            );

            Some(VirtioSoundDevice {
                inner: snd,
                out_stream,
                params: Params::default(),
                prepared: false,
            })
        });

        let Some(device) = device else { return Err(AudioError::NotFound) };
        *SOUND_DEVICE.lock() = Some(device);
        Ok(())
    }

    /// True once a sound device has been found and initialized.
    pub fn is_available() -> bool {
        SOUND_DEVICE.lock().is_some()
    }

    /// OSS `SNDCTL_DSP_SETFMT`: set sample format from an AFMT_* code.
    pub fn set_format_oss(fmt: i32) -> Result<(), AudioError> {
        let format = match fmt {
            AFMT_S16_LE => PcmFormat::S16,
            AFMT_U8 => PcmFormat::U8,
            _ => return Err(AudioError::InvalidParam),
        };
        let mut guard = SOUND_DEVICE.lock();
        let dev = guard.as_mut().ok_or(AudioError::NotInitialized)?;
        dev.update_params(|p| p.format = format);
        Ok(())
    }

    /// OSS `SNDCTL_DSP_CHANNELS`: set channel count.
    pub fn set_channels(channels: i32) -> Result<(), AudioError> {
        if !(1..=8).contains(&channels) {
            return Err(AudioError::InvalidParam);
        }
        let mut guard = SOUND_DEVICE.lock();
        let dev = guard.as_mut().ok_or(AudioError::NotInitialized)?;
        dev.update_params(|p| p.channels = channels as u8);
        Ok(())
    }

    /// OSS `SNDCTL_DSP_SPEED`: set sample rate in Hz.
    pub fn set_rate(rate_hz: i32) -> Result<(), AudioError> {
        let rate = match rate_hz {
            8000 => PcmRate::Rate8000,
            11025 => PcmRate::Rate11025,
            16000 => PcmRate::Rate16000,
            22050 => PcmRate::Rate22050,
            32000 => PcmRate::Rate32000,
            44100 => PcmRate::Rate44100,
            48000 => PcmRate::Rate48000,
            _ => return Err(AudioError::InvalidParam),
        };
        let mut guard = SOUND_DEVICE.lock();
        let dev = guard.as_mut().ok_or(AudioError::NotInitialized)?;
        dev.update_params(|p| p.rate = rate);
        Ok(())
    }

    /// Play (blocking) a buffer of PCM frames matching the current params.
    pub fn play(frames: &[u8]) -> Result<usize, AudioError> {
        let mut guard = SOUND_DEVICE.lock();
        let dev = guard.as_mut().ok_or(AudioError::NotInitialized)?;
        dev.play(frames)
    }

    /// Stop + release the current stream (called on `/dev/dsp` close).
    pub fn stop() {
        let mut guard = SOUND_DEVICE.lock();
        if let Some(dev) = guard.as_mut() {
            dev.stop();
        }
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
        /// Non-waiting PCM submission, in complete application frames.
        pub write_step: fn(&[u8]) -> Result<usize, super::AudioError>,
        /// Monotonic consumed PCM frames and immediately free hardware frames.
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

/// Stop playback (`close` on `/dev/dsp`).
pub fn stop() {
    match hda_backend::ops() {
        Some(b) => {
            loop {
                match oss::sync_step() {
                    Ok(true) => break,
                    Ok(false) => (b.pause)(),
                    Err(_) => { oss::reset(); break; }
                }
            }
            oss::closed();
        },
        None => imp::stop(),
    }
}
