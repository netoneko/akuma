// SPDX-License-Identifier: BSD-2-Clause
//! The control protocol between the `bt` commands and `bt auto`.
//!
//! One request line per connection on the abstract Unix socket
//! [`SOCKET`]; the daemon answers with lines and ends with `ok` or
//! `error <why>`. `play` is the exception: after `ok` the client streams
//! signed 16-bit little-endian interleaved PCM in the format it named, until
//! it closes.

use crate::text::{Addr, parse_addr};

/// The abstract socket name (no leading NUL here; the caller adds it).
pub const SOCKET: &[u8] = b"akuma.bt";

/// A FIFO `bt auto` reads audio from when no `bt play` is running: raw s16le,
/// 44.1 kHz, stereo. Anything that can write a file can play on the
/// headphones: `mpv --ao=pcm --ao-pcm-file=/run/bt.pcm --ao-pcm-waveheader=no
/// --audio-samplerate=44100 --audio-channels=stereo --audio-format=s16`.
pub const PCM_FIFO: &str = "/run/bt.pcm";
/// The sound mixer's device: the service takes its output (the tap) while headphones
/// stream, so every program playing on `/dev/dsp` plays on them.
pub const DSP: &str = "/dev/dsp";
/// `akuma_oss::TAP`, `_IO('P', 0xa0)`: this open takes the mixed output.
pub const DSP_TAP: u64 = 0x50a0;
/// The tap's format: 48 kHz S16_LE stereo.
pub const DSP_RATE: u32 = 48_000;
/// The format of [`PCM_FIFO`].
pub const PCM_FIFO_RATE: u32 = 44_100;
pub const PCM_FIFO_CHANNELS: u8 = 2;
/// The FIFO's capacity, set with `F_SETPIPE_SZ` when the service opens it: about 93 ms of
/// [`PCM_FIFO_RATE`] stereo s16. A pipe's default 64 KiB is 0.37 s, and a player counts audio
/// as played once it is in the pipe, so after a seek that much old audio was still ahead.
pub const PCM_FIFO_BYTES: u64 = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request<'a> {
    /// The controller, the link, the stream.
    Status,
    /// Look for headphones for `secs` seconds (10..=60: the host never runs an
    /// inquiry shorter than T_GAP(100), 10.24 s), one line per device.
    Scan { secs: u8 },
    /// Connect to `addr` and pair, then save the bond under `name`.
    Pair { addr: Addr, name: &'a str },
    /// Connect to a bonded device (by address; the client resolves names).
    Connect { addr: Addr },
    /// Drop the link and stop reconnecting until `connect` or a restart.
    Disconnect,
    /// The bond files changed: read them again.
    Reload,
    /// Stream PCM: `rate` Hz, `channels` 1 or 2.
    Play { rate: u32, channels: u8 },
}

/// Parse one request line (without its newline).
pub fn parse(line: &str) -> Option<Request<'_>> {
    let mut w = line.split_ascii_whitespace();
    let r = match w.next()? {
        "status" => Request::Status,
        "scan" => {
            let secs = match w.next() {
                Some(s) => s.parse::<u8>().ok().filter(|s| (10..=60).contains(s))?,
                None => 10,
            };
            Request::Scan { secs }
        }
        "pair" => Request::Pair { addr: parse_addr(w.next()?)?, name: w.next()? },
        "connect" => Request::Connect { addr: parse_addr(w.next()?)? },
        "disconnect" => Request::Disconnect,
        "reload" => Request::Reload,
        "play" => {
            let rate = w.next()?.parse::<u32>().ok().filter(|r| (8_000..=96_000).contains(r))?;
            let channels = w.next()?.parse::<u8>().ok().filter(|c| matches!(c, 1 | 2))?;
            Request::Play { rate, channels }
        }
        _ => return None,
    };
    if w.next().is_some() {
        return None;
    }
    Some(r)
}

/// Is this reply line the last one?
pub fn is_final(line: &str) -> bool {
    line == "ok" || line.starts_with("error")
}
