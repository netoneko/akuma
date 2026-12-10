//! Shared physical playback state. Locks cover a single backend step only.
//!
//! Multiple opens share this device (there is no software mixer).
use crate::hda_backend::{self, Ops};
use akuma_oss::{self as abi, Geometry, Playback};
use spinning_top::Spinlock;

#[allow(
    clippy::struct_excessive_bools,
    reason = "independent OSS setup, trigger, drain and lifecycle flags"
)]
struct Device {
    accounting: Playback,
    last_frames: u64,
    frame: u32,
    pending: [u8; 8],
    pending_len: usize,
    enabled: bool,
    started: bool,
    triggered: bool,
    fragment_set: bool,
    draining: bool,
    closed: bool,
}
impl Device {
    fn new(b: Ops) -> Self {
        let (_, fmt, channels) = (b.params)();
        let frame = sample_bytes(fmt) * channels.cast_unsigned();
        let (_, free) = (b.progress)();
        let geometry = Geometry::request(0x0010_000c, free * frame, frame).unwrap_or(Geometry {
            fragment: frame * 16,
            fragments: 2,
        });
        Self {
            accounting: Playback::new(geometry),
            last_frames: (b.progress)().0,
            frame,
            pending: [0; 8],
            pending_len: 0,
            enabled: true,
            started: false,
            triggered: false,
            fragment_set: false,
            draining: false,
            closed: false,
        }
    }
    fn refresh(&mut self, b: Ops) -> u32 {
        let (played, free) = (b.progress)();
        self.accounting
            .consume(played.saturating_sub(self.last_frames) * u64::from(self.frame));
        self.last_frames = played;
        free
    }
    fn accept(&mut self, bytes: u32) {
        self.accounting.accept(bytes);
        self.started |= bytes != 0;
        self.triggered |= self.enabled && bytes != 0;
    }
    fn configure(&self, b: Ops, force: bool) {
        (b.configure)(
            self.accounting.geometry.fragment / self.frame,
            self.enabled,
            force,
        );
    }
}
static DEVICE: Spinlock<Option<Device>> = Spinlock::new(None);

fn sample_bytes(fmt: i32) -> u32 {
    match fmt {
        abi::AFMT_U8 => 1,
        abi::AFMT_S24_LE => 4,
        abi::AFMT_S32_LE => 4,
        _ => 2,
    }
}

/// Open initializes a quiet device, and leaves an already active shared stream alone.
pub fn open() {
    if let Some(b) = hda_backend::ops() {
        let mut g = DEVICE.lock();
        if g.as_ref()
            .is_none_or(|d| d.closed && d.accounting.delay() == 0)
        {
            *g = Some(Device::new(b));
        }
    }
}

/// Forget the session after close drained it; other open descriptors can start anew.
pub fn closed() {
    if let Some(d) = DEVICE.lock().as_mut() {
        d.closed = true;
    }
}

/// A non-waiting write. Zero means backpressure, including an in-progress drain.
///
/// Partial PCM frames are retained in a fixed staging buffer across write calls.
pub fn write_step(data: &[u8]) -> Result<usize, crate::AudioError> {
    write_step_with_state(data).map(|(bytes, _)| bytes)
}

