//! The parameters of an SBC stream: the frame header's fields (A2DP 1.4 Appendix B.5.1), their
//! A2DP capability bits (A2DP 1.4 Section 4.3.2) and the frame-length arithmetic (B.9).

use crate::Error;

/// Blocks per frame (`nrof_blocks`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Blocks {
    /// 4 blocks.
    Four,
    /// 8 blocks.
    Eight,
    /// 12 blocks.
    Twelve,
    /// 16 blocks.
    Sixteen,
}

impl Blocks {
    /// Every value, ascending.
    pub const ALL: [Self; 4] = [Self::Four, Self::Eight, Self::Twelve, Self::Sixteen];

    /// The number of blocks.
    #[must_use]
    pub const fn count(self) -> usize {
        match self {
            Self::Four => 4,
            Self::Eight => 8,
            Self::Twelve => 12,
            Self::Sixteen => 16,
        }
    }

    /// The 2-bit header code (Table 8.17).
    #[must_use]
    pub const fn raw(self) -> u8 {
        match self {
            Self::Four => 0,
            Self::Eight => 1,
            Self::Twelve => 2,
            Self::Sixteen => 3,
        }
    }

    /// The capability bit in octet 1 (Table 4.4).
    #[must_use]
    pub const fn mask(self) -> u8 {
        0x80 >> self.raw()
    }

    /// The value of a header code.
    #[must_use]
    pub const fn from_raw(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Four),
            1 => Some(Self::Eight),
            2 => Some(Self::Twelve),
            3 => Some(Self::Sixteen),
            _ => None,
        }
    }
}

/// Subbands (`nrof_subbands`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Subbands {
    /// 4 subbands.
    Four,
    /// 8 subbands.
    Eight,
}

impl Subbands {
    /// Every value, ascending.
    pub const ALL: [Self; 2] = [Self::Four, Self::Eight];

    /// The number of subbands.
    #[must_use]
    pub const fn count(self) -> usize {
        match self {
            Self::Four => 4,
            Self::Eight => 8,
        }
    }

    /// The 1-bit header code (Table 8.20).
    #[must_use]
    pub const fn raw(self) -> u8 {
        match self {
            Self::Four => 0,
            Self::Eight => 1,
        }
    }

    /// The capability bit in octet 1 (Table 4.5).
    #[must_use]
    pub const fn mask(self) -> u8 {
        match self {
            Self::Four => 0x08,
            Self::Eight => 0x04,
        }
    }

    /// The value of a header code (its low bit).
    #[must_use]
    pub const fn from_raw(raw: u8) -> Self {
        if raw & 1 == 0 { Self::Four } else { Self::Eight }
    }
}

/// Sampling frequency.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SamplingFrequency {
    /// 16 kHz.
    Hz16000,
    /// 32 kHz.
    Hz32000,
    /// 44.1 kHz.
    Hz44100,
    /// 48 kHz.
    Hz48000,
}

impl SamplingFrequency {
    /// Every value, ascending.
    pub const ALL: [Self; 4] = [Self::Hz16000, Self::Hz32000, Self::Hz44100, Self::Hz48000];

    /// The frequency in hertz.
    #[must_use]
    pub const fn hertz(self) -> u32 {
        match self {
            Self::Hz16000 => 16_000,
            Self::Hz32000 => 32_000,
            Self::Hz44100 => 44_100,
            Self::Hz48000 => 48_000,
        }
    }

    /// The 2-bit header code (Table 8.16).
    #[must_use]
    pub const fn raw(self) -> u8 {
        match self {
            Self::Hz16000 => 0,
            Self::Hz32000 => 1,
            Self::Hz44100 => 2,
            Self::Hz48000 => 3,
        }
    }

    /// The capability bit in octet 0 (Table 4.2).
    #[must_use]
    pub const fn mask(self) -> u8 {
        0x80 >> self.raw()
    }

    /// The value of a header code.
    #[must_use]
    pub const fn from_raw(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Hz16000),
            1 => Some(Self::Hz32000),
            2 => Some(Self::Hz44100),
            3 => Some(Self::Hz48000),
            _ => None,
        }
    }
}

/// Channel mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ChannelMode {
    /// One channel.
    Mono,
    /// Two channels, each with its own bitpool.
    DualChannel,
    /// Two channels sharing one bitpool.
    Stereo,
    /// Two channels sharing one bitpool, each subband optionally sent as sum and difference.
    JointStereo,
}

impl ChannelMode {
    /// Every value, in header-code order.
    pub const ALL: [Self; 4] = [Self::Mono, Self::DualChannel, Self::Stereo, Self::JointStereo];

    /// `nrof_channels`.
    #[must_use]
    pub const fn channels(self) -> usize {
        match self {
            Self::Mono => 1,
            _ => 2,
        }
    }

    /// The 2-bit header code (Table 8.18).
    #[must_use]
    pub const fn raw(self) -> u8 {
        match self {
            Self::Mono => 0,
            Self::DualChannel => 1,
            Self::Stereo => 2,
            Self::JointStereo => 3,
        }
    }

