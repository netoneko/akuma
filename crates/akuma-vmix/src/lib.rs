//! Software playback mixing, from the OSS specification and general DSP arithmetic.
//! No locks, allocation or device access. Output is always 48 kHz S16_LE stereo.
#![no_std]
#![forbid(unsafe_code)]

pub use akuma_hda::stream::SampleFormat;
use akuma_oss::{Geometry, Playback};

pub const CHANNELS: usize = 8;
pub const RING_BYTES: usize = 32768;
pub const RATE: u32 = 48000;
pub const QUANTUM: usize = 256;

/// A channel belongs to an open file description; dup/fork share it.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent OSS lifecycle flags"
)]
pub struct Channel {
    ring: [u8; RING_BYTES],
    head: usize,
    len: usize,
    phase: u32,
    pub accounting: Playback,
    pub rate: u32,
    pub format: SampleFormat,
    pub channels: u8,
    pub enabled: bool,
    pub started: bool,
    pub triggered: bool,
    pub fragment_set: bool,
    pub draining: bool,
    /// Last output frame containing this channel (exclusive hardware timeline).
    pub tail: u64,
    pub volume: [u8; 2],
    pub refs: u32,
    pub generation: u64,
    pub epoch: u64,
}
impl Channel {
    #[must_use]
    #[allow(
        clippy::large_stack_arrays,
        reason = "const initializer for static channel rings; host tests use thread stacks"
    )]
    pub const fn new() -> Self {
        Self {
            ring: [0; RING_BYTES],
            head: 0,
            len: 0,
            phase: 0,
            accounting: Playback::new(Geometry {
                fragment: 4096,
                fragments: 8,
            }),
            rate: RATE,
            format: SampleFormat::S16,
            channels: 2,
            enabled: true,
            started: false,
            triggered: false,
            fragment_set: false,
            draining: false,
            tail: 0,
            volume: [100; 2],
            refs: 0,
            generation: 0,
            epoch: 0,
        }
    }
    #[must_use]
    pub fn frame_bytes(&self) -> usize {
        self.format.bytes() * usize::from(self.channels)
    }
    #[must_use]
    pub fn queued(&self) -> usize {
        self.len
    }
    pub fn reset(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.head = 0;
        self.len = 0;
        self.phase = 0;
        self.accounting = Playback::new(self.accounting.geometry);
        self.enabled = true;
        self.started = false;
        self.triggered = false;
        self.draining = false;
        self.tail = 0;
    }
    pub fn write(&mut self, data: &[u8]) -> usize {
        if self.draining {
            return 0;
        }
        let n = data.len().min(self.accounting.free() as usize);
        let end = (self.head + self.len) % RING_BYTES;
        let first = n.min(RING_BYTES - end);
        self.ring[end..end + first].copy_from_slice(&data[..first]);
        self.ring[..n - first].copy_from_slice(&data[first..n]);
        self.len += n;
        self.accounting.accept(n as u32);
        self.started |= n != 0;
        n
    }
    #[must_use]
    pub fn can_write(&self) -> bool {
        !self.draining && self.accounting.free() >= self.accounting.geometry.fragment
    }
    pub fn begin_drain(&mut self) {
        self.enabled = true;
        self.triggered = true;
        self.draining = true;
    }
    /// Queued application bytes plus the hardware distance to this channel's tail.
    /// GETOPTR deliberately counts mixer consumption, while this includes DMA latency.
    #[must_use]
    pub fn delay(&self, hardware_played: u64, mix_end: u64) -> u32 {
        // Unmixed data will follow the entire currently rendered hardware queue,
        // even when this is a newly joined channel whose own tail is still zero.
        let tail = if self.enabled && self.len != 0 {
            self.tail.max(mix_end)
        } else {
            self.tail
        };
        let frames = tail.saturating_sub(hardware_played);
        let bytes =
            (frames * u64::from(self.rate)).div_ceil(u64::from(RATE)) * self.frame_bytes() as u64;
        u64::from(self.accounting.delay())
            .saturating_add(bytes)
            .min(i32::MAX as u64) as u32
    }
    fn byte(&self, offset: usize) -> u8 {
        if offset < self.len {
            self.ring[(self.head + offset) % RING_BYTES]
        } else if self.format == SampleFormat::U8 {
            128
        } else {
            0
        }
    }
    fn sample(&self, frame: usize, side: usize) -> i32 {
        let side = if self.channels == 1 { 0 } else { side };
        let off = frame * self.frame_bytes() + side * self.format.bytes();
        // Reuse akuma-hda's specified layouts (S24 is low 24 bits of a word).
        match self.format {
            SampleFormat::U8 => (i32::from(self.byte(off)) - 128) << 8,
            SampleFormat::S16 => {
                i32::from(i16::from_le_bytes([self.byte(off), self.byte(off + 1)]))
            }
            SampleFormat::S24 => {
                i32::from(i16::from_le_bytes([self.byte(off + 1), self.byte(off + 2)]))
            }
            SampleFormat::S32 => {
                i32::from(i16::from_le_bytes([self.byte(off + 2), self.byte(off + 3)]))
            }
        }
    }
    fn next(&mut self) -> Option<[i32; 2]> {
        if !self.enabled || self.len == 0 {
            return None;
        }
        if !self.triggered {
            if self.len < self.accounting.geometry.fragment as usize {
                return None;
            }
            self.triggered = true;
        }
        let frame = self.frame_bytes();
        let advance = (self.phase + self.rate) / RATE;
        let lookahead = if self.phase == 0 { 1 } else { 2 };
        if !self.draining && self.len / frame < lookahead.max(advance as usize) {
            return None;
        }
        let mut out = [0; 2];
        for (side, sample) in out.iter_mut().enumerate() {
            let a = self.sample(0, side);
            // During drain, extend the final complete (or silence-padded partial)
            // frame, rather than interpolating toward a fictitious zero sample.
            let b = if self.len <= frame {
                a
            } else {
                self.sample(1, side)
            };
            *sample = a + ((i64::from(b - a) * i64::from(self.phase)) / i64::from(RATE)) as i32;
        }
        self.phase = (self.phase + self.rate) % RATE;
        let n = (advance as usize * frame).min(self.len);
        self.head = (self.head + n) % RING_BYTES;
        self.len -= n;
        self.accounting.consume(n as u64);
        if self.len == 0 {
            self.phase = 0;
        }
        Some(out)
    }
}
impl Default for Channel {
    fn default() -> Self {
        Self::new()
    }
}

