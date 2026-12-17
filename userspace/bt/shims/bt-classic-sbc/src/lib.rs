//! `akuma-sbc` under bt-classic-sbc's name and module paths, for bt-classic-a2dp.
#![no_std]
#![forbid(unsafe_code)]

pub use akuma_sbc::*;

/// bt-classic-a2dp names `bt_classic_sbc::capabilities::{MEDIA_TYPE_AUDIO, CODEC_TYPE_SBC}`.
pub mod capabilities {
    pub use akuma_sbc::capabilities::*;
}
