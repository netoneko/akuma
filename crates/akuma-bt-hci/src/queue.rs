//! The bounded packet queue between a controller and its one reader.
//!
//! A byte ring of `N` bytes holding records `[len_lo, len_hi, type, bytes..]`,
//! where `len` counts the type byte and the bytes. Fixed size, no allocation:
//! a reader that stops reading costs at most `N` bytes, and the packets that
//! do not fit are counted and dropped rather than blocking the controller's
//! poll loop.

/// Packets of up to this many bytes (type byte included) are queued.
pub const MAX_RECORD: usize = 1 + 4 + 1021;

/// A FIFO of whole H4 packets.
#[derive(Debug, Clone)]
pub struct PacketQueue<const N: usize> {
    buf: [u8; N],
    head: usize,
    used: usize,
    packets: usize,
    /// Packets dropped because the queue was full.
    pub dropped: u32,
}

impl<const N: usize> Default for PacketQueue<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> PacketQueue<N> {
    /// An empty queue.
    #[must_use]
    pub const fn new() -> Self {
        Self { buf: [0; N], head: 0, used: 0, packets: 0, dropped: 0 }
    }

    /// Packets waiting.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.packets
    }

    /// Nothing waiting?
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.packets == 0
    }

    /// Drop everything (the reader went away).
    pub const fn clear(&mut self) {
        self.head = 0;
        self.used = 0;
        self.packets = 0;
    }

    fn put(&mut self, at: usize, bytes: &[u8]) {
        for (i, b) in bytes.iter().enumerate() {
            self.buf[(at + i) % N] = *b;
        }
    }

    /// Queue packet `bytes` of H4 type `ty`. `false` (and counted) if it did
    /// not fit, or is longer than [`MAX_RECORD`].
    pub fn push(&mut self, ty: u8, bytes: &[u8]) -> bool {
        let len = 1 + bytes.len();
        if len > MAX_RECORD || 2 + len > N - self.used {
            self.dropped = self.dropped.saturating_add(1);
            return false;
        }
        let tail = (self.head + self.used) % N;
        // `len <= MAX_RECORD < 65536`.
        let l = (len as u16).to_le_bytes();
        self.put(tail, &l);
        self.put(tail + 2, &[ty]);
        self.put(tail + 3, bytes);
        self.used += 2 + len;
        self.packets += 1;
        true
    }

    /// The length (type byte included) of the next packet.
    #[must_use]
    pub fn peek_len(&self) -> Option<usize> {
        (self.packets > 0).then(|| usize::from(u16::from_le_bytes([self.buf[self.head], self.buf[(self.head + 1) % N]])))
    }

    /// Copy the next packet into `out`, type byte first, and remove it.
    /// Returns the bytes copied: a short `out` truncates the packet and the
    /// rest is discarded, as a datagram read does.
    pub fn pop_into(&mut self, out: &mut [u8]) -> Option<usize> {
        let len = self.peek_len()?;
        let n = len.min(out.len());
        for (i, o) in out[..n].iter_mut().enumerate() {
            *o = self.buf[(self.head + 2 + i) % N];
        }
        self.head = (self.head + 2 + len) % N;
        self.used -= 2 + len;
        self.packets -= 1;
        if self.packets == 0 {
            self.head = 0;
        }
        Some(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifo_with_type_prefix() {
        let mut q = PacketQueue::<64>::new();
        assert!(q.push(4, &[0x0e, 1, 0]));
        assert!(q.push(2, &[1, 0, 0, 0]));
        let mut b = [0u8; 16];
        assert_eq!(q.pop_into(&mut b), Some(4));
        assert_eq!(&b[..4], &[4, 0x0e, 1, 0]);
        assert_eq!(q.pop_into(&mut b), Some(5));
        assert_eq!(&b[..5], &[2, 1, 0, 0, 0]);
        assert_eq!(q.pop_into(&mut b), None);
    }

    #[test]
    fn wraps_and_drops_when_full() {
        let mut q = PacketQueue::<16>::new();
        assert!(q.push(4, &[1, 2, 3, 4, 5])); // 8 bytes
        assert!(q.push(4, &[6, 7, 8, 9, 10])); // 16
        assert!(!q.push(4, &[0]));
        assert_eq!(q.dropped, 1);
        let mut b = [0u8; 8];
        assert_eq!(q.pop_into(&mut b), Some(6));
        assert!(q.push(4, &[11, 12, 13])); // wraps
        assert_eq!(q.pop_into(&mut b), Some(6));
        assert_eq!(&b[..6], &[4, 6, 7, 8, 9, 10]);
        assert_eq!(q.pop_into(&mut b), Some(4));
        assert_eq!(&b[..4], &[4, 11, 12, 13]);
        assert!(q.is_empty());
    }

    #[test]
    fn a_short_read_truncates_and_consumes() {
        let mut q = PacketQueue::<32>::new();
        q.push(4, &[1, 2, 3, 4]);
        q.push(4, &[9]);
        let mut b = [0u8; 2];
        assert_eq!(q.pop_into(&mut b), Some(2));
        assert_eq!(b, [4, 1]);
        assert_eq!(q.pop_into(&mut b), Some(2));
        assert_eq!(b, [4, 9]);
    }

    #[test]
    fn oversize_records_are_refused() {
        let mut q = PacketQueue::<4096>::new();
        assert!(!q.push(2, &[0; MAX_RECORD]));
        assert!(q.push(2, &[0; MAX_RECORD - 1]));
    }
}
