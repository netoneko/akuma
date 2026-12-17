//! `akuma-sbc`: the SBC audio codec of A2DP, written from the Bluetooth SIG's A2DP 1.4
//! specification, Appendix B (the SBC specification) and Section 4.3 (its codec capability).
//!
//! It stands in for `bt-classic-sbc`: the workspace's `[patch.crates-io]` gives that name to a
//! shim that re-exports this crate (`userspace/bt/shims/bt-classic-sbc`), so `bt-classic-a2dp`
//! builds against it unchanged. That is why the public surface (names, fields, the `capabilities`
//! module path) is `bt-classic-sbc`'s, and why it stops there: no mSBC, which A2DP does not use. Replacing the rest of bt-classic layer by layer keeps
//! the same rule: `docs/archive/AKUMA_BLUETOOTH.md`.
//!
//! Fixed point, no allocation, no `unsafe`. The encoder is what `bt` streams to headphones with;
//! the decoder exists for tests and for `bt-classic-a2dp`'s sink.
#![no_std]
#![forbid(unsafe_code)]
#![deny(missing_docs)]
// The DSP and allocation loops index `[blk][ch][sb]` the way the specification's pseudo code does,
// which is what makes them checkable against it line by line.
#![allow(clippy::needless_range_loop)]

#[cfg(test)]
extern crate std;

pub mod capabilities;
pub mod config;
mod cosines;
pub mod decoder;
pub mod encoder;
mod error;
mod frame;
mod tables;

#[cfg(test)]
mod tests;

pub use capabilities::{CAPABILITY_LEN, Capabilities, choose_bitpool};
pub use config::{
    AllocationMethod, BitpoolPolicy, Blocks, ChannelMode, Config, MAX_BITPOOL, MAX_FRAME_LEN, MAX_PCM_SAMPLES,
    MIN_BITPOOL, MSBC_BITPOOL, MSBC_SYNC_WORD, Preferences, SBC_SYNC_WORD, SamplingFrequency, Subbands,
};
pub use decoder::{DecodedFrame, Decoder};
pub use encoder::Encoder;
pub use error::Error;
