//! Per-open HDA virtual playback. Lock order: VMIX -> TAP -> HDA, never the
//! reverse. Every hold is one bounded step, with preemption inhibited; no step
//! waits.
//!
//! **The output tap** ([`tap_attach`], `akuma_oss::TAP`): one open can take the
//! mixed output for itself, and while it holds it every `service` writes the mix
//! to [`TAP`]'s ring, read through that open's fd, instead of the card. The
//! Bluetooth daemon does, so players keep `/dev/dsp` and audio moves to the
//! headphones and back without any player reopening. The mixer's clock
//! (`submitted` against `played`) is kept continuous across the switch by
//! [`Device::base`]: on each change of output it is re-based so that everything
//! submitted counts as played, and the new output starts from now.
#![forbid(unsafe_code)]
use crate::{AudioError, hda_backend};
use akuma_oss::{self as abi, Geometry, Playback};
use akuma_primitives::PreemptGuard;
use akuma_vmix::{Mixer, QUANTUM, RING_BYTES};
use spinning_top::Spinlock;

/// Hardware frames mixed ahead of the DMA position: 85.3 ms at 48 kHz. On the
/// QEMU rig 2048 (42.7 ms) underran while a second player set up its channel,
/// 8192 (one whole source ring) emptied a channel faster than aplay refilled it;
/// 4096 was clean in both (docs/archive/OSS_VMIX_CLEANROOM.md § Rig results).
const AHEAD: u64 = 4096;
/// The tap's ring: 2048 frames, 42.7 ms at 48 kHz. The mixer runs at most this
/// far ahead of the reader, which is the tap's share of the latency.
const TAP_FRAMES: usize = 2048;
struct Device {
    mixer: Mixer,
    submitted: u64,
    initialized: bool,
    /// Added to the output's own frame counter to give `played` on the mixer's
    /// clock; re-based when the output changes (see the module header).
    base: u64,
    /// Whether the last step went to the tap (`false`: the card).
    tapped: bool,
    pending: [u8; QUANTUM * 4],
    len: usize,
    offset: usize,
}
static DEVICE: Spinlock<Device> = Spinlock::new(Device {
    mixer: Mixer::new(),
    submitted: 0,
    initialized: false,
    base: 0,
    tapped: false,
    pending: [0; QUANTUM * 4],
    len: 0,
    offset: 0,
});

fn state<R>(f: impl FnOnce(&mut Device) -> R) -> R {
    let _preempt = PreemptGuard::new();
    f(&mut DEVICE.lock())
}

/// The output tap's ring and its reader.
struct Tap {
    /// The channel that holds the tap; `None`: output goes to the card.
    owner: Option<u64>,
    ring: [u8; TAP_FRAMES * 4],
    /// Read position and bytes held, both multiples of a frame.
    head: usize,
    len: usize,
    /// Frames the reader has taken since the tap was attached.
    consumed: u64,
}
static TAP: Spinlock<Tap> =
    Spinlock::new(Tap { owner: None, ring: [0; TAP_FRAMES * 4], head: 0, len: 0, consumed: 0 });

impl Tap {
    fn write(&mut self, data: &[u8]) -> usize {
        let n = (data.len() & !3).min(self.ring.len() - self.len);
        for (i, &b) in data[..n].iter().enumerate() {
            let at = (self.head + self.len + i) % self.ring.len();
            self.ring[at] = b;
        }
        self.len += n;
        n
    }
    fn read(&mut self, out: &mut [u8]) -> usize {
        let n = (out.len() & !3).min(self.len);
        for (i, o) in out[..n].iter_mut().enumerate() {
            *o = self.ring[(self.head + i) % self.ring.len()];
        }
        self.head = (self.head + n) % self.ring.len();
        self.len -= n;
        self.consumed += (n / 4) as u64;
        n
    }
    fn free_frames(&self) -> u32 {
        ((self.ring.len() - self.len) / 4) as u32
    }
}

