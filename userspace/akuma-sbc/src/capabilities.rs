//! The SBC Media Codec capability (AVDTP Media Codec service capability carrying A2DP 1.4
//! Section 4.3.2's four octets), and how a source picks one configuration from it.

use crate::config::{
    AllocationMethod, BitpoolPolicy, Blocks, ChannelMode, Config, MAX_BITPOOL, MIN_BITPOOL, Preferences,
    SamplingFrequency, Subbands,
};
use crate::Error;

/// Octets in an SBC Media Codec capability: media type, codec type, and Figure 4.1's four.
pub const CAPABILITY_LEN: usize = 6;
/// The media-type octet of audio (the type in its upper nibble).
pub const MEDIA_TYPE_AUDIO: u8 = 0x00;
/// The codec type of SBC.
pub const CODEC_TYPE_SBC: u8 = 0x00;

/// The largest bitpool the capability octets can state (Section 4.3.2.6).
const BITPOOL_CEILING: u8 = 250;

/// The SBC capability: each field a mask of the values allowed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capabilities {
    /// Sampling-frequency mask (`0xF0`).
    pub sampling_frequencies: u8,
    /// Channel-mode mask (`0x0F`).
    pub channel_modes: u8,
    /// Block-length mask (`0xF0`).
    pub blocks: u8,
    /// Subband mask (`0x0C`).
    pub subbands: u8,
    /// Allocation-method mask (`0x03`).
    pub allocation_methods: u8,
    /// Minimum bitpool.
    pub min_bitpool: u8,
    /// Maximum bitpool.
    pub max_bitpool: u8,
}

impl Capabilities {
    /// What this encoder offers a sink: 44.1 and 48 kHz (the frequencies every sink decodes),
    /// every channel mode, block length, subband count and allocation, bitpool 2 to 53.
    #[must_use]
    pub const fn a2dp_mandatory() -> Self {
        Self {
            sampling_frequencies: 0x30,
            channel_modes: 0x0F,
            blocks: 0xF0,
            subbands: 0x0C,
            allocation_methods: 0x03,
            min_bitpool: MIN_BITPOOL,
            max_bitpool: MAX_BITPOOL,
        }
    }

    /// The capability that states exactly `config` (one bit per field, as SET_CONFIGURATION
    /// requires), with the bitpool range `[config.bitpool, config.bitpool]`.
    #[must_use]
    pub const fn from_config(config: Config) -> Self {
        Self {
            sampling_frequencies: config.frequency.mask(),
            channel_modes: config.channel_mode.mask(),
            blocks: config.blocks.mask(),
            subbands: config.subbands.mask(),
            allocation_methods: config.allocation.mask(),
            min_bitpool: config.bitpool,
            max_bitpool: config.bitpool,
        }
    }

