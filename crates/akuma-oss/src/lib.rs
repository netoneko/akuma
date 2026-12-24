//! OSS playback ABI and allocation-free accounting, from the OSS 4.x manual.
//! Ioctl encodings use Akuma's existing asm-generic/x86 user ABI direction bits.
#![no_std]
#![forbid(unsafe_code)]

pub mod capture;

pub const RESET: u32 = 0x5000;
pub const SYNC: u32 = 0x5001;
pub const SPEED: u32 = 0xc004_5002;
pub const STEREO: u32 = 0xc004_5003;
pub const GETBLKSIZE: u32 = 0x8004_5004;
pub const SETFMT: u32 = 0xc004_5005;
pub const CHANNELS: u32 = 0xc004_5006;
pub const POST: u32 = 0x5008;
pub const SETFRAGMENT: u32 = 0xc004_500a;
pub const GETFMTS: u32 = 0x8004_500b;
pub const GETOSPACE: u32 = 0x8010_500c;
pub const NONBLOCK: u32 = 0x500e;
pub const GETCAPS: u32 = 0x8004_500f;
pub const GETTRIGGER: u32 = 0x8004_5010;
pub const SETTRIGGER: u32 = 0x4004_5010;
pub const GETOPTR: u32 = 0x800c_5012;
pub const GETODELAY: u32 = 0x8004_5017;
pub const READ_RATE: u32 = 0x8004_5002;
pub const READ_BITS: u32 = 0x8004_5005;
pub const READ_CHANNELS: u32 = 0x8004_5006;
pub const GETVERSION: u32 = 0x8004_4d76;
/// Akuma's own, `_IO('P', 0xa0)`: make this `/dev/dsp` open the output tap.
///
/// While it is open the mixed output of every other open goes to its `read`
/// (48 kHz S16_LE stereo) instead of the sound card; closing it hands the
/// output back. The Bluetooth daemon holds it while headphones play.
pub const TAP: u32 = 0x50a0;
// Volume command indices and masks: permitted FreeBSD sys/sys/soundcard.h
// (Hannu Savolainen / 4Front Technologies; Luigi Rizzo), BSD-2-Clause.
// Direction bits remain Akuma's asm-generic/x86 ABI, as for playback above.
pub const GETPLAYVOL: u32 = 0x8004_5018;
pub const SETPLAYVOL: u32 = 0xc004_5018;
pub const MIXER_READ_VOLUME: u32 = 0x8004_4d00;
pub const MIXER_WRITE_VOLUME: u32 = 0xc004_4d00;
pub const MIXER_READ_PCM: u32 = 0x8004_4d04;
pub const MIXER_WRITE_PCM: u32 = 0xc004_4d04;
pub const MIXER_DEVMASK: u32 = 0x8004_4dfe;
pub const MIXER_STEREODEVS: u32 = 0x8004_4dfb;
pub const MIXER_RECMASK: u32 = 0x8004_4dfd;
pub const MIXER_CAPS: u32 = 0x8004_4dfc;
pub const MIXER_MASK: i32 = (1 << 0) | (1 << 4);
pub const ENABLE_OUTPUT: i32 = 2;
pub const CAP_TRIGGER: i32 = 0x1000;
pub const CAP_OUTPUT: i32 = 0x20000;
pub const AFMT_U8: i32 = 8;
pub const AFMT_S16_LE: i32 = 16;
pub const AFMT_S24_LE: i32 = 0x10000;
pub const AFMT_S32_LE: i32 = 0x1000;
pub const FORMATS: i32 = AFMT_U8 | AFMT_S16_LE | AFMT_S24_LE | AFMT_S32_LE;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AudioBufInfo {
    pub fragments: i32,
    pub fragstotal: i32,
    pub fragsize: i32,
    pub bytes: i32,
}
akuma_pod::pod!(AudioBufInfo {
    fragments: i32,
    fragstotal: i32,
    fragsize: i32,
    bytes: i32
});

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CountInfo {
    pub bytes: u32,
    pub blocks: i32,
    pub ptr: i32,
}
akuma_pod::pod!(CountInfo {
    bytes: u32,
    blocks: i32,
    ptr: i32
});