/// The current output's frame counter and free frames, on the mixer's clock:
/// re-bases [`Device::base`] when the output changed since the last call.
/// Called with VMIX held; takes TAP, and HDA through `progress`.
fn progress(d: &mut Device, b: &hda_backend::Ops) -> (u64, u32, bool) {
    let (raw, free, tapped) = {
        let tap = TAP.lock();
        if tap.owner.is_some() { (tap.consumed, tap.free_frames(), true) } else {
            drop(tap);
            let (hw, hw_free) = (b.progress)();
            (hw, hw_free, false)
        }
    };
    if !d.initialized {
        // Boot's optional HDA self-test may have advanced the hardware clock.
        d.base = 0;
        d.submitted = raw;
        d.tapped = tapped;
        d.initialized = true;
    } else if tapped != d.tapped {
        d.base = d.submitted.wrapping_sub(raw);
        d.tapped = tapped;
    }
    (raw.wrapping_add(d.base), free, tapped)
}

/// No waiting, no interrupt work, at most 256 output frames across eight channels.
/// The daemon calls this independently of syscalls; writes also help refill.
pub fn service() -> Result<bool, AudioError> {
    let Some(b) = hda_backend::ops() else {
        return Ok(false);
    };
    state(|d| {
        let (played, free, tapped) = progress(d, &b);
        for c in &mut d.mixer.channels {
            if c.refs == 0 && c.draining && c.queued() == 0 && c.tail <= played {
                c.draining = false;
            }
        }
        if d.len == 0 {
            let active = d.mixer.channels.iter().any(|c| {
                (c.refs != 0 || c.draining) && ((c.enabled && c.queued() != 0) || c.tail > played)
            });
            let room = AHEAD
                .saturating_sub(d.submitted.saturating_sub(played))
                .min(u64::from(free))
                .min(QUANTUM as u64) as usize;
            if !active || room == 0 {
                return Ok(false);
            }
            d.len = d.mixer.mix(&mut d.pending[..room * 4], d.submitted);
            d.offset = 0;
        }
        // Prebuffer one default source fragment before starting a quiet DAC.
        // This avoids starting on the first 5.3 ms quantum and then yielding
        // before the next one. Exhausted short output and drains force start.
        let n = if tapped {
            TAP.lock().write(&d.pending[d.offset..d.len])
        } else {
            (b.configure)(1024, true, false);
            (b.write_step)(&d.pending[d.offset..d.len])?
        };
        d.submitted += (n / 4) as u64;
        d.offset += n;
        if d.offset == d.len {
            d.len = 0;
            d.offset = 0;
        }
        if n != 0 && !tapped {
            let force = d.mixer.channels.iter().any(|c| c.draining)
                || !d
                    .mixer
                    .channels
                    .iter()
                    .any(|c| c.enabled && c.queued() != 0);
            if force {
                (b.configure)(1024, true, true);
            }
        }
        Ok(n != 0)
    })
}

#[must_use]
pub fn open() -> Option<u64> {
    state(|d| d.mixer.open())
}
pub fn retain(id: u64) {
    state(|d| {
        if let Some(c) = d.mixer.get(id) {
            c.refs += 1;
        }
    });
}
/// Process teardown cannot wait. The daemon drains and recycles the last reference.
/// The last reference also gives up capture, after VMIX is dropped (capture
/// is not ordered against it).
pub fn release(id: u64) {
    let last = state(|d| {
        let Some(c) = d.mixer.get(id) else { return false };
        c.refs -= 1;
        if c.refs != 0 {
            return false;
        }
        c.begin_drain();
        let mut t = TAP.lock();
        if t.owner == Some(id) {
            t.owner = None;
        }
        true
    });
    if last {
        crate::capture::release(id);
    }
}
/// Explicit close drains the last reference, with every lock dropped at each pause.
pub fn close(id: u64) {
    let last = state(|d| d.mixer.get(id).is_some_and(|c| c.refs == 1));
    if last && let Some(b) = hda_backend::ops() {
        loop {
            match sync_step(id) {
                Ok(true) => break,
                Ok(false) => (b.pause)(),
                Err(_) => {
                    reset(id);
                    break;
                }
            }
        }
    }
    release(id);
}

