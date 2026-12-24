//! Float samples (what a browser's `AudioWorklet` hands over) to the stream's
//! wire format and channel count.

use akuma_virtqueue::snd::{Params, fmt};

/// Formats [`convert_f32`] produces.
#[must_use]
pub const fn converts_to(format: u8) -> bool {
    matches!(format, fmt::U8 | fmt::S16 | fmt::S32 | fmt::FLOAT)
}

/// One sample, clamped to `[-1, 1]` (NaN reads as silence).
fn clamp(x: f32) -> f32 {
    if x.is_nan() { 0.0 } else { x.clamp(-1.0, 1.0) }
}

/// Encode one sample in `format` into `out`; returns its width.
// Each product is in range after `clamp`; `mul_add` is not in `core`.
#[allow(clippy::cast_possible_truncation, clippy::suboptimal_flops)]
fn put(x: f32, format: u8, out: &mut [u8]) -> usize {
    let x = clamp(x);
    match format {
        fmt::U8 => {
            out[0] = (x * 127.0 + 128.0) as u8;
            1
        }
        fmt::S16 => {
            out[..2].copy_from_slice(&((x * 32767.0) as i16).to_le_bytes());
            2
        }
        fmt::S32 => {
            out[..4].copy_from_slice(&((f64::from(x) * 2_147_483_647.0) as i32).to_le_bytes());
            4
        }
        _ => {
            out[..4].copy_from_slice(&x.to_le_bytes());
            4
        }
    }
}

/// Convert whole frames of `samples` (interleaved over `channels_in`) to
/// `p`'s format and channel count, into `out`.
///
/// A mono source is copied to
/// every channel; a wider source is averaged down to mono, or its first
/// channels are kept. Returns the bytes written; frames that do not fit in
/// `out` are not converted.
#[must_use]
pub fn convert_f32(samples: &[f32], channels_in: u8, p: &Params, out: &mut [u8]) -> usize {
    let cin = usize::from(channels_in.max(1));
    let cout = usize::from(p.channels.max(1));
    let Some(frame) = p.frame_bytes().and_then(|f| usize::try_from(f).ok()) else { return 0 };
    if !converts_to(p.format) || frame == 0 {
        return 0;
    }
    let mut at = 0;
    for f in samples.chunks_exact(cin) {
        if at + frame > out.len() {
            break;
        }
        for c in 0..cout {
            #[allow(clippy::cast_precision_loss)] // cin <= 255
            let x = if cin == 1 {
                f[0]
            } else if cout == 1 {
                f.iter().sum::<f32>() / cin as f32
            } else {
                f[c.min(cin - 1)]
            };
            at += put(x, p.format, &mut out[at..]);
        }
    }
    at
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(format: u8, channels: u8) -> Params {
        Params { format, channels, rate: 7, period_bytes: 1, buffer_bytes: 1, ..Params::default() }
    }

    #[test]
    fn s16_scales_and_clamps() {
        let mut out = [0u8; 8];
        let n = convert_f32(&[0.0, 1.0, -1.0, 2.0], 1, &params(fmt::S16, 1), &mut out);
        assert_eq!(n, 8);
        let s: Vec<i16> = out.chunks(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        assert_eq!(s, [0, 32767, -32767, 32767]);
    }

    #[test]
    fn mono_is_copied_to_both_channels_and_stereo_averaged_to_mono() {
        let mut out = [0u8; 8];
        assert_eq!(convert_f32(&[0.5], 1, &params(fmt::S16, 2), &mut out), 4);
        assert_eq!(i16::from_le_bytes([out[0], out[1]]), i16::from_le_bytes([out[2], out[3]]));
        assert_eq!(convert_f32(&[1.0, 0.0], 2, &params(fmt::S16, 1), &mut out), 2);
        assert_eq!(i16::from_le_bytes([out[0], out[1]]), 16383);
    }

    #[test]
    fn float_u8_and_s32_encodings() {
        let mut out = [0u8; 4];
        assert_eq!(convert_f32(&[0.25], 1, &params(fmt::FLOAT, 1), &mut out), 4);
        assert_eq!(f32::from_le_bytes(out), 0.25);
        assert_eq!(convert_f32(&[0.0], 1, &params(fmt::U8, 1), &mut out), 1);
        assert_eq!(out[0], 128);
        assert_eq!(convert_f32(&[-1.0], 1, &params(fmt::S32, 1), &mut out), 4);
        assert_eq!(i32::from_le_bytes(out), -2_147_483_647);
        assert_eq!(convert_f32(&[f32::NAN], 1, &params(fmt::S32, 1), &mut out), 4);
        assert_eq!(i32::from_le_bytes(out), 0);
    }

    #[test]
    fn only_whole_frames_that_fit_are_written() {
        let mut out = [0u8; 6];
        assert_eq!(convert_f32(&[0.1, 0.2, 0.3, 0.4], 2, &params(fmt::S16, 2), &mut out), 4);
        assert_eq!(convert_f32(&[0.1, 0.2, 0.3], 2, &params(fmt::S16, 2), &mut [0u8; 64]), 4);
        assert_eq!(convert_f32(&[0.1], 1, &params(3, 1), &mut out), 0); // S8: not produced
    }
}
