//! Per-open HDA virtual playback. Lock order: VMIX -> HDA, never the reverse.
//! Every hold is one bounded step, with preemption inhibited; no step waits.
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
struct Device {
    mixer: Mixer,
    submitted: u64,
    initialized: bool,
    pending: [u8; QUANTUM * 4],
    len: usize,
    offset: usize,
}
static DEVICE: Spinlock<Device> = Spinlock::new(Device {
    mixer: Mixer::new(),
    submitted: 0,
    initialized: false,
    pending: [0; QUANTUM * 4],
    len: 0,
    offset: 0,
});

fn state<R>(f: impl FnOnce(&mut Device) -> R) -> R {
    let _preempt = PreemptGuard::new();
    f(&mut DEVICE.lock())
}

/// No waiting, no interrupt work, at most 256 output frames across eight channels.
/// The daemon calls this independently of syscalls; writes also help refill.
pub fn service() -> Result<bool, AudioError> {
    let Some(b) = hda_backend::ops() else {
        return Ok(false);
    };
    state(|d| {
        let (played, free) = (b.progress)();
        if !d.initialized {
            // Boot's optional HDA self-test may have advanced the hardware clock.
            d.submitted = played;
            d.initialized = true;
        }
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
        (b.configure)(1024, true, false);
        let n = (b.write_step)(&d.pending[d.offset..d.len])?;
        d.submitted += (n / 4) as u64;
        d.offset += n;
        if d.offset == d.len {
            d.len = 0;
            d.offset = 0;
        }
        if n != 0 {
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
pub fn release(id: u64) {
    state(|d| {
        if let Some(c) = d.mixer.get(id) {
            c.refs -= 1;
            if c.refs == 0 {
                c.begin_drain();
            }
        }
    });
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
    let played = (b.progress)().0;
    state(|d| {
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
    let played = (b.progress)().0;
    state(|d| {
        let mix_end = d.submitted + ((d.len - d.offset) / 4) as u64;
        let c = d.mixer.get(id).ok_or(AudioError::InvalidParam)?;
        let invalid = AudioError::InvalidParam;
        match cmd {
            abi::GETCAPS => Ok(abi::CAP_TRIGGER | abi::CAP_OUTPUT),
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
            d.len = 0;
            d.offset = 0;
        });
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
    #[test]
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