pub fn write_step_with_state(id: u64, data: &[u8]) -> Result<(usize, bool), AudioError> {
    service()?;
    let result = state(|d| {
        let c = d.mixer.get(id).ok_or(AudioError::InvalidParam)?;
        let n = c.write(data);
        Ok((n, !c.can_write()))
    });
    // Leave submission to the next service opportunity so simultaneous writers
    // can join the same period. Already queued hardware is bounded by AHEAD.
    result
}
#[must_use]
pub fn can_write(id: u64) -> bool {
    let _ = service();
    state(|d| d.mixer.get(id).is_some_and(|c| c.can_write()))
}
pub fn sync_step(id: u64) -> Result<bool, AudioError> {
    let b = hda_backend::ops().ok_or(AudioError::NotInitialized)?;
    state(|d| {
        if let Some(c) = d.mixer.get(id) {
            c.begin_drain();
        }
    });
    service()?;
    state(|d| {
        let played = progress(d, &b).0;
        let c = d.mixer.get(id).ok_or(AudioError::InvalidParam)?;
        if c.queued() != 0 || c.tail > played {
            return Ok(false);
        }
        c.draining = false;
        c.triggered = false;
        Ok(true)
    })
}
/// Discard only this channel's unmixed data. Already submitted output cannot be
/// unmixed; at most AHEAD/48000 seconds of the old channel remains in DMA.
pub fn reset(id: u64) {
    state(|d| {
        if let Some(c) = d.mixer.get(id) {
            c.reset();
        }
    });
}

