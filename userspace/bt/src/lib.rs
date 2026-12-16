// SPDX-License-Identifier: BSD-2-Clause
//! `bt` — Akuma's Bluetooth headphones manager, the library half.
//!
//! Everything here is pure and host-tested: the session over bt-classic-rs
//! ([`headset`]), bond files ([`bond`]), the control protocol between the
//! commands and `bt auto` ([`ctl`]), PCM input ([`pcm`]) and text ([`text`]).
//! `main.rs` adds the I/O: the HCI socket, the control socket, the files.

#![no_std]

extern crate alloc;
#[cfg(test)]
extern crate std;

pub mod bond;
pub mod ctl;
pub mod headset;
pub mod pcm;
pub mod text;

#[cfg(test)]
mod air;
#[cfg(test)]
mod sim;
#[cfg(test)]
mod tests;