/// Geometry is expressed in application bytes, including format conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub fragment: u32,
    pub fragments: u32,
}
impl Geometry {
    /// Clamp a SETFRAGMENT hint to a bounded backing store. Whole PCM frames
    /// take precedence over a power-of-two hint (e.g. packed 24-bit stereo).
    #[must_use]
    pub fn request(hint: u32, max_bytes: u32, frame: u32) -> Option<Self> {
        let max_bytes = max_bytes.min(i32::MAX as u32);
        let shift = hint & 0xffff;
        let count = hint >> 16;
        if !(4..=30).contains(&shift)
            || !(2..=0x7fff).contains(&count)
            || frame == 0
            || frame > max_bytes / 2
        {
            return None;
        }
        let fragment = (1u32 << shift).min(max_bytes / 2).max(frame) / frame * frame;
        Some(Self {
            fragment,
            fragments: count.min(max_bytes / fragment),
        })
    }
    /// Preserve the hint in application bytes across a PCM frame-size change.
    #[must_use]
    pub fn reframe(self, max_bytes: u32, frame: u32) -> Option<Self> {
        let max_bytes = max_bytes.min(i32::MAX as u32);
        if frame == 0 || frame > max_bytes / 2 {
            return None;
        }
        let fragment = self.fragment.min(max_bytes / 2).max(frame) / frame * frame;
        Some(Self {
            fragment,
            fragments: self.fragments.max(2).min(max_bytes / fragment),
        })
    }

    #[must_use]
    pub const fn capacity(self) -> u32 {
        self.fragment * self.fragments
    }
}

/// A fragment acknowledgement token, valid for this accounting epoch.
#[derive(Clone, Copy)]
pub struct PositionMark(u64);