    /// The capability bit in octet 0 (Table 4.3).
    #[must_use]
    pub const fn mask(self) -> u8 {
        0x08 >> self.raw()
    }

    /// The value of a header code.
    #[must_use]
    pub const fn from_raw(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Mono),
            1 => Some(Self::DualChannel),
            2 => Some(Self::Stereo),
            3 => Some(Self::JointStereo),
            _ => None,
        }
    }
}

/// Bit-allocation method.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AllocationMethod {
    /// Bitneed is the scale factor.
    Snr,
    /// Bitneed is the scale factor weighted by the offset tables.
    Loudness,
}

impl AllocationMethod {
    /// Every value, preferred first.
    pub const ALL: [Self; 2] = [Self::Loudness, Self::Snr];

    /// The 1-bit header code (Table 8.19).
    #[must_use]
    pub const fn raw(self) -> u8 {
        match self {
            Self::Loudness => 0,
            Self::Snr => 1,
        }
    }

    /// The capability bit in octet 1 (Table 4.6).
    #[must_use]
    pub const fn mask(self) -> u8 {
        match self {
            Self::Snr => 0x02,
            Self::Loudness => 0x01,
        }
    }

    /// The value of a header code (its low bit).
    #[must_use]
    pub const fn from_raw(raw: u8) -> Self {
        if raw & 1 == 0 { Self::Loudness } else { Self::Snr }
    }
}

/// The smallest bitpool an A2DP sink must accept (A2DP 1.4 Section 4.3.2.6).
pub const MIN_BITPOOL: u8 = 2;
/// The largest bitpool this codec produces: Table 4.7's high-quality joint-stereo point.
pub const MAX_BITPOOL: u8 = 53;
/// The bitpool of HFP's wideband speech configuration.
pub const MSBC_BITPOOL: u8 = 26;
/// The frame header's syncword (B.5.1).
pub const SBC_SYNC_WORD: u8 = 0x9C;
/// The syncword of an mSBC frame.
pub const MSBC_SYNC_WORD: u8 = 0xAD;
/// The longest frame a [`Config`] that validates can make: dual channel, 8 subbands, 16 blocks,
/// bitpool [`MAX_BITPOOL`].
pub const MAX_FRAME_LEN: usize = 224;
/// The most interleaved PCM samples in one frame: 16 blocks of 8 subbands, two channels.
pub const MAX_PCM_SAMPLES: usize = 256;

/// One SBC stream configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    /// Sampling frequency.
    pub frequency: SamplingFrequency,
    /// Channel mode.
    pub channel_mode: ChannelMode,
    /// Number of blocks.
    pub blocks: Blocks,
    /// Number of subbands.
    pub subbands: Subbands,
    /// Bit-allocation method.
    pub allocation: AllocationMethod,
    /// Bitpool value.
    pub bitpool: u8,
}

impl Config {
    /// The largest bitpool the header allows in `mode` with `subbands` (B.5.1).
    #[must_use]
    pub const fn bitpool_limit(mode: ChannelMode, subbands: Subbands) -> usize {
        match mode {
            ChannelMode::Mono | ChannelMode::DualChannel => 16 * subbands.count(),
            ChannelMode::Stereo | ChannelMode::JointStereo => 32 * subbands.count(),
        }
    }

    /// The bitpool lies in `[MIN_BITPOOL, MAX_BITPOOL]` and within the header's limit.
    ///
    /// # Errors
    /// [`Error::InvalidParameter`] otherwise.
    pub fn validate(&self) -> Result<(), Error> {
        let bitpool = self.bitpool as usize;
        if self.bitpool < MIN_BITPOOL
            || self.bitpool > MAX_BITPOOL
            || bitpool > Self::bitpool_limit(self.channel_mode, self.subbands)
        {
            return Err(Error::InvalidParameter);
        }
        Ok(())
    }

    /// `nrof_channels`.
    #[must_use]
    pub const fn channels(&self) -> usize {
        self.channel_mode.channels()
    }

    /// The mode is joint stereo.
    #[must_use]
    pub const fn is_joint_stereo(&self) -> bool {
        matches!(self.channel_mode, ChannelMode::JointStereo)
    }

    /// The mode is dual channel.
    #[must_use]
    pub const fn is_dual_channel(&self) -> bool {
        matches!(self.channel_mode, ChannelMode::DualChannel)
    }

    /// Interleaved PCM samples in one frame, all channels.
    #[must_use]
    pub const fn pcm_samples(&self) -> usize {
        self.pcm_frames() * self.channels()
    }

    /// PCM sample frames (one sample per channel) in one frame.
    #[must_use]
    pub const fn pcm_frames(&self) -> usize {
        self.blocks.count() * self.subbands.count()
    }