/// Submit and return whether the step witnessed less than one writable fragment.
///
/// The edge notification must use this snapshot, before a new DMA observation
/// on any core can hide the queue's full-to-free transition.
pub fn write_step_with_state(data: &[u8]) -> Result<(usize, bool), crate::AudioError> {
    let Some(b) = hda_backend::ops() else {
        return Ok((0, true));
    };
    let mut g = DEVICE.lock();
    let d = g.get_or_insert_with(|| Device::new(b));
    let free_frames = d.refresh(b);
    if d.draining {
        return Ok((0, true));
    }
    let room = d.accounting.free().min(
        free_frames
            .saturating_mul(d.frame)
            .saturating_sub(d.pending_len as u32),
    ) as usize;
    let data = &data[..data.len().min(room)];
    if data.is_empty() {
        return Ok((0, room < d.accounting.geometry.fragment as usize));
    }
    d.closed = false;
    d.configure(b, false);
    let frame = d.frame as usize;
    let mut done = 0;
    if d.pending_len != 0 {
        let n = (frame - d.pending_len).min(data.len());
        d.pending[d.pending_len..d.pending_len + n].copy_from_slice(&data[..n]);
        if d.pending_len + n == frame && (b.write_step)(&d.pending[..frame])? != frame {
            return Ok((0, true));
        }
        d.pending_len = (d.pending_len + n) % frame;
        done += n;
    }
    let whole = (data.len() - done) / frame * frame;
    if whole != 0 {
        let n = match (b.write_step)(&data[done..done + whole]) {
            Ok(n) => n,
            Err(e) if done == 0 => return Err(e),
            Err(_) => {
                d.accept(done as u32);
                return Ok((done, room - done < d.accounting.geometry.fragment as usize));
            }
        };
        done += n;
        if n != whole {
            d.accept(done as u32);
            return Ok((done, room - done < d.accounting.geometry.fragment as usize));
        }
    }
    if done < data.len() {
        let n = data.len() - done;
        d.pending[..n].copy_from_slice(&data[done..]);
        d.pending_len = n;
        done += n;
    }
    d.accept(done as u32);
    Ok((done, room - done < d.accounting.geometry.fragment as usize))
}

/// Poll/select/epoll use one complete writable fragment as OSS's low water mark.
#[must_use]
pub fn can_write() -> bool {
    let Some(b) = hda_backend::ops() else {
        return crate::is_available();
    };
    let mut g = DEVICE.lock();
    let d = g.get_or_insert_with(|| Device::new(b));
    let free = d
        .refresh(b)
        .saturating_mul(d.frame)
        .saturating_sub(d.pending_len as u32);
    !d.draining && d.accounting.free().min(free) >= d.accounting.geometry.fragment
}

/// One drain step. The caller waits outside all sound locks and may retry.
pub fn sync_step() -> Result<bool, crate::AudioError> {
    let Some(b) = hda_backend::ops() else {
        return Ok(true);
    };
    let mut g = DEVICE.lock();
    let Some(d) = g.as_mut() else {
        return Ok((b.drain_step)());
    };
    d.draining = true;
    // Drain overrides disabled prefill for the entire shared session. Keep
    // software and hardware in agreement, including after another fd closes.
    // Do this before submitting the staged frame, which may need DMA progress.
    d.enabled = true;
    d.triggered = true;
    d.configure(b, true);
    d.refresh(b);
    if d.pending_len != 0 {
        let (_, fmt, _) = (b.params)();
        d.pending[d.pending_len..d.frame as usize].fill(if fmt == abi::AFMT_U8 { 128 } else { 0 });
        if (b.write_step)(&d.pending[..d.frame as usize])? == 0 {
            return Ok(false);
        }
        d.pending_len = 0;
    }
    if !(b.drain_step)() {
        return Ok(false);
    }
    d.accounting.consume(u64::MAX);
    d.last_frames = (b.progress)().0;
    d.draining = false;
    d.triggered = false;
    Ok(true)
}

/// Reset drops queued audio and resets counters, retaining negotiated geometry.
pub fn reset() {
    let Some(b) = hda_backend::ops() else { return };
    let mut g = DEVICE.lock();
    (b.reset)();
    if let Some(d) = g.as_mut() {
        d.accounting = Playback::new(d.accounting.geometry);
        d.last_frames = (b.progress)().0;
        d.pending_len = 0;
        d.started = false;
        d.triggered = false;
        d.enabled = true;
        d.draining = false;
    }
}