/// Monotonic totals exclude underrun silence. The wire counter wraps at 2^32;
/// fragment transitions are consumed only by a successful GETOPTR copyout.
#[derive(Clone, Copy, Debug)]
pub struct Playback {
    pub geometry: Geometry,
    written: u64,
    played: u64,
    reported_blocks: u64,
}
impl Playback {
    #[must_use]
    pub const fn new(geometry: Geometry) -> Self {
        Self {
            geometry,
            written: 0,
            played: 0,
            reported_blocks: 0,
        }
    }
    #[must_use]
    pub const fn delay(&self) -> u32 {
        (self.written - self.played) as u32
    }
    #[must_use]
    pub const fn free(&self) -> u32 {
        self.geometry.capacity().saturating_sub(self.delay())
    }
    pub fn accept(&mut self, bytes: u32) {
        self.written += u64::from(bytes.min(self.free()));
    }
    pub fn consume(&mut self, bytes: u64) {
        self.played += bytes.min(self.written - self.played);
    }
    #[must_use]
    pub fn space(&self) -> AudioBufInfo {
        AudioBufInfo {
            fragments: (self.free() / self.geometry.fragment).cast_signed(),
            fragstotal: self.geometry.fragments.cast_signed(),
            fragsize: self.geometry.fragment.cast_signed(),
            bytes: self.free().cast_signed(),
        }
    }
    #[must_use]
    pub fn position(&self) -> CountInfo {
        CountInfo {
            bytes: self.played as u32,
            blocks: (self.played / u64::from(self.geometry.fragment) - self.reported_blocks)
                .min(i32::MAX as u64) as i32,
            ptr: (self.played % u64::from(self.geometry.capacity())) as i32,
        }
    }
    /// Capture before an unlocked user copy; callers must reject marks after RESET.
    #[must_use]
    pub fn position_mark(&self) -> PositionMark {
        PositionMark(self.played / u64::from(self.geometry.fragment))
    }
    pub fn acknowledge_through(&mut self, mark: PositionMark) {
        self.reported_blocks = self.reported_blocks.max(mark.0.min(self.played / u64::from(self.geometry.fragment)));
    }
    pub fn acknowledge_position(&mut self) {
        self.reported_blocks = self.played / u64::from(self.geometry.fragment);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_geometry_and_hostile_hints() {
        assert!(Geometry::request(0xffff_ffff, 65536, 4).is_none());
        assert!(Geometry::request(0x0001_0004, 65536, 4).is_none());
        assert_eq!(
            Geometry::request(0x7fff_001e, 65536, 4),
            Some(Geometry {
                fragment: 32768,
                fragments: 2
            })
        );
        let g = Geometry::request(0x0004_000c, 65536, 6).unwrap();
        assert_eq!(g.fragment % 6, 0);
        assert!(g.capacity() <= 65536);
    }
    #[test]
    fn space_delay_blocks_wrap_and_underrun() {
        let mut p = Playback::new(Geometry {
            fragment: 16,
            fragments: 4,
        });
        p.accept(40);
        p.consume(17);
        assert_eq!(
            p.space(),
            AudioBufInfo {
                fragments: 2,
                fragstotal: 4,
                fragsize: 16,
                bytes: 41
            }
        );
        assert_eq!(
            p.position(),
            CountInfo {
                bytes: 17,
                blocks: 1,
                ptr: 17
            }
        );
        p.acknowledge_position();
        assert_eq!(p.position().blocks, 0);
        p.consume(1000);
        assert_eq!(p.delay(), 0);
        assert_eq!(p.position().bytes, 40);
        p.written = (1u64 << 32) + 32;
        p.played = p.written;
        assert_eq!(p.position().bytes, 32);
        assert_eq!(p.position().ptr, 32);
    }
    #[test]
    fn geometry_invariants_across_formats_and_extreme_limits() {
        for max_bytes in [0, 1, 16, 65536, u32::MAX] {
            for frame in [0, 1, 2, 4, 6, 8, u32::MAX] {
                for shift in [0, 4, 12, 16, 30, 31, 65535] {
                    if let Some(g) = Geometry::request((0x7fff << 16) | shift, max_bytes, frame) {
                        assert!(g.fragments >= 2);
                        assert!(g.capacity() <= max_bytes.min(i32::MAX as u32));
                        assert_eq!(g.fragment % frame, 0);
                        if let Some(g) = g.reframe(max_bytes, 8) {
                            assert_eq!(g.fragment % 8, 0);
                            assert!(g.capacity() <= max_bytes.min(i32::MAX as u32));
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn space_and_delay_partition_capacity_under_backpressure() {
        let mut p = Playback::new(Geometry {
            fragment: 32,
            fragments: 3,
        });
        for n in 0..1024 {
            p.accept(n % 37);
            p.consume(u64::from(n % 23));
            assert_eq!(p.free() + p.delay(), 96);
            assert_eq!(p.space().fragments, p.space().bytes / 32);
            assert!(p.position().ptr < 96);
            if n % 7 == 0 {
                p.acknowledge_position();
                assert_eq!(p.position().blocks, 0);
            }
        }
    }
    #[test]
    fn wire_layout_and_encodings() {
        assert_eq!(core::mem::size_of::<AudioBufInfo>(), 16);
        assert_eq!(core::mem::size_of::<CountInfo>(), 12);
        assert_eq!(GETOSPACE >> 16 & 0x3fff, 16);
        assert_eq!(GETOPTR >> 16 & 0x3fff, 12);
        assert_eq!(SETTRIGGER, 0x4004_5010);
        assert_eq!(AFMT_S32_LE, 0x1000);
    }
    #[test]
    fn partial_frames_remain_queued() {
        let mut p = Playback::new(Geometry {
            fragment: 16,
            fragments: 2,
        });
        p.accept(3);
        assert_eq!(p.delay(), 3);
        p.accept(1);
        p.consume(4);
        assert_eq!(p.delay(), 0);
    }
}

#[cfg(test)]
mod snapshot_tests {
    use super::*;
    #[test]
    fn unlocked_copyout_acknowledges_only_the_captured_fragment_transitions() {
        let mut p = Playback::new(Geometry { fragment: 16, fragments: 8 });
        p.accept(128); p.consume(16); let first = p.position_mark();
        p.consume(32); let later = p.position_mark();
        p.acknowledge_through(first); assert_eq!(p.position().blocks, 2);
        p.acknowledge_through(later); p.acknowledge_through(first);
        assert_eq!(p.position().blocks, 0);
    }
}
