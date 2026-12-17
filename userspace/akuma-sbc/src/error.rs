//! Codec errors.

use core::fmt;

/// What went wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// A parameter is out of range.
    InvalidParameter,
    /// A valid configuration this codec does not make.
    UnsupportedConfiguration,
    /// Two capabilities share no configuration.
    NoCommonConfiguration,
    /// The output buffer is too small.
    BufferTooSmall,
    /// The input ends inside a frame or capability.
    Truncated,
    /// A frame does not start with the syncword.
    BadSyncWord,
    /// A frame header states an impossible configuration.
    InvalidHeader,
    /// A frame's CRC does not match.
    BadCrc,
    /// The PCM input is not exactly one frame's worth.
    InvalidSampleCount,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidParameter => "SBC parameter out of range",
            Self::UnsupportedConfiguration => "SBC configuration not supported",
            Self::NoCommonConfiguration => "no common SBC configuration",
            Self::BufferTooSmall => "buffer too small for an SBC frame",
            Self::Truncated => "truncated SBC data",
            Self::BadSyncWord => "SBC frame without syncword",
            Self::InvalidHeader => "invalid SBC frame header",
            Self::BadCrc => "SBC frame CRC mismatch",
            Self::InvalidSampleCount => "PCM length is not one SBC frame",
        })
    }
}

impl core::error::Error for Error {}