    /// The frame length in bytes at this configuration's bitpool.
    #[must_use]
    pub const fn frame_len(&self) -> usize {
        self.frame_len_for(self.bitpool)
    }

    /// The frame length in bytes at `bitpool` (B.9), padding included.
    #[must_use]
    pub const fn frame_len_for(&self, bitpool: u8) -> usize {
        let subbands = self.subbands.count();
        let blocks = self.blocks.count();
        let channels = self.channels();
        let bitpool = bitpool as usize;
        let samples_bits = match self.channel_mode {
            ChannelMode::Mono | ChannelMode::DualChannel => blocks * channels * bitpool,
            ChannelMode::Stereo => blocks * bitpool,
            ChannelMode::JointStereo => subbands + blocks * bitpool,
        };
        4 + (4 * subbands * channels) / 8 + samples_bits.div_ceil(8)
    }

    /// The bit rate in bits per second at `bitpool` (B.9).
    #[must_use]
    pub const fn bit_rate_for(&self, bitpool: u8) -> u32 {
        let bits = 8 * self.frame_len_for(bitpool) as u64 * self.frequency.hertz() as u64;
        (bits / self.pcm_frames() as u64) as u32
    }

    /// The header's second octet: frequency, blocks, channel mode, allocation, subbands.
    #[must_use]
    pub const fn header_octet(&self) -> u8 {
        (self.frequency.raw() << 6)
            | (self.blocks.raw() << 4)
            | (self.channel_mode.raw() << 2)
            | (self.allocation.raw() << 1)
            | self.subbands.raw()
    }

    /// The header's third octet.
    #[must_use]
    pub const fn header_bitpool(&self) -> u8 {
        self.bitpool
    }

    /// The configuration a header's second and third octets state, before validation.
    #[must_use]
    pub const fn from_header(octet: u8, bitpool: u8) -> Self {
        let Some(frequency) = SamplingFrequency::from_raw(octet >> 6) else { unreachable!() };
        let Some(blocks) = Blocks::from_raw((octet >> 4) & 3) else { unreachable!() };
        let Some(channel_mode) = ChannelMode::from_raw((octet >> 2) & 3) else { unreachable!() };
        Self {
            frequency,
            channel_mode,
            blocks,
            subbands: Subbands::from_raw(octet),
            allocation: AllocationMethod::from_raw(octet >> 1),
            bitpool,
        }
    }
}

/// What a source prefers when the sink offers a choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preferences {
    /// Preferred sampling frequency.
    pub frequency: SamplingFrequency,
    /// Preferred channel mode.
    pub channel_mode: ChannelMode,
    /// Preferred block length.
    pub blocks: Blocks,
    /// Preferred subband count.
    pub subbands: Subbands,
    /// Preferred allocation method.
    pub allocation: AllocationMethod,
    /// Bitpool selection policy.
    pub bitpool: BitpoolPolicy,
}

impl Default for Preferences {
    /// Table 4.7's high-quality joint-stereo setting.
    fn default() -> Self {
        Self {
            frequency: SamplingFrequency::Hz44100,
            channel_mode: ChannelMode::JointStereo,
            blocks: Blocks::Sixteen,
            subbands: Subbands::Eight,
            allocation: AllocationMethod::Loudness,
            bitpool: BitpoolPolicy::TargetBitrate(328_000),
        }
    }
}

/// How to pick a bitpool from a negotiated range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BitpoolPolicy {
    /// The largest bitpool whose bit rate does not exceed this many bits per second.
    TargetBitrate(u32),
    /// The largest bitpool whose frame fits in this many bytes.
    MaxPacketBytes(u16),
    /// Exactly this bitpool, which must lie inside the range.
    Fixed(u8),
}

impl BitpoolPolicy {
    /// A bitpool for `config` within `[min, max]`.
    ///
    /// A budget that cannot carry even `min` yields `min`: the stream still runs, at the lowest
    /// quality the sink accepts.
    ///
    /// # Errors
    /// [`Error::InvalidParameter`] for a range outside `[MIN_BITPOOL, MAX_BITPOOL]` or reversed,
    /// [`Error::UnsupportedConfiguration`] for a `Fixed` value outside it.
    pub const fn choose(self, config: Config, min: u8, max: u8) -> Result<u8, Error> {
        if min < MIN_BITPOOL || max > MAX_BITPOOL || min > max {
            return Err(Error::InvalidParameter);
        }
        if let Self::Fixed(value) = self {
            return if value < min || value > max { Err(Error::UnsupportedConfiguration) } else { Ok(value) };
        }
        let mut best = min;
        let mut bitpool = min;
        while bitpool <= max {
            let fits = match self {
                Self::TargetBitrate(rate) => config.bit_rate_for(bitpool) <= rate,
                Self::MaxPacketBytes(bytes) => config.frame_len_for(bitpool) <= bytes as usize,
                Self::Fixed(_) => false,
            };
            if fits {
                best = bitpool;
            }
            bitpool += 1;
        }
        Ok(best)
    }
}