/// Return scalar query values or negotiate settings. Err means EINVAL/EBUSY
/// at the syscall boundary. Unsupported commands are left to ENOTTY there.
pub fn scalar(cmd: u32, value: i32) -> Result<i32, crate::AudioError> {
    let b = hda_backend::ops().ok_or(crate::AudioError::InvalidParam)?;
    let mut g = DEVICE.lock();
    let d = g.get_or_insert_with(|| Device::new(b));
    d.refresh(b);
    let (rate, fmt, channels) = (b.params)();
    let invalid = crate::AudioError::InvalidParam;
    match cmd {
        abi::GETCAPS => Ok(abi::CAP_TRIGGER | abi::CAP_OUTPUT),
        abi::GETFMTS => Ok(abi::FORMATS),
        abi::GETVERSION => Ok(0x040000),
        abi::READ_RATE => Ok(rate),
        abi::READ_BITS => Ok((sample_bytes(fmt) * 8).cast_signed()),
        abi::READ_CHANNELS => Ok(channels),
        abi::GETBLKSIZE => {
            d.started = true;
            Ok(d.accounting.geometry.fragment.cast_signed())
        }
        abi::GETODELAY => Ok(d.accounting.delay().cast_signed()),
        abi::GETTRIGGER => Ok(if d.enabled { abi::ENABLE_OUTPUT } else { 0 }),
        abi::SETTRIGGER => {
            if value & !abi::ENABLE_OUTPUT != 0 {
                return Err(invalid);
            }
            // The OSS manual requires disabling before prefill; SETTRIGGER
            // is not pause/resume. A late disable has no effect on a shared
            // active stream (including a drain), so other writers keep running.
            if value == 0 && d.triggered {
                return Ok(abi::ENABLE_OUTPUT);
            }
            d.enabled = value & abi::ENABLE_OUTPUT != 0;
            d.triggered |= d.enabled && d.accounting.delay() != 0;
            d.configure(b, d.enabled);
            Ok(value)
        }
        abi::POST => {
            d.triggered |= d.enabled && d.accounting.delay() != 0;
            d.configure(b, true);
            Ok(0)
        }
        abi::SETFRAGMENT => {
            let hint = value.cast_unsigned();
            if !(4..=30).contains(&(hint & 0xffff)) || !(2..=0x7fff).contains(&(hint >> 16)) {
                return Err(invalid);
            }
            // The specification defines this as a hint, never a guarantee.
            // A second opener cannot resize an active physical stream.
            if d.started || d.fragment_set {
                return Ok(value);
            }
            let free = (b.progress)().1;
            let geometry =
                Geometry::request(value.cast_unsigned(), free * d.frame, d.frame).ok_or(invalid)?;
            d.accounting = Playback::new(geometry);
            d.fragment_set = true;
            d.configure(b, false);
            Ok(value)
        }
        abi::SPEED | abi::SETFMT | abi::CHANNELS | abi::STEREO => {
            if value == 0 && cmd != abi::STEREO {
                return Ok(match cmd {
                    abi::SPEED => rate,
                    abi::SETFMT => fmt,
                    _ => channels,
                });
            }
            let current = match cmd {
                abi::SPEED => rate,
                abi::SETFMT => fmt,
                abi::STEREO => channels - 1,
                _ => channels,
            };
            if value == current {
                return Ok(current);
            }
            if d.started || d.accounting.delay() != 0 || d.draining {
                return Err(invalid);
            }
            let ok = match cmd {
                abi::SPEED => (b.set_rate)(value),
                abi::SETFMT => (b.set_format)(value),
                abi::CHANNELS => (b.set_channels)(value),
                _ => (0..=1).contains(&value) && (b.set_channels)(value + 1),
            };
            if !ok {
                return Err(invalid);
            }
            let (rate, fmt, channels) = (b.params)();
            let new_frame = sample_bytes(fmt) * channels.cast_unsigned();
            // Preserve the fragment hint in bytes, aligned to the new PCM frame.
            let old = d.accounting.geometry;
            let max = (b.progress)().1 * new_frame;
            let geometry = old.reframe(max, new_frame).ok_or(invalid)?;
            d.accounting = Playback::new(geometry);
            d.frame = new_frame;
            Ok(match cmd {
                abi::SPEED => rate,
                abi::SETFMT => fmt,
                abi::STEREO => channels - 1,
                _ => channels,
            })
        }
        _ => Err(invalid),
    }
}

