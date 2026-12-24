//! OSS capture: the `read` side of `/dev/dsp`.
//!
//! A capture backend (HDA's input stream, virtio-snd's capture stream) delivers
//! **native** frames: signed 16-bit little-endian, interleaved over the
//! backend's channel count, at the backend's rate. [`Stream`] is what one open
//! asked for and the arithmetic from native frames to its frames. Rates are not
//! converted: `SNDCTL_DSP_SPEED` answers the rate the device runs at, which the
//! OSS contract allows and which userspace converters (ALSA's `plug`) expect.
//!
//! Request numbers and bits: FreeBSD `sys/sys/soundcard.h` (BSD-2-Clause), as
//! for playback.

use crate::{AFMT_S16_LE, AFMT_S32_LE, AFMT_U8};

/// `SNDCTL_DSP_GETISPACE`, `_IOR('P', 13, audio_buf_info)`.
pub const GETISPACE: u32 = 0x8010_500d;
/// `SNDCTL_DSP_GETIPTR`, `_IOR('P', 17, count_info)`.
pub const GETIPTR: u32 = 0x800c_5011;
/// `SNDCTL_DSP_SETDUPLEX`, `_IO('P', 22)`.
pub const SETDUPLEX: u32 = 0x5016;
/// `PCM_ENABLE_INPUT`, a `SETTRIGGER`/`GETTRIGGER` bit.
pub const ENABLE_INPUT: i32 = 1;
/// `DSP_CAP_DUPLEX`.
pub const CAP_DUPLEX: i32 = 0x100;
/// `DSP_CAP_INPUT`.
pub const CAP_INPUT: i32 = 0x1_0000;
/// The formats a capture open may ask for.
pub const FORMATS: i32 = AFMT_U8 | AFMT_S16_LE | AFMT_S32_LE;
/// Fragment size reported by `GETISPACE`, in application bytes.
pub const FRAGMENT: u32 = 2048;

/// One open's capture parameters, and what it has read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stream {
    /// An `AFMT_*` in [`FORMATS`].
    pub format: i32,
    /// 1 or 2.
    pub channels: u8,
    /// The device's rate.
    pub rate: u32,
    /// The device's channel count.
    pub native_channels: u8,
    /// Application bytes delivered (`GETIPTR`).
    pub bytes: u64,
}

impl Default for Stream {
    fn default() -> Self {
        Self { format: AFMT_S16_LE, channels: 2, rate: 48_000, native_channels: 2, bytes: 0 }
    }
}

const fn sample_bytes(format: i32) -> usize {
    match format {
        AFMT_U8 => 1,
        AFMT_S32_LE => 4,
        _ => 2,
    }
}

impl Stream {
    /// `SNDCTL_DSP_SETFMT`: a supported format is taken, anything else
    /// (including the query value 0) leaves the current one. Returns it.
    pub fn set_format(&mut self, format: i32) -> i32 {
        if format & FORMATS == format && format.count_ones() == 1 {
            self.format = format;
        }
        self.format
    }

    /// `SNDCTL_DSP_CHANNELS`: 1 is mono, anything more is stereo, 0 queries.
    pub fn set_channels(&mut self, channels: i32) -> i32 {
        match channels {
            0 => {}
            1 => self.channels = 1,
            _ => self.channels = 2,
        }
        i32::from(self.channels)
    }

    /// Bytes in one application frame.
    #[must_use]
    pub const fn frame(&self) -> usize {
        sample_bytes(self.format) * self.channels as usize
    }

    /// Bytes in one native frame.
    #[must_use]
    pub const fn native_frame(&self) -> usize {
        2 * if self.native_channels == 0 { 1 } else { self.native_channels as usize }
    }

    /// Native bytes that convert to at most `app` application bytes.
    #[must_use]
    pub const fn native_for(&self, app: usize) -> usize {
        app / self.frame() * self.native_frame()
    }

    /// Application bytes that `native` native bytes convert to.
    #[must_use]
    pub const fn app_for(&self, native: usize) -> usize {
        native / self.native_frame() * self.frame()
    }

