//! `vol`'s pure half: what the command line means and how a level is shown.
//!
//! ```text
//! vol             show master and pcm volume (0-100, left/right)
//! vol 60          set master volume to 60%
//! vol +10 / -10   raise or lower master volume by 10
//! vol pcm 80      set the pcm control instead (multiplies with master)
//! ```
//!
//! Every player's sound goes through both controls; a player's own volume
//! applies on top. The kernel mixer is classic OSS: `SOUND_MIXER_READ_*` /
//! `SOUND_MIXER_WRITE_*` on `/dev/mixer`, one `int` holding left in bits 0-7
//! and right in bits 8-15, each 0-100.

#![cfg_attr(not(test), no_std)]

/// The mixer device.
pub const DEV: &str = "/dev/mixer";

/// The two controls `vol` knows, in the order it prints them.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Control {
    Master,
    Pcm,
}

impl Control {
    pub const ALL: [Self; 2] = [Self::Master, Self::Pcm];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Master => "master",
            Self::Pcm => "pcm",
        }
    }

    /// The OSS channel number: `SOUND_MIXER_VOLUME` 0, `SOUND_MIXER_PCM` 4.
    #[must_use]
    pub const fn channel(self) -> u32 {
        match self {
            Self::Master => 0,
            Self::Pcm => 4,
        }
    }

    /// `_IOR('M', channel, int)`.
    #[must_use]
    pub const fn read_request(self) -> u32 {
        0x8004_4D00 | self.channel()
    }

    /// `_IOWR('M', channel, int)`.
    #[must_use]
    pub const fn write_request(self) -> u32 {
        0xC004_4D00 | self.channel()
    }
}

/// A change to one control.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Change {
    /// Set both sides to this percentage.
    Set(i32),
    /// Move both sides to the left side's level plus this (may be negative).
    By(i32),
}

/// What a command line asks for.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Command {
    Show,
    Change(Control, Change),
}

/// The command line was not one `vol` understands; print the usage.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct Usage;

pub const USAGE: &str = "usage: vol [master|pcm] [N | +N | -N]   (0-100; no number shows both controls)\n";

/// Parse the arguments after argv[0].
pub fn parse(args: &[&str]) -> Result<Command, Usage> {
    let (control, rest) = match args.first() {
        Some(&"master") => (Control::Master, &args[1..]),
        Some(&"pcm") => (Control::Pcm, &args[1..]),
        _ => (Control::Master, args),
    };
    match rest {
        [] => Ok(Command::Show),
        [n] => {
            let value: i32 = n.parse().map_err(|_| Usage)?;
            let change = if n.starts_with(['+', '-']) { Change::By(value) } else { Change::Set(value) };
            Ok(Command::Change(control, change))
        }
        _ => Err(Usage),
    }
}

/// Split the mixer's `int` into `(left, right)`.
#[must_use]
pub const fn split(raw: i32) -> (u8, u8) {
    ((raw & 0xFF) as u8, ((raw >> 8) & 0xFF) as u8)
}

/// The `int` that sets both sides to `pct`, clamped to 0-100.
#[must_use]
pub fn both(pct: i32) -> i32 {
    let p = pct.clamp(0, 100);
    p | (p << 8)
}

/// The level a change asks for, given the control's current left side.
#[must_use]
pub fn target(change: Change, left: u8) -> i32 {
    match change {
        Change::Set(n) => n,
        Change::By(d) => i32::from(left).saturating_add(d),
    }
}

/// One line of output, `master: 60%` or `master: 60% / 40%`, into `out`; returns its length.
pub fn line(control: Control, raw: i32, out: &mut [u8; 32]) -> usize {
    let (l, r) = split(raw);
    let mut n = 0;
    let mut put = |b: &[u8]| {
        out[n..n + b.len()].copy_from_slice(b);
        n += b.len();
    };
    put(control.name().as_bytes());
    put(b": ");
    put_pct(&mut put, l);
    if l != r {
        put(b" / ");
        put_pct(&mut put, r);
    }
    put(b"\n");
    n
}

fn put_pct(put: &mut impl FnMut(&[u8]), v: u8) {
    let mut d = [0u8; 3];
    let mut i = d.len();
    let mut v = v;
    loop {
        i -= 1;
        d[i] = b'0' + v % 10;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    put(&d[i..]);
    put(b"%");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_form_the_script_took() {
        assert_eq!(parse(&[]), Ok(Command::Show));
        assert_eq!(parse(&["master"]), Ok(Command::Show));
        assert_eq!(parse(&["60"]), Ok(Command::Change(Control::Master, Change::Set(60))));
        assert_eq!(parse(&["+10"]), Ok(Command::Change(Control::Master, Change::By(10))));
        assert_eq!(parse(&["-10"]), Ok(Command::Change(Control::Master, Change::By(-10))));
        assert_eq!(parse(&["pcm", "80"]), Ok(Command::Change(Control::Pcm, Change::Set(80))));
        assert_eq!(parse(&["pcm", "-5"]), Ok(Command::Change(Control::Pcm, Change::By(-5))));
        assert_eq!(parse(&["loud"]), Err(Usage));
        assert_eq!(parse(&["60", "70"]), Err(Usage));
        assert_eq!(parse(&["pcm", "x"]), Err(Usage));
    }

    #[test]
    fn requests_are_the_oss_mixer_ioctls() {
        assert_eq!(Control::Master.read_request(), 0x8004_4D00);
        assert_eq!(Control::Pcm.read_request(), 0x8004_4D04);
        assert_eq!(Control::Master.write_request(), 0xC004_4D00);
        assert_eq!(Control::Pcm.write_request(), 0xC004_4D04);
    }

    #[test]
    fn levels_clamp_and_relative_changes_start_from_the_left_side() {
        assert_eq!(both(60), 60 | 60 << 8);
        assert_eq!(both(130), 100 | 100 << 8);
        assert_eq!(both(-4), 0);
        assert_eq!(target(Change::By(10), 95), 105, "clamping is both()'s");
        assert_eq!(target(Change::By(-10), 5), -5);
        assert_eq!(target(Change::Set(42), 90), 42);
        assert_eq!(split(70 | 40 << 8), (70, 40));
    }

    #[test]
    fn lines_match_the_script() {
        let mut b = [0u8; 32];
        let n = line(Control::Master, both(60), &mut b);
        assert_eq!(&b[..n], b"master: 60%\n");
        let n = line(Control::Pcm, 100 | 0 << 8, &mut b);
        assert_eq!(&b[..n], b"pcm: 100% / 0%\n");
        let n = line(Control::Master, 0, &mut b);
        assert_eq!(&b[..n], b"master: 0%\n");
    }
}
