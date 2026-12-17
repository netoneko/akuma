//! The SBC decoder (A2DP 1.4 Appendix B.6), in fixed point, with the encoder's Q formats.

use crate::config::{ChannelMode, Config, Subbands, SBC_SYNC_WORD};
use crate::cosines::{SYNTHESIS_4, SYNTHESIS_8};
use crate::encoder::Samples;
use crate::frame::{BitReader, allocate, crc};
use crate::tables::{C4, C8};
use crate::Error;

/// What [`Decoder::decode`] made of one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodedFrame {
    /// The frame configuration read from the header.
    pub config: Config,
    /// The number of input bytes consumed by the frame, including padding.
    pub bytes_consumed: usize,
    /// The number of interleaved PCM samples written.
    pub samples: usize,
}

/// An SBC decoder.
///
/// It takes any configuration the header can state (bitpool up to the header's limit), checks the
/// CRC, and keeps synthesis state across frames, starting it over when the channel or subband
/// count changes.
#[derive(Clone)]
pub struct Decoder {
    /// The synthesis vector `V` of each channel (Q15), newest at index 0.
    v: [[i64; 160]; 2],
    shape: Option<(usize, Subbands)>,
    samples: Samples,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    /// A decoder with silent history.
    #[must_use]
    pub fn new() -> Self {
        Self { v: [[0; 160]; 2], shape: None, samples: [[[0; 8]; 2]; 16] }
    }

    /// Forget the synthesis history.
    pub fn reset(&mut self) {
        self.v = [[0; 160]; 2];
        self.shape = None;
    }

    /// The configuration a frame's header states.
    ///
    /// # Errors
    /// [`Error::Truncated`] for fewer than four octets, [`Error::BadSyncWord`], and
    /// [`Error::InvalidHeader`] for a bitpool outside `[2, the header's limit]`.
    pub fn parse_config(frame: &[u8]) -> Result<Config, Error> {
        if frame.len() < 4 {
            return Err(Error::Truncated);
        }
        if frame[0] != SBC_SYNC_WORD {
            return Err(Error::BadSyncWord);
        }
        let config = Config::from_header(frame[1], frame[2]);
        let limit = Config::bitpool_limit(config.channel_mode, config.subbands);
        if config.bitpool < 2 || usize::from(config.bitpool) > limit {
            return Err(Error::InvalidHeader);
        }
        Ok(config)
    }

    /// The length of the frame at the start of `frame`.
    ///
    /// # Errors
    /// As [`Decoder::parse_config`].
    pub fn frame_len(frame: &[u8]) -> Result<usize, Error> {
        Ok(Self::parse_config(frame)?.frame_len())
    }

    /// Decode the frame at the start of `frame` into interleaved PCM in `out`.
    ///
    /// # Errors
    /// [`Decoder::parse_config`]'s, [`Error::Truncated`] when `frame` is shorter than the frame,
    /// [`Error::BadCrc`], and [`Error::BufferTooSmall`] when `out` cannot hold its samples.
    pub fn decode(&mut self, frame: &[u8], out: &mut [i16]) -> Result<DecodedFrame, Error> {
        let config = Self::parse_config(frame)?;
        let frame_len = config.frame_len();
        let frame = frame.get(..frame_len).ok_or(Error::Truncated)?;
        let total = config.pcm_samples();
        let out = out.get_mut(..total).ok_or(Error::BufferTooSmall)?;
        let m = config.subbands.count();
        let channels = config.channels();
        let blocks = config.blocks.count();

        let mut r = BitReader::new(frame, 32);
        let joins = if config.channel_mode == ChannelMode::JointStereo { r.get(m as u32) } else { 0 };
        let mut sf = [[0u8; 8]; 2];
        for row in sf.iter_mut().take(channels) {
            for s in &mut row[..m] {
                *s = r.get(4) as u8;
            }
        }
        if crc(frame, r.bit) != frame[3] {
            return Err(Error::BadCrc);
        }
        let mut bits = [[0u8; 8]; 2];
        allocate(&config, &sf, &mut bits);

        // B.6.4: sb_sample = scalefactor * ((2q + 1) / levels - 1), in Q15.
        for blk in 0..blocks {
            for ch in 0..channels {
                for sb in 0..m {
                    let b = bits[ch][sb];
                    self.samples[blk][ch][sb] = if b == 0 {
                        0
                    } else {
                        let levels = (1i64 << b) - 1;
                        let q = i64::from(r.get(u32::from(b)));
                        ((1i64 << (u32::from(sf[ch][sb]) + 16)) * (2 * q + 1 - levels)) / levels
                    };
                }
            }
        }
        // B.6.5: joined subbands carry sum and difference.
        for sb in 0..m {
            if joins & (1 << (m - 1 - sb)) != 0 {
                for blk in 0..blocks {
                    let (mid, side) = (self.samples[blk][0][sb], self.samples[blk][1][sb]);
                    self.samples[blk][0][sb] = mid + side;
                    self.samples[blk][1][sb] = mid - side;
                }
            }
        }

        if self.shape != Some((channels, config.subbands)) {
            self.v = [[0; 160]; 2];
            self.shape = Some((channels, config.subbands));
        }
        for blk in 0..blocks {
            for ch in 0..channels {
                let pcm = self.synthesise(config.subbands, ch, blk);
                for (j, s) in pcm.iter().take(m).enumerate() {
                    out[(blk * m + j) * channels + ch] = *s;
                }
            }
        }
        Ok(DecodedFrame { config, bytes_consumed: frame_len, samples: total })
    }

    /// The synthesis filterbank (Figure 8.3) for one block of one channel.
    fn synthesise(&mut self, subbands: Subbands, ch: usize, blk: usize) -> [i16; 8] {
        let m = subbands.count();
        let (proto, shift): (&[i64], u32) = match subbands {
            // D = C * -M: fold the factor M into the final shift.
            Subbands::Four => (&C4, 15 + 31 - 2),
            Subbands::Eight => (&C8, 15 + 31 - 3),
        };
        let s = &self.samples[blk][ch];
        let v = &mut self.v[ch];
        v.copy_within(0..20 * m - 2 * m, 2 * m);
        for (k, vk) in v.iter_mut().enumerate().take(2 * m) {
            let row: &[i64] = match subbands {
                Subbands::Four => &SYNTHESIS_4[k],
                Subbands::Eight => &SYNTHESIS_8[k],
            };
            // `i128`: a hostile frame (scale factor 15, joint sums) can exceed `i64` here.
            let acc: i128 = row.iter().zip(&s[..m]).map(|(n, s)| i128::from(*n) * i128::from(*s)).sum();
            *vk = ((acc + (1 << 28)) >> 29).clamp(i128::from(i64::MIN >> 8), i128::from(i64::MAX >> 8)) as i64;
        }
        let mut out = [0i16; 8];
        for (j, o) in out.iter_mut().enumerate().take(m) {
            let mut acc = 0i128;
            for i in 0..10 {
                // U[i*2M + j] = V[i*4M + j] and U[i*2M + M + j] = V[i*4M + 3M + j].
                let u = j + m * i;
                let half = i / 2;
                let vi = if i % 2 == 0 { half * 4 * m + j } else { half * 4 * m + 3 * m + j };
                acc += i128::from(v[vi]) * i128::from(proto[u]);
            }
            let x = (-acc + (1 << (shift - 1))) >> shift;
            *o = x.clamp(i128::from(i16::MIN), i128::from(i16::MAX)) as i16;
        }
        out
    }
}
