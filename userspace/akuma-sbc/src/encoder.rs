//! The SBC encoder (A2DP 1.4 Appendix B.7), in fixed point.
//!
//! Subband samples are Q15 in PCM units (a full-scale input sample is `32767 << 15`), held in
//! `i64`; the prototype filter is Q31 and the cosine matrix Q29. Every product and sum fits an
//! `i64` with room to spare: `|x| < 2^15`, five Q31 taps under 0.5 in total give `|Y| < 2^30`
//! after the shift to Q15, and sixteen Q29 cosines give under `2^63`.

use crate::config::{ChannelMode, Config, Subbands, SBC_SYNC_WORD};
use crate::cosines::{ANALYSIS_4, ANALYSIS_8};
use crate::frame::{BitWriter, PerSubband, allocate, crc};
use crate::tables::{C4, C8};
use crate::Error;

/// Q15 subband samples of one frame: `[block][channel][subband]`.
pub(crate) type Samples = [[[i64; 8]; 2]; 16];

/// An SBC encoder for one configuration. Filter state carries across frames.
#[derive(Clone)]
pub struct Encoder {
    config: Config,
    /// The analysis window `X` of each channel, newest sample at index 0.
    x: [[i32; 80]; 2],
    samples: Samples,
}

impl Encoder {
    /// An encoder for `config`.
    ///
    /// # Errors
    /// [`Config::validate`]'s.
    pub fn new(config: Config) -> Result<Self, Error> {
        config.validate()?;
        Ok(Self { config, x: [[0; 80]; 2], samples: [[[0; 8]; 2]; 16] })
    }

    /// The configuration.
    #[must_use]
    pub const fn config(&self) -> Config {
        self.config
    }

    /// Bytes in every frame this encoder makes.
    #[must_use]
    pub const fn frame_len(&self) -> usize {
        self.config.frame_len()
    }

    /// Interleaved PCM samples [`Encoder::encode`] takes per frame.
    #[must_use]
    pub const fn pcm_samples(&self) -> usize {
        self.config.pcm_samples()
    }

    /// Forget the filter history, as at the start of a stream.
    pub fn reset(&mut self) {
        self.x = [[0; 80]; 2];
    }

    /// Encode one frame of interleaved PCM into `out`, returning the frame's length.
    ///
    /// # Errors
    /// [`Error::InvalidSampleCount`] unless `pcm` holds exactly [`Encoder::pcm_samples`]
    /// samples, [`Error::BufferTooSmall`] when `out` is shorter than [`Encoder::frame_len`].
    pub fn encode(&mut self, pcm: &[i16], out: &mut [u8]) -> Result<usize, Error> {
        let config = self.config;
        if pcm.len() != config.pcm_samples() {
            return Err(Error::InvalidSampleCount);
        }
        let frame_len = config.frame_len();
        let out = out.get_mut(..frame_len).ok_or(Error::BufferTooSmall)?;

        self.analyse(pcm);
        let (scale_factors, joins) = self.scale_factors();
        let mut bits = [[0u8; 8]; 2];
        allocate(&config, &scale_factors, &mut bits);

        out.fill(0);
        out[0] = SBC_SYNC_WORD;
        out[1] = config.header_octet();
        out[2] = config.header_bitpool();
        let subbands = config.subbands.count();
        let channels = config.channels();
        let mut w = BitWriter::new(out, 32);
        if config.is_joint_stereo() {
            w.put(joins, subbands as u32);
        }
        for sf in scale_factors.iter().take(channels) {
            for &s in &sf[..subbands] {
                w.put(u32::from(s), 4);
            }
        }
        let crc_end = w.bit;
        for blk in 0..config.blocks.count() {
            for ch in 0..channels {
                for sb in 0..subbands {
                    let b = bits[ch][sb];
                    if b != 0 {
                        w.put(quantize(self.samples[blk][ch][sb], scale_factors[ch][sb], b), u32::from(b));
                    }
                }
            }
        }
        debug_assert!(w.bit <= frame_len * 8 && w.bit + 8 > frame_len * 8, "bit allocation disagrees with B.9");
        out[3] = crc(out, crc_end);
        Ok(frame_len)
    }