pub struct Mixer {
    pub channels: [Channel; CHANNELS],
    pub volume: [u8; 2],
    pub pcm: [u8; 2],
}
impl Mixer {
    #[must_use]
    #[allow(
        clippy::large_stack_arrays,
        clippy::large_stack_frames,
        reason = "const initializer used only in kernel static storage and host tests"
    )]
    pub const fn new() -> Self {
        Self {
            channels: [const { Channel::new() }; CHANNELS],
            volume: [100; 2],
            pcm: [100; 2],
        }
    }
    /// Allocate a generation-tagged slot without clearing or copying the large ring.
    pub fn open(&mut self) -> Option<u64> {
        for (index, c) in self.channels.iter_mut().enumerate() {
            if c.refs == 0 && !c.draining {
                c.reset();
                c.rate = RATE;
                c.format = SampleFormat::S16;
                c.channels = 2;
                c.accounting = Playback::new(Geometry {
                    fragment: 4096,
                    fragments: 8,
                });
                c.fragment_set = false;
                c.volume = [100; 2];
                c.refs = 1;
                c.generation = (c.generation.wrapping_add(1) & 0x00ff_ffff_ffff_ffff).max(1);
                return Some((c.generation << 8) | index as u64);
            }
        }
        None
    }
    pub fn get(&mut self, id: u64) -> Option<&mut Channel> {
        let c = self.channels.get_mut((id & 255) as usize)?;
        (c.generation == id >> 8 && c.refs != 0).then_some(c)
    }
    /// Bounded to one quantum even when the caller supplies a larger buffer.
    /// Sum in wide integers, then clip once, so channel order cannot change it.
    pub fn mix(&mut self, output: &mut [u8], start: u64) -> usize {
        let frames = (output.len() / 4).min(QUANTUM);
        for i in 0..frames {
            let mut sum = [0i32; 2];
            for c in &mut self.channels {
                if (c.refs != 0 || c.draining)
                    && let Some(s) = c.next()
                {
                    sum[0] += s[0] * i32::from(c.volume[0]) / 100;
                    sum[1] += s[1] * i32::from(c.volume[1]) / 100;
                    c.tail = start + i as u64 + 1;
                }
            }
            for (side, sample) in sum.into_iter().enumerate() {
                let off = i * 4 + side * 2;
                let sample =
                    i64::from(sample) * i64::from(self.volume[side]) * i64::from(self.pcm[side])
                        / 10000;
                output[off..off + 2]
                    .copy_from_slice(&(sample.clamp(-32768, 32767) as i16).to_le_bytes());
            }
        }
        frames * 4
    }
}
impl Default for Mixer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
extern crate std;
#[cfg(test)]
mod tests {
    use super::*;
    use std::{vec, vec::Vec};
    fn mono(m: &mut Mixer, rate: u32) -> u64 {
        let id = m.open().unwrap();
        let c = m.get(id).unwrap();
        c.channels = 1;
        c.rate = rate;
        c.triggered = true;
        id
    }
    fn pcm(samples: &[i16]) -> Vec<u8> {
        samples.iter().flat_map(|s| s.to_le_bytes()).collect()
    }
    fn left(data: &[u8]) -> Vec<i16> {
        data.as_chunks::<4>()
            .0
            .iter()
            .map(|s| i16::from_le_bytes([s[0], s[1]]))
            .collect()
    }
    #[test]
    fn sum_clip_silence_join_leave_and_order() {
        let mut m = Mixer::new();
        let mut out = [42; 64];
        assert_eq!(m.mix(&mut out, 0), 64);
        assert_eq!(out, [0; 64]);
        let a = mono(&mut m, RATE);
        assert_eq!(m.get(a).unwrap().write(&pcm(&[1000; 64])), 128);
        m.mix(&mut out, 0);
        assert_eq!(left(&out), vec![1000; 16]);
        let b = mono(&mut m, RATE);
        m.get(b).unwrap().write(&pcm(&[2000; 16]));
        m.mix(&mut out, 16);
        assert_eq!(left(&out), vec![3000; 16]);
        m.get(b).unwrap().reset();
        m.mix(&mut out, 32);
        assert_eq!(left(&out), vec![1000; 16]);
        m.get(a).unwrap().reset();
        for v in [30000, 10000, -30000] {
            let id = mono(&mut m, RATE);
            m.get(id).unwrap().write(&pcm(&[v; 16]));
        }
        m.mix(&mut out, 48);
        assert_eq!(left(&out), vec![10000; 16]); // no intermediate clipping
        for c in &mut m.channels {
            c.reset();
            c.triggered = true;
        }
        m.channels[0].write(&pcm(&[-30000; 16]));
        m.channels[1].write(&pcm(&[-10000; 16]));
        m.mix(&mut out, 64);
        assert_eq!(left(&out), vec![-32768; 16]);
        m.channels[0].write(&pcm(&[30000; 16]));
        m.channels[1].write(&pcm(&[10000; 16]));
        m.mix(&mut out, 80);
        assert_eq!(left(&out), vec![32767; 16]);
    }
    #[test]
    fn formats_partial_frames_stereo_and_disabled_prefill() {
        for (format, bytes, sample) in [
            (SampleFormat::U8, vec![192], 16384),
            (SampleFormat::S16, vec![0, 64], 16384),
            (SampleFormat::S24, vec![0, 0, 64, 255], 16384),
            (SampleFormat::S32, vec![0, 0, 0, 64], 16384),
        ] {
            let mut m = Mixer::new();
            let id = mono(&mut m, RATE);
            let c = m.get(id).unwrap();
            c.format = format;
            c.enabled = false;
            for byte in &bytes {
                assert_eq!(c.write(&[*byte]), 1);
            }
            let mut out = [0; 4];
            m.mix(&mut out, 0);
            assert_eq!(out, [0; 4]);
            m.get(id).unwrap().enabled = true;
            m.mix(&mut out, 0);
            assert_eq!(left(&out), vec![sample]);
            assert_eq!(
                m.get(id).unwrap().accounting.position().bytes,
                bytes.len() as u32
            );
        }
        let mut m = Mixer::new();
        let id = m.open().unwrap();
        let c = m.get(id).unwrap();
        c.triggered = true;
        c.write(&pcm(&[123, -456]));
        let mut out = [0; 4];
        m.mix(&mut out, 0);
        assert_eq!(out, [123, 0, 56, 254]);
        let c = m.get(id).unwrap();
        c.write(&[1]);
        c.begin_drain();
        m.mix(&mut out, 1);
        assert_eq!(m.get(id).unwrap().accounting.position().bytes, 5);
    }
    #[test]
    fn ring_wrap_capacity_generation_and_per_open_isolation() {
        let mut m = Mixer::new();
        let a = mono(&mut m, RATE);
        let b = mono(&mut m, RATE);
        let fill = vec![0; RING_BYTES + 32];
        assert_eq!(m.get(a).unwrap().write(&fill), RING_BYTES);
        assert!(!m.get(a).unwrap().can_write());
        assert!(m.get(b).unwrap().can_write());
        let mut out = [0; QUANTUM * 8];
        assert_eq!(m.mix(&mut out, 0), QUANTUM * 4); // hard work bound
        assert_eq!(m.get(a).unwrap().write(&fill[..512]), 512); // wraps
        assert_eq!(m.get(a).unwrap().accounting.delay(), RING_BYTES as u32);
        assert_eq!(m.get(b).unwrap().accounting.position().bytes, 0);
        for _ in 2..CHANNELS {
            assert!(m.open().is_some());
        }
        assert!(m.open().is_none());
        m.get(a).unwrap().refs = 0;
        let reused = m.open().unwrap();
        assert_ne!(a, reused);
        assert!(m.get(a).is_none());
    }
    fn resample(rate: u32, source: &[u8], chunks: &[usize]) -> (Vec<i16>, u32) {
        let mut m = Mixer::new();
        let id = mono(&mut m, rate);
        let mut all = Vec::new();
        let mut off = 0;
        let mut step = 0;
        let mut out = [0; QUANTUM * 4];
        let mut old = 0;
        while off < source.len() || m.get(id).unwrap().queued() != 0 {
            let c = m.get(id).unwrap();
            let end = (off + chunks[step % chunks.len()]).min(source.len());
            off += c.write(&source[off..end]);
            if off == source.len() {
                c.begin_drain();
            }
            let start = all.len() as u64;
            m.mix(&mut out, start);
            let c = m.get(id).unwrap();
            let position = c.accounting.position().bytes;
            assert!(position >= old);
            old = position;
            assert_eq!(c.accounting.delay() as usize, c.queued());
            let count = c.tail.saturating_sub(start) as usize;
            all.extend(left(&out).into_iter().take(count));
            step += 1;
        }
        (all, old)
    }
    #[test]
    fn linear_phase_chunk_invariance_frequency_amplitude_and_duration() {
        let rate = 44100;
        let samples: Vec<i16> = (0..rate)
            .map(|i| {
                (12000.0
                    * (2.0 * std::f64::consts::PI * 660.0 * f64::from(i) / f64::from(rate)).sin())
                    as i16
            })
            .collect();
        let source = pcm(&samples);
        let (a, consumed) = resample(rate, &source, &[8192]);
        let (b, other) = resample(rate, &source, &[999, 3333, 2000]);
        assert_eq!(a, b);
        assert_eq!(consumed, source.len() as u32);
        assert_eq!(other, consumed);
        assert_eq!(a.len(), 48000);
        let crossings = a.windows(2).filter(|w| w[0] <= 0 && w[1] > 0).count();
        assert_eq!(crossings, 660);
        let rms = (a.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>() / a.len() as f64).sqrt();
        assert!(
            (rms / (12000.0 / 2.0_f64.sqrt()) - 1.0).abs() < 0.002,
            "rms {rms}"
        );
        std::println!(
            "44100 -> 48000: frames={}, crossings={crossings}, rms={rms:.6}",
            a.len()
        );
        for rate in [
            8000, 11025, 16000, 22050, 32000, 48000, 88200, 96000, 176400, 192000, 47999,
        ] {
            let data = pcm(&vec![1234; rate as usize / 10]);
            let (out, count) = resample(rate, &data, &[3001, 1900]);
            let expected = ((data.len() as u64 / 2) * u64::from(RATE)).div_ceil(u64::from(rate));
            assert_eq!(out.len() as u64, expected, "rate {rate}");
            assert!(out.iter().all(|&x| x == 1234));
            assert_eq!(count, data.len() as u32);
        }
    }
    #[test]
    fn delay_tracks_hardware_tail_without_advancing_getoptr() {
        let mut m = Mixer::new();
        let id = mono(&mut m, 44100);
        m.get(id).unwrap().write(&pcm(&[100; 441]));
        m.get(id).unwrap().begin_drain();
        let mut out = [0; 1024];
        m.mix(&mut out, 1000);
        let c = m.get(id).unwrap();
        let p = c.accounting.position().bytes;
        assert_eq!(c.tail, 1256);
        assert!(c.delay(1000, 1256) > c.accounting.delay());
        assert_eq!(c.delay(1256, 1256), c.accounting.delay());
        assert_eq!(c.accounting.position().bytes, p);
        let joined = m.open().unwrap();
        let c = m.get(joined).unwrap();
        c.write(&[0; 4]);
        assert_eq!(c.delay(1000, 1256), 4 + 256 * 4);
        assert_eq!(c.accounting.position().bytes, 0);
    }
}

#[cfg(test)]
mod gain_tests {
    use super::*;
    #[test]
    fn stereo_channel_and_master_gains_precede_final_clipping() {
        let mut m = Mixer::new();
        for _ in 0..8 {
            let id = m.open().unwrap();
            let c = m.get(id).unwrap();
            c.triggered = true;
            c.volume = [100, 50];
            c.write(&[0, 64, 0, 64]);
        }
        m.volume = [25, 50];
        m.pcm = [50, 50];
        let mut out = [0; 4];
        m.mix(&mut out, 0);
        assert_eq!(out, [0, 64, 0, 64]); // 8*16384*1/8 on each side
        m.volume = [0; 2];
        let id = m.open();
        assert!(id.is_none());
        m.channels[0].write(&[0, 64, 0, 64]);
        m.mix(&mut out, 1);
        assert_eq!(out, [0; 4]);
        assert_eq!(m.channels[0].accounting.position().bytes, 8); // mute still consumes
    }
}