pub fn scalar(id: u64, cmd: u32, value: i32) -> Result<i32, AudioError> {
    service()?;
    let b = hda_backend::ops().ok_or(AudioError::NotInitialized)?;
    state(|d| {
        let played = progress(d, &b).0;
        let mix_end = d.submitted + ((d.len - d.offset) / 4) as u64;
        let c = d.mixer.get(id).ok_or(AudioError::InvalidParam)?;
        let invalid = AudioError::InvalidParam;
        match cmd {
            // A microphone makes the device duplex (`capture`); the backend
            // registry is a leaf lock, so taking it under VMIX is fine.
            abi::GETCAPS => Ok(abi::CAP_TRIGGER
                | abi::CAP_OUTPUT
                | if crate::capture::up() { abi::capture::CAP_INPUT | abi::capture::CAP_DUPLEX } else { 0 }),
            abi::GETFMTS => Ok(abi::FORMATS),
            abi::GETPLAYVOL => Ok(pack_volume(c.volume)),
            abi::SETPLAYVOL => {
                c.volume = unpack_volume(value);
                Ok(pack_volume(c.volume))
            }
            abi::GETVERSION => Ok(0x040000),
            abi::READ_RATE => Ok(c.rate.cast_signed()),
            abi::READ_BITS => Ok((c.format.bytes() as u32 * 8).cast_signed()),
            abi::READ_CHANNELS => Ok(i32::from(c.channels)),
            abi::GETBLKSIZE => {
                c.started = true;
                Ok(c.accounting.geometry.fragment.cast_signed())
            }
            abi::GETODELAY => Ok(c.delay(played, mix_end).cast_signed()),
            abi::GETTRIGGER => Ok(if c.enabled { abi::ENABLE_OUTPUT } else { 0 }),
            abi::SETTRIGGER => {
                if value & !abi::ENABLE_OUTPUT != 0 {
                    return Err(invalid);
                }
                if value == 0 && c.triggered {
                    return Ok(abi::ENABLE_OUTPUT);
                }
                c.enabled = value != 0;
                if c.enabled {
                    c.triggered = c.queued() != 0;
                }
                Ok(value)
            }
            abi::POST => {
                c.triggered = c.enabled;
                Ok(0)
            }
            abi::SETFRAGMENT => {
                let geometry = Geometry::request(
                    value.cast_unsigned(),
                    RING_BYTES as u32,
                    c.frame_bytes() as u32,
                )
                .ok_or(invalid)?;
                if !c.started && !c.fragment_set {
                    c.accounting = Playback::new(geometry);
                    c.fragment_set = true;
                }
                Ok(value)
            }
            abi::SPEED | abi::SETFMT | abi::CHANNELS | abi::STEREO => {
                let current = match cmd {
                    abi::SPEED => c.rate.cast_signed(),
                    abi::SETFMT => match c.format {
                        akuma_vmix::SampleFormat::U8 => abi::AFMT_U8,
                        akuma_vmix::SampleFormat::S16 => abi::AFMT_S16_LE,
                        akuma_vmix::SampleFormat::S24 => abi::AFMT_S24_LE,
                        akuma_vmix::SampleFormat::S32 => abi::AFMT_S32_LE,
                    },
                    abi::STEREO => i32::from(c.channels) - 1,
                    _ => i32::from(c.channels),
                };
                if value == current || (value == 0 && cmd != abi::STEREO) {
                    return Ok(current);
                }
                if c.started || c.queued() != 0 || c.draining || c.tail > played {
                    return Err(invalid);
                }
                match cmd {
                    // Exact arbitrary rates within a bounded 24:1 conversion ratio.
                    abi::SPEED if value > 0 => c.rate = value.cast_unsigned().clamp(8000, 192000),
                    abi::SETFMT => {
                        c.format = akuma_vmix::SampleFormat::from_oss(value).ok_or(invalid)?;
                    }
                    abi::CHANNELS if (1..=2).contains(&value) => c.channels = value as u8,
                    abi::STEREO if (0..=1).contains(&value) => c.channels = (value + 1) as u8,
                    _ => return Err(invalid),
                }
                c.accounting = Playback::new(
                    c.accounting
                        .geometry
                        .reframe(RING_BYTES as u32, c.frame_bytes() as u32)
                        .ok_or(invalid)?,
                );
                Ok(if cmd == abi::SPEED {
                    c.rate.cast_signed()
                } else {
                    value
                })
            }
            _ => Err(invalid),
        }
    })
}
#[must_use]
pub fn space(id: u64) -> abi::AudioBufInfo {
    let _ = service();
    state(|d| {
        d.mixer
            .get(id)
            .map_or_else(abi::AudioBufInfo::default, |c| {
                c.started = true;
                let mut info = c.accounting.space();
                if c.draining {
                    info.bytes = 0;
                    info.fragments = 0;
                }
                info
            })
    })
}
pub fn position(id: u64, copyout: impl FnOnce(&abi::CountInfo) -> bool) -> bool {
    let _ = service();
    let snapshot = state(|d| {
        d.mixer.get(id).map(|c| {
            (
                c.accounting.position(),
                c.accounting.position_mark(),
                c.epoch,
            )
        })
    });
    let Some((info, mark, epoch)) = snapshot else {
        return false;
    };
    // User copy can prefault pages: never do it with an audio lock or IRQ mask.
    if !copyout(&info) {
        return false;
    }
    state(|d| {
        if let Some(c) = d.mixer.get(id)
            && c.epoch == epoch
        {
            c.accounting.acknowledge_through(mark);
        }
    });
    true
}