    /// The analysis filterbank (Figure 8.5) over every block of `pcm`.
    fn analyse(&mut self, pcm: &[i16]) {
        let config = self.config;
        let m = config.subbands.count();
        let channels = config.channels();
        let (proto, taps): (&[i64], usize) = match config.subbands {
            Subbands::Four => (&C4, 40),
            Subbands::Eight => (&C8, 80),
        };
        for blk in 0..config.blocks.count() {
            for ch in 0..channels {
                let x = &mut self.x[ch];
                x.copy_within(0..taps - m, m);
                // "for i = M-1 down to 0: X[i] = next_input_audio_sample".
                for i in 0..m {
                    x[m - 1 - i] = i32::from(pcm[(blk * m + i) * channels + ch]);
                }
                let mut y = [0i64; 16];
                for (i, yi) in y.iter_mut().enumerate().take(2 * m) {
                    let mut acc = 0i64;
                    for k in 0..5 {
                        let j = i + k * 2 * m;
                        acc += proto[j] * i64::from(x[j]);
                    }
                    *yi = round_shift(acc, 16);
                }
                for sb in 0..m {
                    let row: &[i64] = match config.subbands {
                        Subbands::Four => &ANALYSIS_4[sb],
                        Subbands::Eight => &ANALYSIS_8[sb],
                    };
                    let acc: i64 = row.iter().zip(&y).map(|(c, y)| c * y).sum();
                    self.samples[blk][ch][sb] = round_shift(acc, 29);
                }
            }
        }
    }

    /// Scale factors (B.7.2), and for joint stereo the subbands sent as sum and difference
    /// (B.7.3), whose samples this replaces. Returns the join bits with subband 0 in the
    /// field's most significant bit.
    fn scale_factors(&mut self) -> (PerSubband, u32) {
        let config = self.config;
        let m = config.subbands.count();
        let blocks = config.blocks.count();
        let mut sf = [[0u8; 8]; 2];
        for ch in 0..config.channels() {
            for sb in 0..m {
                sf[ch][sb] = scale_factor((0..blocks).map(|b| self.samples[b][ch][sb]));
            }
        }
        let mut joins = 0u32;
        if config.channel_mode == ChannelMode::JointStereo {
            // join[nrof_subbands - 1] is always 0.
            for sb in 0..m - 1 {
                let mid = scale_factor((0..blocks).map(|b| (self.samples[b][0][sb] + self.samples[b][1][sb]) >> 1));
                let side = scale_factor((0..blocks).map(|b| (self.samples[b][0][sb] - self.samples[b][1][sb]) >> 1));
                let separate = u32::from(sf[0][sb]) + u32::from(sf[1][sb]);
                if separate > u32::from(mid) + u32::from(side) {
                    joins |= 1 << (m - 1 - sb);
                    sf[0][sb] = mid;
                    sf[1][sb] = side;
                    for blk in 0..blocks {
                        let (l, r) = (self.samples[blk][0][sb], self.samples[blk][1][sb]);
                        self.samples[blk][0][sb] = (l + r) >> 1;
                        self.samples[blk][1][sb] = (l - r) >> 1;
                    }
                }
            }
        }
        (sf, joins)
    }
}

/// `x >> n`, rounded to nearest.
pub(crate) const fn round_shift(x: i64, n: u32) -> i64 {
    (x + (1 << (n - 1))) >> n
}

/// The smallest scale factor whose `2^(sf + 1)` exceeds every `|sample|` (Q15), capped at 15.
fn scale_factor(samples: impl Iterator<Item = i64>) -> u8 {
    let peak = samples.map(i64::abs).max().unwrap_or(0);
    let mut sf = 0u8;
    while sf < 15 && peak >= 1 << (u32::from(sf) + 16) {
        sf += 1;
    }
    sf
}

/// B.7.5: `((sample / scalefactor + 1.0) * levels) / 2.0`, floored, for a Q15 sample.
fn quantize(sample: i64, sf: u8, bits: u8) -> u32 {
    let levels = (1i64 << bits) - 1;
    let shift = u32::from(sf) + 16; // scalefactor = 2^(sf + 1) in Q15
    let q = ((sample + (1 << shift)) * levels) >> (shift + 1);
    q.clamp(0, levels) as u32
}
