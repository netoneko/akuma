//! What the encoder and decoder share: the bit allocation (A2DP 1.4 B.6.3, which B.7.4 makes
//! the encoder's too), the header CRC (B.6.1.1) and MSB-first bit packing (B.3.6).

use crate::config::{AllocationMethod, ChannelMode, Config, Subbands};
use crate::tables::{OFFSET4, OFFSET8};

/// Per channel, per subband: a scale factor or a bit count.
pub type PerSubband = [[u8; 8]; 2];

/// `bitneed[ch][sb]` for one channel (B.6.3.1/B.6.3.2, first step).
fn bitneed(config: &Config, scale_factors: &[u8; 8], out: &mut [i32; 8]) {
    let subbands = config.subbands.count();
    let fs = config.frequency.raw() as usize;
    for sb in 0..subbands {
        let sf = i32::from(scale_factors[sb]);
        out[sb] = match config.allocation {
            AllocationMethod::Snr => sf,
            AllocationMethod::Loudness if sf == 0 => -5,
            AllocationMethod::Loudness => {
                let offset = match config.subbands {
                    Subbands::Four => OFFSET4[fs][sb],
                    Subbands::Eight => OFFSET8[fs][sb],
                };
                let loudness = sf - i32::from(offset);
                if loudness > 0 { loudness / 2 } else { loudness }
            }
        };
    }
}

/// Fill `bits` from `scale_factors` for the channels `channels` share one bitpool: one channel
/// (mono, and each channel of dual channel) or both (stereo, joint stereo). The pseudo code of
/// B.6.3.1 and B.6.3.2 is one procedure over the subbands of the listed channels, walked
/// subband-major with the channels alternating, which is the order B.6.3.2's tail loops use.
fn allocate_over(config: &Config, channels: &[usize], scale_factors: &PerSubband, bits: &mut PerSubband) {
    let subbands = config.subbands.count();
    let bitpool = i32::from(config.bitpool);
    let mut need = [[0i32; 8]; 2];
    for &ch in channels {
        bitneed(config, &scale_factors[ch], &mut need[ch]);
    }

    let mut max_bitneed = 0;
    for &ch in channels {
        for sb in 0..subbands {
            max_bitneed = max_bitneed.max(need[ch][sb]);
        }
    }

    let mut bitcount = 0;
    let mut slicecount = 0;
    let mut bitslice = max_bitneed + 1;
    loop {
        bitslice -= 1;
        bitcount += slicecount;
        slicecount = 0;
        for &ch in channels {
            for sb in 0..subbands {
                let n = need[ch][sb];
                if n > bitslice + 1 && n < bitslice + 16 {
                    slicecount += 1;
                } else if n == bitslice + 1 {
                    slicecount += 2;
                }
            }
        }
        if bitcount + slicecount >= bitpool {
            break;
        }
    }
    if bitcount + slicecount == bitpool {
        bitcount += slicecount;
        bitslice -= 1;
    }

    for &ch in channels {
        for sb in 0..subbands {
            let n = need[ch][sb];
            bits[ch][sb] = if n < bitslice + 2 { 0 } else { (n - bitslice).min(16) as u8 };
        }
    }

    // The remaining bits, subband 0 first, channels alternating within a subband.
    let mut sb = 0;
    while bitcount < bitpool && sb < subbands {
        for &ch in channels {
            if bitcount >= bitpool {
                break;
            }
            let b = &mut bits[ch][sb];
            if (2..16).contains(b) {
                *b += 1;
                bitcount += 1;
            } else if need[ch][sb] == bitslice + 1 && bitpool > bitcount + 1 {
                *b = 2;
                bitcount += 2;
            }
        }
        sb += 1;
    }
    let mut sb = 0;
    while bitcount < bitpool && sb < subbands {
        for &ch in channels {
            if bitcount >= bitpool {
                break;
            }
            let b = &mut bits[ch][sb];
            if *b < 16 {
                *b += 1;
                bitcount += 1;
            }
        }
        sb += 1;
    }
}

/// The bit allocation of a frame from its scale factors.
pub fn allocate(config: &Config, scale_factors: &PerSubband, bits: &mut PerSubband) {
    *bits = [[0; 8]; 2];
    match config.channel_mode {
        ChannelMode::Mono => allocate_over(config, &[0], scale_factors, bits),
        ChannelMode::DualChannel => {
            allocate_over(config, &[0], scale_factors, bits);
            allocate_over(config, &[1], scale_factors, bits);
        }
        ChannelMode::Stereo | ChannelMode::JointStereo => allocate_over(config, &[0, 1], scale_factors, bits),
    }
}

/// CRC-8, `G(X) = X^8 + X^4 + X^3 + X^2 + 1`, initial state `$0F`, over the octets 1 and 2 of
/// the header and then the bits `[32, end_bit)` of `frame` (joins and scale factors).
pub fn crc(frame: &[u8], end_bit: usize) -> u8 {
    let mut crc: u8 = 0x0F;
    let mut feed = |bit: u8| {
        let top = (crc >> 7) ^ bit;
        crc <<= 1;
        if top != 0 {
            crc ^= 0x1D;
        }
    };
    for bit in (8..24).chain(32..end_bit) {
        feed((frame[bit / 8] >> (7 - bit % 8)) & 1);
    }
    crc
}

/// Writes fields MSB first into a zeroed buffer.
pub struct BitWriter<'a> {
    buf: &'a mut [u8],
    pub bit: usize,
}

impl<'a> BitWriter<'a> {
    pub fn new(buf: &'a mut [u8], bit: usize) -> Self {
        Self { buf, bit }
    }

    /// Append the low `n` bits of `value`, `n <= 16`.
    pub fn put(&mut self, value: u32, n: u32) {
        for i in (0..n).rev() {
            if (value >> i) & 1 != 0 {
                self.buf[self.bit / 8] |= 0x80 >> (self.bit % 8);
            }
            self.bit += 1;
        }
    }
}

/// Reads fields MSB first.
pub struct BitReader<'a> {
    buf: &'a [u8],
    pub bit: usize,
}

impl<'a> BitReader<'a> {
    pub fn new(buf: &'a [u8], bit: usize) -> Self {
        Self { buf, bit }
    }

    /// The next `n` bits, `n <= 16`. The caller has checked the frame is long enough.
    pub fn get(&mut self, n: u32) -> u32 {
        let mut value = 0;
        for _ in 0..n {
            value = (value << 1) | u32::from((self.buf[self.bit / 8] >> (7 - self.bit % 8)) & 1);
            self.bit += 1;
        }
        value
    }
}
