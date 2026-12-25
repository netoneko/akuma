//! `wavrec [-p] [-r RATE] [-c CHANNELS] [-d SECONDS] OUT.wav`: record `/dev/dsp`.
//!
//! `-p` waits in `ppoll(POLLIN)` before every read, as event-driven programs do.
//!
//! Opens `/dev/dsp` read-only (which claims the microphone), asks for S16_LE,
//! the channel count and the rate, writes whatever rate the device answers
//! into the WAV header, and records for the given time. At the end it prints
//! the peak level and the dominant frequency of the first channel, estimated
//! from zero crossings, so a test can check what was heard without leaving the
//! guest: `wavrec -d 2 /tmp/x.wav` then look for `freq ~1000 Hz`.

#![no_std]
#![no_main]

use libakuma::{arg, argc, close, exit, open, print, read_fd, syscall, write_fd};

#[cfg(target_arch = "x86_64")]
const IOCTL: u64 = 16;
#[cfg(target_arch = "aarch64")]
const IOCTL: u64 = 29;
#[cfg(target_arch = "x86_64")]
const PPOLL: u64 = 271;
#[cfg(target_arch = "aarch64")]
const PPOLL: u64 = 73;
const POLLIN: i16 = 1;
const O_RDONLY: u32 = 0;
const O_WRONLY: u32 = 1;
const O_CREAT: u32 = 0o100;
const O_TRUNC: u32 = 0o1000;
const SNDCTL_DSP_SPEED: u32 = 0xC004_5002;
const SNDCTL_DSP_SETFMT: u32 = 0xC004_5005;
const SNDCTL_DSP_CHANNELS: u32 = 0xC004_5006;
const AFMT_S16_LE: i32 = 0x0000_0010;

#[no_mangle]
pub extern "C" fn main() {
    let mut rate: u32 = 48_000;
    let mut channels: u32 = 2;
    let mut seconds: u32 = 3;
    let mut out: Option<&str> = None;
    let mut use_poll = false;
    let mut i = 1;
    while i < argc() {
        let a = arg(i).unwrap_or("");
        let num = |i: &mut u32| -> u32 {
            *i += 1;
            parse_u32(arg(*i).unwrap_or("")).unwrap_or_else(|| usage())
        };
        match a {
            "-r" => rate = num(&mut i),
            "-c" => channels = num(&mut i),
            "-d" => seconds = num(&mut i),
            "-p" => use_poll = true,
            _ if a.starts_with('-') => usage(),
            _ => out = Some(a),
        }
        i += 1;
    }
    let Some(path) = out else { usage() };

    let dsp = open("/dev/dsp", O_RDONLY);
    if dsp < 0 {
        print("wavrec: cannot open /dev/dsp for reading (no microphone, or another recording)\n");
        exit(1);
    }
    let mut fmt = AFMT_S16_LE;
    let mut ch = channels as i32;
    let mut hz = rate as i32;
    if dsp_set(dsp, SNDCTL_DSP_SETFMT, &mut fmt) != 0
        || dsp_set(dsp, SNDCTL_DSP_CHANNELS, &mut ch) != 0
        || dsp_set(dsp, SNDCTL_DSP_SPEED, &mut hz) != 0
        || fmt != AFMT_S16_LE
        || ch < 1
        || hz < 1
    {
        print("wavrec: device rejected S16_LE/channels/rate\n");
        exit(1);
    }
    let (ch, hz) = (ch as u32, hz as u32);
    let frame = 2 * ch;
    let total = u64::from(hz) * u64::from(seconds) * u64::from(frame);

    let wav = open(path, O_WRONLY | O_CREAT | O_TRUNC);
    if wav < 0 {
        print("wavrec: cannot create ");
        print(path);
        print("\n");
        exit(1);
    }
    if !write_all(wav, &header(hz, ch, total as u32)) {
        print("wavrec: write error\n");
        exit(1);
    }

    print("wavrec: recording ");
    print_u32(seconds);
    print(" s at ");
    print_u32(hz);
    print(" Hz, ");
    print_u32(ch);
    print(" ch\n");

    let mut buf = [0u8; 4096];
    let mut got: u64 = 0;
    let mut peak: i32 = 0;
    let mut crossings: u64 = 0;
    let mut last_positive = false;
    while got < total {
        let want = (total - got).min(buf.len() as u64) as usize;
        let want = want - want % frame as usize;
        if use_poll && !wait_readable(dsp) {
            print("wavrec: poll error\n");
            break;
        }
        let n = read_fd(dsp, &mut buf[..want]);
        if n <= 0 {
            print("wavrec: read error\n");
            break;
        }
        let n = n as usize;
        for f in buf[..n].chunks_exact(frame as usize) {
            let s = i32::from(i16::from_le_bytes([f[0], f[1]]));
            peak = peak.max(s.abs());
            // Hysteresis around zero so noise does not count as crossings.
            if s > 256 && !last_positive {
                last_positive = true;
                crossings += 1;
            } else if s < -256 {
                last_positive = false;
            }
        }
        if !write_all(wav, &buf[..n]) {
            print("wavrec: write error\n");
            break;
        }
        got += n as u64;
    }
    close(dsp);
    close(wav);

    let frames = got / u64::from(frame);
    print("wavrec: ");
    print_u32(frames as u32);
    print(" frames, peak ");
    print_u32(peak as u32);
    print(", freq ~");
    let freq = if frames == 0 { 0 } else { crossings * u64::from(hz) / frames };
    print_u32(freq as u32);
    print(" Hz\n");
    exit(if got == total { 0 } else { 1 });
}