    /// Convert whole native frames of `native` into `out`; returns the bytes
    /// written. Mono native is copied to both channels, stereo is averaged to
    /// mono; frames that do not fit in `out` are left.
    pub fn convert(&self, native: &[u8], out: &mut [u8]) -> usize {
        let nf = self.native_frame();
        let nch = nf / 2;
        let w = sample_bytes(self.format);
        let mut at = 0;
        for f in native.chunks_exact(nf) {
            if at + self.frame() > out.len() {
                break;
            }
            let s = |c: usize| i32::from(i16::from_le_bytes([f[2 * c], f[2 * c + 1]]));
            for c in 0..usize::from(self.channels) {
                let v = if self.channels == 1 && nch > 1 {
                    i32::midpoint(s(0), s(1))
                } else {
                    s(c.min(nch - 1))
                };
                put(v, self.format, &mut out[at..at + w]);
                at += w;
            }
        }
        at
    }
}

/// One 16-bit sample, `v` in `i16`'s range, written as `format`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // v is an i16
fn put(v: i32, format: i32, out: &mut [u8]) {
    match format {
        AFMT_U8 => out[0] = ((v >> 8) + 128) as u8,
        AFMT_S32_LE => out.copy_from_slice(&(v << 16).to_le_bytes()),
        _ => out.copy_from_slice(&(v as i16).to_le_bytes()),
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    fn native(samples: &[i16]) -> Vec<u8> {
        samples.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    #[test]
    fn request_numbers_are_freebsds() {
        // _IOR('P', n, T): 0x8000_0000 | size << 16 | 'P' << 8 | n.
        assert_eq!(GETISPACE, 0x8000_0000 | 16 << 16 | 0x50 << 8 | 13);
        assert_eq!(GETIPTR, 0x8000_0000 | 12 << 16 | 0x50 << 8 | 17);
        assert_eq!(SETDUPLEX, 0x50 << 8 | 22);
    }

    #[test]
    fn s16_stereo_from_stereo_is_a_copy() {
        let s = Stream::default();
        let n = native(&[1, -2, 300, -400]);
        let mut out = [0u8; 8];
        assert_eq!(s.convert(&n, &mut out), 8);
        assert_eq!(out.to_vec(), n);
    }

    #[test]
    fn stereo_native_averages_to_mono_and_mono_native_duplicates() {
        let mut s = Stream::default();
        s.set_channels(1);
        let mut out = [0u8; 4];
        assert_eq!(s.convert(&native(&[100, 300, -10, -30]), &mut out), 4);
        assert_eq!(out.to_vec(), native(&[200, -20]));
        let mut s = Stream { native_channels: 1, ..Stream::default() };
        let mut out = [0u8; 8];
        assert_eq!(s.convert(&native(&[7, -7]), &mut out), 8);
        assert_eq!(out.to_vec(), native(&[7, 7, -7, -7]));
        s.set_channels(1);
        assert_eq!(s.convert(&native(&[7, -7]), &mut out), 4);
    }

    #[test]
    fn u8_and_s32_encodings() {
        let mut s = Stream::default();
        s.set_channels(1);
        assert_eq!(s.set_format(AFMT_U8), AFMT_U8);
        let mut out = [0u8; 3];
        assert_eq!(s.convert(&native(&[0, 0, i16::MIN, i16::MIN, i16::MAX, i16::MAX]), &mut out), 3);
        assert_eq!(out, [128, 0, 255]);
        assert_eq!(s.set_format(AFMT_S32_LE), AFMT_S32_LE);
        let mut out = [0u8; 4];
        s.convert(&native(&[-1, -1]), &mut out);
        assert_eq!(i32::from_le_bytes(out), -65536);
    }

    #[test]
    fn unsupported_requests_keep_the_current_value() {
        let mut s = Stream::default();
        assert_eq!(s.set_format(0), AFMT_S16_LE); // AFMT_QUERY
        assert_eq!(s.set_format(crate::AFMT_S24_LE), AFMT_S16_LE);
        assert_eq!(s.set_format(AFMT_U8 | AFMT_S16_LE), AFMT_S16_LE);
        assert_eq!(s.set_channels(0), 2);
        assert_eq!(s.set_channels(6), 2);
        assert_eq!(s.set_channels(1), 1);
    }

    #[test]
    fn sizes_round_to_whole_frames_in_both_directions() {
        let mut s = Stream { native_channels: 2, ..Stream::default() };
        s.set_channels(1);
        s.set_format(AFMT_U8);
        assert_eq!(s.frame(), 1);
        assert_eq!(s.native_for(10), 40);
        assert_eq!(s.app_for(41), 10);
        let mut out = [0u8; 2];
        assert_eq!(s.convert(&[0; 40], &mut out), 2, "only what fits is converted");
    }
}