    /// Parse the six capability octets. Reserved bits are ignored.
    ///
    /// # Errors
    /// [`Error::Truncated`] for the wrong length, [`Error::InvalidParameter`] when the media or
    /// codec type is not audio/SBC, and [`Capabilities::validate`]'s errors.
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() != CAPABILITY_LEN {
            return Err(Error::Truncated);
        }
        if bytes[0] >> 4 != MEDIA_TYPE_AUDIO >> 4 || bytes[1] != CODEC_TYPE_SBC {
            return Err(Error::InvalidParameter);
        }
        let capabilities = Self {
            sampling_frequencies: bytes[2] & 0xF0,
            channel_modes: bytes[2] & 0x0F,
            blocks: bytes[3] & 0xF0,
            subbands: bytes[3] & 0x0C,
            allocation_methods: bytes[3] & 0x03,
            min_bitpool: bytes[4],
            max_bitpool: bytes[5],
        };
        capabilities.validate()?;
        Ok(capabilities)
    }

    /// Write the six capability octets into `out`, returning their count.
    ///
    /// # Errors
    /// [`Error::BufferTooSmall`] when `out` is shorter than [`CAPABILITY_LEN`].
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, Error> {
        let out = out.get_mut(..CAPABILITY_LEN).ok_or(Error::BufferTooSmall)?;
        out.copy_from_slice(&[
            MEDIA_TYPE_AUDIO,
            CODEC_TYPE_SBC,
            self.sampling_frequencies | self.channel_modes,
            self.blocks | self.subbands | self.allocation_methods,
            self.min_bitpool,
            self.max_bitpool,
        ]);
        Ok(CAPABILITY_LEN)
    }

    /// Every field allows at least one value inside its bits, and the bitpool range is a range
    /// within `[2, 250]`.
    ///
    /// # Errors
    /// [`Error::InvalidParameter`] otherwise.
    pub fn validate(&self) -> Result<(), Error> {
        let fields = [
            (self.sampling_frequencies, 0xF0),
            (self.channel_modes, 0x0F),
            (self.blocks, 0xF0),
            (self.subbands, 0x0C),
            (self.allocation_methods, 0x03),
        ];
        let masks_ok = fields.iter().all(|&(value, bits)| value != 0 && value & !bits == 0);
        if !masks_ok
            || self.min_bitpool < MIN_BITPOOL
            || self.max_bitpool > BITPOOL_CEILING
            || self.min_bitpool > self.max_bitpool
        {
            return Err(Error::InvalidParameter);
        }
        Ok(())
    }

    /// What both sides allow.
    ///
    /// # Errors
    /// [`Error::NoCommonConfiguration`] when a field or the bitpool range has nothing in common.
    pub fn intersect(&self, other: &Self) -> Result<Self, Error> {
        let capabilities = Self {
            sampling_frequencies: self.sampling_frequencies & other.sampling_frequencies,
            channel_modes: self.channel_modes & other.channel_modes,
            blocks: self.blocks & other.blocks,
            subbands: self.subbands & other.subbands,
            allocation_methods: self.allocation_methods & other.allocation_methods,
            min_bitpool: self.min_bitpool.max(other.min_bitpool),
            max_bitpool: self.max_bitpool.min(other.max_bitpool),
        };
        capabilities.validate().map_err(|_| Error::NoCommonConfiguration)?;
        Ok(capabilities)
    }

    /// One configuration these capabilities allow: each preference where it is allowed,
    /// otherwise the highest-quality value that is, and a bitpool by the preference's policy
    /// within the allowed range capped at [`MAX_BITPOOL`] and the header's limit.
    ///
    /// # Errors
    /// [`Error::NoCommonConfiguration`] when a field allows nothing this codec makes, and the
    /// policy's errors.
    pub fn select(&self, preferences: &Preferences) -> Result<Config, Error> {
        const FREQUENCIES: [SamplingFrequency; 4] = [
            SamplingFrequency::Hz48000,
            SamplingFrequency::Hz44100,
            SamplingFrequency::Hz32000,
            SamplingFrequency::Hz16000,
        ];
        const MODES: [ChannelMode; 4] =
            [ChannelMode::JointStereo, ChannelMode::Stereo, ChannelMode::DualChannel, ChannelMode::Mono];
        const BLOCKS: [Blocks; 4] = [Blocks::Sixteen, Blocks::Twelve, Blocks::Eight, Blocks::Four];
        const SUBBANDS: [Subbands; 2] = [Subbands::Eight, Subbands::Four];
        const ALLOCATIONS: [AllocationMethod; 2] = [AllocationMethod::Loudness, AllocationMethod::Snr];

        fn pick<T: Copy>(mask: u8, preferred: T, order: &[T], bit: fn(T) -> u8) -> Result<T, Error> {
            if mask & bit(preferred) != 0 {
                return Ok(preferred);
            }
            order.iter().copied().find(|&v| mask & bit(v) != 0).ok_or(Error::NoCommonConfiguration)
        }

        let mut config = Config {
            frequency: pick(self.sampling_frequencies, preferences.frequency, &FREQUENCIES, SamplingFrequency::mask)?,
            channel_mode: pick(self.channel_modes, preferences.channel_mode, &MODES, ChannelMode::mask)?,
            blocks: pick(self.blocks, preferences.blocks, &BLOCKS, Blocks::mask)?,
            subbands: pick(self.subbands, preferences.subbands, &SUBBANDS, Subbands::mask)?,
            allocation: pick(self.allocation_methods, preferences.allocation, &ALLOCATIONS, AllocationMethod::mask)?,
            bitpool: MIN_BITPOOL,
        };
        let limit = Config::bitpool_limit(config.channel_mode, config.subbands).min(MAX_BITPOOL as usize) as u8;
        let min = self.min_bitpool.max(MIN_BITPOOL);
        let max = self.max_bitpool.min(limit);
        if min > max {
            return Err(Error::NoCommonConfiguration);
        }
        config.bitpool = preferences.bitpool.choose(config, min, max)?;
        Ok(config)
    }
}

/// [`BitpoolPolicy::choose`] as a free function.
///
/// # Errors
/// As [`BitpoolPolicy::choose`].
pub fn choose_bitpool(config: Config, min: u8, max: u8, policy: BitpoolPolicy) -> Result<u8, Error> {
    policy.choose(config, min, max)
}