/// `ppoll` for input with a 1 s timeout; false on error or timeout.
fn wait_readable(fd: i32) -> bool {
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    let mut p = PollFd { fd, events: POLLIN, revents: 0 };
    let ts: [i64; 2] = [1, 0];
    let r = syscall(PPOLL, &mut p as *mut PollFd as u64, 1, ts.as_ptr() as u64, 0, 8, 0) as i64;
    r == 1 && p.revents & POLLIN != 0
}

fn usage() -> ! {
    print("usage: wavrec [-p] [-r RATE] [-c CHANNELS] [-d SECONDS] OUT.wav\n");
    exit(2);
}

/// A 44-byte PCM WAV header for `data` bytes of S16_LE.
fn header(rate: u32, channels: u32, data: u32) -> [u8; 44] {
    let mut h = [0u8; 44];
    let mut put = |at: usize, b: &[u8]| h[at..at + b.len()].copy_from_slice(b);
    put(0, b"RIFF");
    put(4, &(36 + data).to_le_bytes());
    put(8, b"WAVEfmt ");
    put(16, &16u32.to_le_bytes());
    put(20, &1u16.to_le_bytes());
    put(22, &(channels as u16).to_le_bytes());
    put(24, &rate.to_le_bytes());
    put(28, &(rate * channels * 2).to_le_bytes());
    put(32, &((channels * 2) as u16).to_le_bytes());
    put(34, &16u16.to_le_bytes());
    put(36, b"data");
    put(40, &data.to_le_bytes());
    h
}

fn dsp_set(fd: i32, cmd: u32, val: &mut i32) -> i64 {
    syscall(IOCTL, fd as u64, u64::from(cmd), val as *mut i32 as u64, 0, 0, 0) as i64
}

fn write_all(fd: i32, mut b: &[u8]) -> bool {
    while !b.is_empty() {
        let n = write_fd(fd, b);
        if n <= 0 {
            return false;
        }
        b = &b[n as usize..];
    }
    true
}

fn parse_u32(s: &str) -> Option<u32> {
    if s.is_empty() {
        return None;
    }
    s.bytes().try_fold(0u32, |v, c| c.is_ascii_digit().then(|| v.checked_mul(10)?.checked_add(u32::from(c - b'0'))).flatten())
}

fn print_u32(mut v: u32) {
    let mut b = [0u8; 10];
    let mut i = b.len();
    loop {
        i -= 1;
        b[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    print(core::str::from_utf8(&b[i..]).unwrap_or("?"));
}