#[must_use]
pub fn space() -> abi::AudioBufInfo {
    let Some(b) = hda_backend::ops() else {
        return abi::AudioBufInfo::default();
    };
    let mut g = DEVICE.lock();
    let d = g.get_or_insert_with(|| Device::new(b));
    let physical = d
        .refresh(b)
        .saturating_mul(d.frame)
        .saturating_sub(d.pending_len as u32);
    d.started = true;
    let mut info = d.accounting.space();
    info.bytes = info.bytes.min(physical.cast_signed());
    info.fragments = info.bytes / info.fragsize;
    if d.draining {
        info.bytes = 0;
        info.fragments = 0;
    }
    info
}

/// Copyout is performed while the position remains unacknowledged. This fixed
/// callback avoids losing fragment transitions on EFAULT or racing another query.
pub fn position(copyout: impl FnOnce(&abi::CountInfo) -> bool) -> bool {
    let Some(b) = hda_backend::ops() else {
        return false;
    };
    let mut g = DEVICE.lock();
    let d = g.get_or_insert_with(|| Device::new(b));
    d.refresh(b);
    if !copyout(&d.accounting.position()) {
        return false;
    }
    d.accounting.acknowledge_position();
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fake {
        queued: u32,
        threshold: u32,
        played: u64,
        format: i32,
        channels: i32,
        enabled: bool,
        running: bool,
        drain_pending: bool,
        last: [u8; 8],
        fault: Option<crate::AudioError>,
    }
    static FAKE: Spinlock<Fake> = Spinlock::new(Fake {
        queued: 0,
        threshold: 1,
        played: 0,
        format: abi::AFMT_S16_LE,
        channels: 2,
        enabled: true,
        running: false,
        drain_pending: false,
        last: [0; 8],
        fault: None,
    });
    fn submit(data: &[u8]) -> usize {
        let mut f = FAKE.lock();
        let frame = sample_bytes(f.format) * f.channels.cast_unsigned();
        let n = (data.len() as u32 / frame).min(16384 - f.queued);
        f.queued += n;
        if f.enabled && f.queued >= f.threshold {
            f.running = true;
        }
        let bytes = (n * frame) as usize;
        if bytes != 0 {
            let last = bytes.min(8);
            f.last[..last].copy_from_slice(&data[bytes - last..bytes]);
        }
        bytes
    }
    fn submit_step(data: &[u8]) -> Result<usize, crate::AudioError> {
        if let Some(e) = FAKE.lock().fault {
            return Err(e);
        }
        Ok(submit(data))
    }
    fn advance(frames: u32) {
        let mut f = FAKE.lock();
        if f.running {
            let n = frames.min(f.queued);
            f.queued -= n;
            f.played += u64::from(n);
        }
    }
    fn progress() -> (u64, u32) {
        let f = FAKE.lock();
        (f.played, 16384 - f.queued)
    }
    fn configure(threshold: u32, enabled: bool, force: bool) {
        let mut f = FAKE.lock();
        f.threshold = threshold;
        f.enabled = enabled;
        if enabled && f.queued != 0 && (force || f.queued >= threshold) {
            f.running = true;
        }
    }
    fn discard() {
        let mut f = FAKE.lock();
        f.queued = 0;
        f.running = false;
        f.drain_pending = false;
    }
    fn drain() -> bool {
        let mut f = FAKE.lock();
        f.enabled = true; // HDA forces output on to drain even disabled prefill.
        if !f.drain_pending {
            f.drain_pending = true;
            return false;
        }
        f.played += u64::from(f.queued) + 4800; // hardware tail silence is not user audio
        f.queued = 0;
        f.running = false;
        f.drain_pending = false;
        true
    }
    fn params() -> (i32, i32, i32) {
        let f = FAKE.lock();
        (48000, f.format, f.channels)
    }
    fn set_format(fmt: i32) -> bool {
        FAKE.lock().format = fmt;
        true
    }
    fn set_channels(ch: i32) -> bool {
        if !(1..=2).contains(&ch) {
            return false;
        }
        FAKE.lock().channels = ch;
        true
    }
    fn pause() {
        assert!(DEVICE.try_lock().is_some(), "no device lock across a wait");
    }
    fn pos() -> abi::CountInfo {
        let mut v = abi::CountInfo::default();
        assert!(position(|p| {
            v = *p;
            true
        }));
        v
    }
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn setup() {
        *DEVICE.lock() = None;
        discard();
        {
            let mut f = FAKE.lock();
            f.format = abi::AFMT_S16_LE;
            f.channels = 2;
            f.enabled = true;
            f.fault = None;
        }
        hda_backend::register(Ops {
            write: submit,
            write_step: submit_step,
            stop: discard,
            progress,
            configure,
            reset: discard,
            drain_step: drain,
            pause,
            params,
            set_rate: |_| true,
            set_format,
            set_channels,
        });
        open();
    }

    #[test]
    fn playback_protocol_with_a_nonwaiting_backend() {
        let _serial = TEST_LOCK.lock().unwrap();
        setup();
        assert_eq!(
            scalar(abi::GETCAPS, 0).unwrap(),
            abi::CAP_TRIGGER | abi::CAP_OUTPUT
        );
        assert!(scalar(abi::SETFRAGMENT, -1).is_err());
        assert_eq!(scalar(abi::SETFRAGMENT, 0x0004_0004).unwrap(), 0x0004_0004);
        assert_eq!(space().bytes, 64);
        assert!(can_write());
        scalar(abi::SETTRIGGER, 0).unwrap();
        assert_eq!(write_step(&[1, 2, 3]).unwrap(), 3);
        assert_eq!(FAKE.lock().queued, 0);
        assert_eq!(write_step(&[4]).unwrap(), 1);
        assert_eq!(&FAKE.lock().last[..4], &[1, 2, 3, 4]);
        advance(1);
        assert_eq!(pos().bytes, 0); // disabled: position is stationary
        assert_eq!(write_step_with_state(&[0; 100]).unwrap(), (60, true)); // geometry bounds the write
        assert_eq!(write_step(&[0; 4]).unwrap(), 0);
        assert!(!can_write());
        assert_eq!(space().bytes, 0);
        scalar(abi::SETTRIGGER, abi::ENABLE_OUTPUT).unwrap();
        advance(5);
        assert!(!position(|_| false)); // EFAULT must not consume fragment transitions
        assert_eq!(
            pos(),
            abi::CountInfo {
                bytes: 20,
                blocks: 1,
                ptr: 20
            }
        );
        assert_eq!(pos().blocks, 0);
        assert!(can_write());
        assert_eq!(space().bytes, 20);
        open(); // A second opener does not reset the active stream.
        assert_eq!(scalar(abi::SPEED, 48000).unwrap(), 48000);
        assert_eq!(scalar(abi::SETFRAGMENT, 0x0010_000c).unwrap(), 0x0010_000c);
        assert_eq!(scalar(abi::GETODELAY, 0).unwrap(), 44);
        assert!(!sync_step().unwrap());
        assert_eq!(write_step(&[0; 4]).unwrap(), 0);
        assert!(!can_write());
        assert!(sync_step().unwrap());
        assert_eq!(scalar(abi::GETODELAY, 0).unwrap(), 0);
        assert_eq!(pos().bytes, 64); // excludes the simulated 4800 frames of tail silence
        reset();
        assert_eq!(pos().bytes, 0);
        closed();
        open();
        scalar(abi::SETFMT, abi::AFMT_U8).unwrap();
        scalar(abi::CHANNELS, 1).unwrap();
        assert_eq!(write_step(&[128; 16]).unwrap(), 16);
        scalar(abi::POST, 0).unwrap();
        advance(10);
        assert_eq!(pos().bytes, 10); // application bytes, not 16-bit stereo DMA bytes
        reset();
        closed();
        open();
        scalar(abi::SETFMT, abi::AFMT_S32_LE).unwrap();
        scalar(abi::CHANNELS, 2).unwrap();
        assert_eq!(write_step(&[0; 17]).unwrap(), 17);
        scalar(abi::POST, 0).unwrap();
        advance(1);
        assert_eq!(pos().bytes, 8);
        assert!(!sync_step().unwrap());
        assert!(sync_step().unwrap());
        assert_eq!(pos().bytes, 17);
        crate::stop(); // also verifies pause is called without DEVICE held
        open();
        assert_eq!(pos().bytes, 0);
        FAKE.lock().fault = Some(crate::AudioError::IoError);
        assert!(write_step(&[0; 8]).is_err()); // device failure must not become EAGAIN
        FAKE.lock().fault = None;
        assert_eq!(write_step(&[0; 3]).unwrap(), 3);
        FAKE.lock().fault = Some(crate::AudioError::IoError);
        assert!(sync_step().is_err()); // caller resets and reports EIO
        reset();
        FAKE.lock().fault = None;
        assert!(can_write());
    }

    #[test]
    fn disabled_prefill_close_releases_a_surviving_writer() {
        let _serial = TEST_LOCK.lock().unwrap();
        setup();
        open(); // two descriptors share the stream
        scalar(abi::SETFRAGMENT, 0x0004_0004).unwrap();
        scalar(abi::SETTRIGGER, 0).unwrap();
        assert_eq!(write_step(&[0; 64]).unwrap(), 64);
        assert_eq!(write_step(&[0; 4]).unwrap(), 0); // surviving writer waits
        assert!(!sync_step().unwrap()); // second descriptor closes
        assert!(!can_write());
        assert!(sync_step().unwrap());
        closed();
        assert!(can_write());
        // Complete the rest of dd without another open or explicit trigger.
        for _ in 0..200 {
            assert_eq!(write_step(&[0; 64]).unwrap(), 64);
            advance(16);
            assert_eq!(scalar(abi::GETODELAY, 0).unwrap(), 0);
            assert!(can_write());
        }
        assert_eq!(scalar(abi::GETTRIGGER, 0).unwrap(), abi::ENABLE_OUTPUT);
        crate::stop();
    }

    #[test]
    fn trigger_reset_and_overlapping_drains_leave_writers_progressing() {
        let _serial = TEST_LOCK.lock().unwrap();
        setup();
        scalar(abi::SETFRAGMENT, 0x0004_0004).unwrap();
        assert_eq!(write_step(&[0; 64]).unwrap(), 64);
        assert_eq!(write_step(&[0; 4]).unwrap(), 0);
        // Another opener can request prefill without stopping the active stream.
        assert_eq!(scalar(abi::SETTRIGGER, 0).unwrap(), abi::ENABLE_OUTPUT);
        assert_eq!(scalar(abi::GETTRIGGER, 0).unwrap(), abi::ENABLE_OUTPUT);
        advance(16);
        assert!(can_write());
        for during_drain in [false, true] {
            reset(); // HALT and RESET share this implementation
            scalar(abi::SETTRIGGER, 0).unwrap();
            assert_eq!(write_step(&[0; 63]).unwrap(), 63); // staged partial frame
            if during_drain {
                assert!(!sync_step().unwrap());
                assert_eq!(write_step(&[0; 4]).unwrap(), 0);
                assert_eq!(scalar(abi::SETTRIGGER, 0).unwrap(), abi::ENABLE_OUTPUT);
            }
            reset(); // cancels backend drain and software backpressure together
            assert!(can_write());
            assert_eq!(scalar(abi::GETTRIGGER, 0).unwrap(), abi::ENABLE_OUTPUT);
            assert_eq!(write_step(&[0; 64]).unwrap(), 64);
            advance(16);
            assert_eq!(scalar(abi::GETODELAY, 0).unwrap(), 0);
        }
        assert!(!sync_step().unwrap());
        assert!(sync_step().unwrap()); // another closer completes the shared drain
        closed();
        // A waiting closer can start its own drain; neither leaves a latch set.
        assert!(!sync_step().unwrap());
        assert!(sync_step().unwrap());
        closed();
        assert_eq!(write_step(&[0; 64]).unwrap(), 64);
        advance(16);
        assert!(can_write());
        crate::stop();
    }
}
