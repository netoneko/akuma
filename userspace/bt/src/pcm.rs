// SPDX-License-Identifier: BSD-2-Clause
//! PCM in: WAV headers, and the conversion from what a client sends to what
//! the headphones negotiated (channel count, sample rate).

/// What a WAV file holds, and where its samples start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wav {
    pub rate: u32,
    pub channels: u8,
    /// Byte offset of the `data` chunk's payload.
    pub data_at: usize,
    /// Its length in bytes (clamped to what the header area said).
    pub data_len: u32,
}

/// Parse a RIFF/WAVE header from the file's first bytes. Only 16-bit PCM
/// (format 1, or `WAVE_FORMAT_EXTENSIBLE` carrying it) with 1 or 2 channels.
pub fn parse_wav(head: &[u8]) -> Result<Wav, &'static str> {
    if head.len() < 12 || &head[..4] != b"RIFF" || &head[8..12] != b"WAVE" {
        return Err("not a WAV file");
    }
    let mut at = 12;
    let mut fmt: Option<(u32, u8)> = None;
    while at + 8 <= head.len() {
        let id = &head[at..at + 4];
        let len = u32::from_le_bytes([head[at + 4], head[at + 5], head[at + 6], head[at + 7]]);
        let body = at + 8;
        if id == b"fmt " {
            let f = head.get(body..body + 16).ok_or("short fmt chunk")?;
            let format = u16::from_le_bytes([f[0], f[1]]);
            let channels = u16::from_le_bytes([f[2], f[3]]);
            let rate = u32::from_le_bytes([f[4], f[5], f[6], f[7]]);
            let bits = u16::from_le_bytes([f[14], f[15]]);
            if format != 1 && format != 0xfffe {
                return Err("not PCM");
            }
            if bits != 16 {
                return Err("not 16-bit");
            }
            if channels != 1 && channels != 2 {
                return Err("not mono or stereo");
            }
            fmt = Some((rate, channels as u8));
        } else if id == b"data" {
            let (rate, channels) = fmt.ok_or("data before fmt")?;
            return Ok(Wav { rate, channels, data_at: body, data_len: len });
        }
        at = body.checked_add(len as usize + (len as usize & 1)).ok_or("bad chunk")?;
    }
    Err("no data chunk in the first bytes")
}

/// Streaming conversion of interleaved s16 from `(in_rate, in_ch)` to
/// `(out_rate, out_ch)`: channels are duplicated or averaged, and the rate is
/// changed by linear interpolation. Good enough for a headset, and it keeps no
/// buffer beyond one input frame.
#[derive(Clone, Debug)]
pub struct Convert {
    in_rate: u32,
    in_ch: u8,
    out_rate: u32,
    out_ch: u8,
    /// Position of the next output frame between `prev` and `cur`, in
    /// 1/out_rate units of an input frame (0..out_rate).
    phase: u32,
    prev: [i16; 2],
    cur: [i16; 2],
    primed: bool,
}

impl Convert {
    pub const fn new(in_rate: u32, in_ch: u8, out_rate: u32, out_ch: u8) -> Self {
        Self { in_rate, in_ch, out_rate, out_ch, phase: 0, prev: [0; 2], cur: [0; 2], primed: false }
    }

    pub const fn out_channels(&self) -> u8 {
        self.out_ch
    }

    /// Convert whole input frames from `input` (bytes, s16le) into `out`.
    /// Returns `(input bytes used, output samples written)`; a trailing
    /// partial frame is left for the next call.
    pub fn run(&mut self, input: &[u8], out: &mut [i16]) -> (usize, usize) {
        let in_frame = 2 * self.in_ch as usize;
        let oc = self.out_ch as usize;
        let mut used = 0;
        let mut n = 0;
        loop {
            // Emit every output frame that falls between prev and cur.
            while self.primed && self.phase < self.out_rate {
                if n + oc > out.len() {
                    return (used, n);
                }
                for c in 0..oc {
                    let a = i64::from(self.prev[c]);
                    let b = i64::from(self.cur[c]);
                    let v = a + (b - a) * i64::from(self.phase) / i64::from(self.out_rate);
                    out[n + c] = v as i16;
                }
                n += oc;
                self.phase += self.in_rate;
            }
            if used + in_frame > input.len() {
                return (used, n);
            }
            let f = &input[used..used + in_frame];
            let l = i16::from_le_bytes([f[0], f[1]]);
            let r = if self.in_ch == 2 { i16::from_le_bytes([f[2], f[3]]) } else { l };
            let frame = if oc == 2 { [l, r] } else { [((i32::from(l) + i32::from(r)) / 2) as i16, 0] };
            used += in_frame;
            if self.primed {
                self.prev = self.cur;
                self.phase = self.phase.saturating_sub(self.out_rate);
            } else {
                // The first frame only anchors the interpolation.
                self.prev = frame;
                self.primed = true;
                self.phase = self.out_rate;
            }
            self.cur = frame;
        }
    }
}