/// `akuma_oss::TAP`: channel `id` takes the mixed output. `false` if another
/// open holds it or `id` is not open. The channel itself plays nothing.
#[must_use]
pub fn tap_attach(id: u64) -> bool {
    state(|d| {
        if d.mixer.get(id).is_none() {
            return false;
        }
        let mut t = TAP.lock();
        if t.owner.is_some_and(|o| o != id) {
            return false;
        }
        if t.owner.is_none() {
            t.owner = Some(id);
            t.head = 0;
            t.len = 0;
            t.consumed = 0;
        }
        true
    })
}

/// Does channel `id` hold the tap?
#[must_use]
pub fn is_tap(id: u64) -> bool {
    let _preempt = PreemptGuard::new();
    TAP.lock().owner == Some(id)
}

/// `read` on the tap: whole frames of the mix, 48 kHz S16_LE stereo.
///
/// `None` if `id` does not hold the tap; `Some(0)` when nothing is mixed yet
/// (the caller waits or answers `EAGAIN`). Refills the ring before and after.
pub fn tap_read(id: u64, out: &mut [u8]) -> Option<usize> {
    let _ = service();
    let n = {
        let _preempt = PreemptGuard::new();
        let mut t = TAP.lock();
        if t.owner != Some(id) {
            return None;
        }
        t.read(out)
    };
    let _ = service();
    Some(n)
}

/// Is there mix to read on the tap held by `id`?
#[must_use]
pub fn tap_readable(id: u64) -> bool {
    let _ = service();
    let _preempt = PreemptGuard::new();
    let t = TAP.lock();
    t.owner == Some(id) && t.len != 0
}

fn unpack_volume(value: i32) -> [u8; 2] {
    [(value as u8).min(100), ((value >> 8) as u8).min(100)]
}
fn pack_volume(value: [u8; 2]) -> i32 {
    i32::from(value[0]) | (i32::from(value[1]) << 8)
}

