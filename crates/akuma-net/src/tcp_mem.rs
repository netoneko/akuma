//! How large a TCP socket's buffers are, and how much heap they may take together.
//!
//! A sender has at most one receive buffer in flight a round trip, so the buffer is a download's speed limit: 3 MiB
//! for 400 Mbit/s at 60 ms. Shown and set as Linux does, in `/proc/sys/net/ipv4/tcp_rmem` and `tcp_wmem`; one socket's
//! are set with `SO_RCVBUF`/`SO_SNDBUF` before it connects.

use core::sync::atomic::{AtomicUsize, Ordering};

/// The smallest buffer, a listener pool's, and what every socket gets when the budget is spent.
pub const SMALL: usize = 16 * 1024;
/// The largest that `max` may be set to.
const LARGEST: usize = 64 * 1024 * 1024;

/// A listener's pool holds eight sockets for its whole life, so their buffers are at most this.
pub const POOLED: usize = 256 * 1024;
/// [`take`]'s `share` for a socket of `socket(2)`, and for one of a listener's pool.
pub const CONNECTION: usize = 8;
pub const LISTENER: usize = 64;

/// One direction's sizes: the default of a `socket(2)` socket, and the most `setsockopt` may ask for.
pub struct Sizes {
    default: AtomicUsize,
    max: AtomicUsize,
}

pub static RECV: Sizes = Sizes::new(4 * 1024 * 1024, 16 * 1024 * 1024);
/// Larger was slower over the internet: 2 MiB sent 4.7 MB/s on a 53 Mbit/s line that 512 KiB filled.
pub static SEND: Sizes = Sizes::new(512 * 1024, 16 * 1024 * 1024);

/// Bytes of heap that buffers above [`SMALL`] may still take. 0 until the kernel calls [`set_budget`], so a kernel
/// that never does keeps the small ones.
static LEFT: AtomicUsize = AtomicUsize::new(0);

impl Sizes {
    const fn new(default: usize, max: usize) -> Self {
        Self { default: AtomicUsize::new(default), max: AtomicUsize::new(max) }
    }

    #[must_use]
    pub fn default_size(&self) -> usize {
        self.default.load(Ordering::Relaxed)
    }

    /// The size a request for `asked` bytes gets, budget aside.
    #[must_use]
    pub fn clamp(&self, asked: usize) -> usize {
        asked.clamp(SMALL, self.max.load(Ordering::Relaxed))
    }

    /// `min default max`, as the sysctl file reads.
    #[must_use]
    pub fn triple(&self) -> [usize; 3] {
        [SMALL, self.default_size(), self.max.load(Ordering::Relaxed)]
    }

    /// Take a write to the sysctl file: `min default max`, or the default alone. `min` is read and not used.
    /// `false`, and nothing changed, for anything else.
    pub fn set(&self, text: &[u8]) -> bool {
        let Ok(text) = core::str::from_utf8(text) else { return false };
        let mut v = [0usize; 3];
        let mut n = 0;
        for word in text.split_ascii_whitespace() {
            let (Some(slot), Ok(value)) = (v.get_mut(n), word.parse()) else { return false };
            *slot = value;
            n += 1;
        }
        let (default, max) = match n {
            1 => (v[0], self.max.load(Ordering::Relaxed).max(v[0])),
            3 => (v[1], v[2]),
            _ => return false,
        };
        if default < SMALL || default > max || max > LARGEST {
            return false;
        }
        self.default.store(default, Ordering::Relaxed);
        self.max.store(max, Ordering::Relaxed);
        true
    }
}

/// Let up to `bytes` of heap go to buffers above [`SMALL`]. Called once, at network init.
pub fn set_budget(bytes: usize) {
    LEFT.store(bytes, Ordering::Relaxed);
}

/// Take up to `want` bytes from the budget and return how many. Give the answer back with [`release`].
///
/// Never more than one `share`-th of what is left ([`CONNECTION`] or [`LISTENER`]), so many connections get smaller
/// buffers and not a few large ones and the rest [`SMALL`]. [`SMALL`] costs no budget.
#[must_use]
pub fn take(want: usize, share: usize) -> usize {
    let mut got = SMALL;
    let _ = LEFT.try_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
        got = size_for(want, left / share);
        if got == SMALL { None } else { left.checked_sub(got) }
    });
    got
}

fn size_for(want: usize, most: usize) -> usize {
    let mut size = want;
    while size > SMALL && size > most {
        size /= 2;
    }
    size.max(SMALL)
}

/// Return a buffer of `size` bytes, as [`take`] granted it.
pub fn release(size: usize) {
    if size > SMALL {
        LEFT.fetch_add(size, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_shrink_with_the_budget() {
        const M: usize = 1024 * 1024;
        assert_eq!(size_for(4 * M, 0), SMALL, "no budget until the kernel sets one");
        assert_eq!(size_for(4 * M, 32 * M / CONNECTION), 4 * M);
        assert_eq!(size_for(4 * M, 31 * M / CONNECTION), 2 * M);
        assert_eq!(size_for(4 * M, M / CONNECTION), 128 * 1024);
        assert_eq!(size_for(SMALL, 32 * M), SMALL);
        assert_eq!(size_for(POOLED, 8 * M / LISTENER), 128 * 1024);
        assert_eq!(size_for(20_000, 100), SMALL, "never below the smallest");
    }

    #[test]
    fn the_sysctl_text() {
        let s = Sizes::new(100_000, 200_000);
        assert!(s.set(b"4096 131072 6291456\n"));
        assert_eq!(s.triple(), [SMALL, 131_072, 6_291_456]);
        assert!(s.set(b"8000000"), "a default alone raises the maximum");
        assert_eq!(s.triple(), [SMALL, 8_000_000, 8_000_000]);
        for bad in [&b""[..], b"1", b"4096 131072", b"1 2 3 4", b"x", b"4096 300000 200000", b"999999999999", b"\xff"] {
            assert!(!s.set(bad), "{bad:?}");
        }
        assert_eq!(s.triple(), [SMALL, 8_000_000, 8_000_000]);
        assert_eq!((s.clamp(1), s.clamp(50_000), s.clamp(usize::MAX)), (SMALL, 50_000, 8_000_000));
    }
}