/// Legacy /dev/mixer controls affect all channels, before the final clip.
/// Unknown commands remain ENOTTY at the syscall boundary.
#[must_use]
pub fn mixer_scalar(cmd: u32, value: i32) -> Option<i32> {
    state(|d| match cmd {
        abi::MIXER_READ_VOLUME => Some(pack_volume(d.mixer.volume)),
        abi::MIXER_WRITE_VOLUME => {
            d.mixer.volume = unpack_volume(value);
            Some(pack_volume(d.mixer.volume))
        }
        abi::MIXER_READ_PCM => Some(pack_volume(d.mixer.pcm)),
        abi::MIXER_WRITE_PCM => {
            d.mixer.pcm = unpack_volume(value);
            Some(pack_volume(d.mixer.pcm))
        }
        abi::MIXER_DEVMASK | abi::MIXER_STEREODEVS => Some(abi::MIXER_MASK),
        abi::MIXER_RECMASK | abi::MIXER_CAPS => Some(0),
        abi::GETVERSION => Some(0x040000),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hda_backend::Ops;
    use std::vec::Vec;
    struct Fake {
        played: u64,
        queued: u32,
        output: Vec<u8>,
        fault: bool,
    }
    static FAKE: Spinlock<Fake> = Spinlock::new(Fake {
        played: 0,
        queued: 0,
        output: Vec::new(),
        fault: false,
    });
    fn progress() -> (u64, u32) {
        let f = FAKE.lock();
        (f.played, 4096 - f.queued)
    }
    fn write(data: &[u8]) -> Result<usize, AudioError> {
        let mut f = FAKE.lock();
        if f.fault {
            return Err(AudioError::IoError);
        }
        let n = data.len().min(512).min((4096 - f.queued) as usize * 4);
        f.output.extend_from_slice(&data[..n]);
        f.queued += n as u32 / 4;
        Ok(n)
    }
    fn advance(n: u32) {
        let mut f = FAKE.lock();
        let n = n.min(f.queued);
        f.queued -= n;
        f.played += u64::from(n);
    }
    fn configure(_: u32, enabled: bool, _: bool) {
        assert!(enabled);
    }
    fn forbidden() {
        panic!("per-open operation must not stop/reset the physical stream");
    }
    fn pause() {
        assert!(DEVICE.try_lock().is_some());
        advance(256);
    }
    fn setup() {
        state(|d| {
            for c in &mut d.mixer.channels {
                c.reset();
                c.refs = 0;
            }
            d.mixer.volume = [100; 2];
            d.mixer.pcm = [100; 2];
            d.initialized = false;
            d.submitted = 0;
            d.base = 0;
            d.tapped = false;
            d.len = 0;
            d.offset = 0;
        });
        TAP.lock().owner = None;
        let mut f = FAKE.lock();
        f.played = 0;
        f.queued = 0;
        f.fault = false;
        f.output.clear();
        drop(f);
        hda_backend::register(Ops {
            write: |_| panic!("blocking backend"),
            write_step: write,
            progress,
            configure,
            reset: forbidden,
            drain_step: || panic!("global drain"),
            pause,
            params: || (48000, abi::AFMT_S16_LE, 2),
            stop: forbidden,
            set_rate: |_| panic!("physical negotiation"),
            set_format: |_| panic!("physical negotiation"),
            set_channels: |_| panic!("physical negotiation"),
        });
    }
    fn position_bytes(id: u64) -> u32 {
        let mut bytes = 0;
        assert!(position(id, |p| {
            bytes = p.bytes;
            true
        }));
        bytes
    }
    /// One test body for both, because they share the device statics and the
    /// test harness runs tests on threads.
    #[test]
    fn mixer_and_tap() {
        independent_channels_lifecycle_accounting_and_submission_errors();
        tap_takes_the_output_and_gives_it_back();
    }

    fn tap_takes_the_output_and_gives_it_back() {
        setup();
        let player = open().unwrap();
        let tap = open().unwrap();
        // Something already went to the card.
        write_step_with_state(player, &[1; 64]).unwrap();
        service().unwrap();
        assert!(!is_tap(player));
        let mut out = [0u8; 256];
        assert_eq!(tap_read(tap, &mut out), None); // not attached yet
        let card_before = FAKE.lock().output.len();
        assert!(card_before > 0);

        assert!(tap_attach(tap));
        assert!(tap_attach(tap)); // idempotent for the holder
        assert!(!tap_attach(player)); // one holder
        assert!(is_tap(tap));
        // While tapped the mix goes to the reader, not the card.
        write_step_with_state(player, &[0x11; 400]).unwrap();
        scalar(player, abi::POST, 0).unwrap();
        service().unwrap();
        assert!(tap_readable(tap));
        let (mut drained, mut heard) = (0, false);
        for _ in 0..64 {
            let n = tap_read(tap, &mut out).unwrap();
            assert_eq!(n % 4, 0);
            heard |= out[..n].iter().any(|&b| b != 0);
            drained += n;
        }
        assert!(drained >= 400 && heard, "drained {drained} heard {heard}");
        assert_eq!(FAKE.lock().output.len(), card_before);
        assert!(sync_step(player).unwrap());
        // The tap's open goes away: the card gets the output again, from now.
        release(tap);
        assert!(!is_tap(tap));
        assert_eq!(tap_read(tap, &mut out), None);
        write_step_with_state(player, &[0x22; 64]).unwrap();
        scalar(player, abi::POST, 0).unwrap();
        service().unwrap();
        assert!(FAKE.lock().output.len() > card_before);
        advance(4096);
        assert!(sync_step(player).unwrap());
        close(player);
    }

    fn independent_channels_lifecycle_accounting_and_submission_errors() {
        setup();
        let a = open().unwrap();
        let b = open().unwrap();
        assert_eq!(mixer_scalar(abi::MIXER_DEVMASK, 0), Some(17));
        assert_eq!(mixer_scalar(abi::MIXER_WRITE_VOLUME, 0xffff), Some(0x6464));
        assert_eq!(mixer_scalar(abi::MIXER_WRITE_PCM, 0x3232), Some(0x3232));
        assert_eq!(mixer_scalar(abi::MIXER_READ_PCM, 0), Some(0x3232));
        assert!(mixer_scalar(0xc004_4dfe, 0).is_none());
        assert_eq!(scalar(a, abi::SETPLAYVOL, 0x1932).unwrap(), 0x1932);
        assert_eq!(scalar(b, abi::GETPLAYVOL, 0).unwrap(), 0x6464);
        for id in [a, b] {
            scalar(id, abi::SETFRAGMENT, 0x0004_0004).unwrap();
            scalar(id, abi::SETTRIGGER, 0).unwrap();
        }
        assert_eq!(scalar(b, abi::SPEED, 1).unwrap(), 8000);
        assert_eq!(scalar(b, abi::SPEED, i32::MAX).unwrap(), 192000);
        scalar(b, abi::SPEED, 44100).unwrap();
        scalar(b, abi::SETFMT, abi::AFMT_U8).unwrap();
        scalar(b, abi::CHANNELS, 1).unwrap();
        assert_eq!(scalar(a, abi::READ_RATE, 0).unwrap(), 48000);
        assert_eq!(scalar(b, abi::READ_RATE, 0).unwrap(), 44100);
        assert_eq!(write_step_with_state(a, &[0; 100]).unwrap(), (64, true));
        assert!(!can_write(a));
        assert!(can_write(b));
        assert_eq!(position_bytes(a), 0);
        assert_eq!(write_step_with_state(b, &[128; 3]).unwrap().0, 3);
        assert_eq!(scalar(a, abi::GETODELAY, 0).unwrap(), 64);
        scalar(a, abi::SETTRIGGER, abi::ENABLE_OUTPUT).unwrap();
        scalar(b, abi::SETTRIGGER, abi::ENABLE_OUTPUT).unwrap();
        assert!(!position(a, |_| {
            assert!(DEVICE.try_lock().is_some());
            false
        }));
        assert_eq!(position_bytes(a), 64);
        assert!(scalar(a, abi::GETODELAY, 0).unwrap() > 0); // mixed but not played
        assert!(can_write(a));
        // Reset/close the second channel never calls physical reset or drain.
        reset(b);
        assert_eq!(position_bytes(b), 0);
        assert_eq!(position_bytes(a), 64);
        retain(a);
        close(a);
        assert!(can_write(a)); // duplicated fd keeps its channel
        release(b); // teardown is nonwaiting, including disabled prefill
        advance(4096);
        service().unwrap();
        let b2 = open().unwrap();
        assert_ne!(b, b2);
        assert!(scalar(b, abi::READ_RATE, 0).is_err());
        reset(a);
        scalar(a, abi::SETFRAGMENT, 0x0004_0004).unwrap();
        write_step_with_state(a, &[0; 64]).unwrap();
        FAKE.lock().fault = true;
        assert!(service().is_err()); // mixed period retained across backend failure
        FAKE.lock().fault = false;
        service().unwrap();
        assert_eq!(position_bytes(a), 64);
        assert!(!sync_step(a).unwrap());
        close(a); // waits through unlocked pause; no global stream stop
        assert!(scalar(a, abi::READ_RATE, 0).is_err());
        reset(b2);
        scalar(b2, abi::SETTRIGGER, 0).unwrap();
        assert_eq!(write_step_with_state(b2, &[0; 17]).unwrap().0, 17);
        assert_eq!(position_bytes(b2), 0);
        close(b2); // partial stereo frame gets silence padding, only 17 bytes counted
        service().unwrap();
        for _ in 0..8 {
            assert!(open().is_some());
        }
        assert!(open().is_none());
        std::println!(
            "Device={} Mixer={} Channel={} bytes",
            core::mem::size_of::<Device>(),
            core::mem::size_of::<Mixer>(),
            core::mem::size_of::<akuma_vmix::Channel>()
        );
    }
}
