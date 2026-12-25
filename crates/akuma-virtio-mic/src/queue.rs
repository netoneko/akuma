//! The split virtqueue, device side (virtio 1.2 §2.7): take a head from the
//! available ring, read its chain, publish a used element.
//!
//! Every value read from guest memory is the driver's to choose, so each is
//! checked before it is used: a head or `next` outside the table, a chain
//! longer than the table, or an available index more than a ring ahead of the
//! last one taken makes the queue [`Broken`] rather than steering the device.

use crate::GuestMem;

/// Descriptor flag: the chain continues at `next`.
const DESC_NEXT: u16 = 1;
/// Descriptor flag: the device writes this buffer.
const DESC_WRITE: u16 = 2;
/// Descriptor flag: an indirect table (not offered, so not accepted).
const DESC_INDIRECT: u16 = 4;
/// Available-ring flag: the driver does not want an interrupt.
const AVAIL_NO_INTERRUPT: u16 = 1;

/// Longest chain a request may have. A virtio-snd message is two or three
/// buffers; eight is room for a driver that splits its PCM.
pub const MAX_CHAIN: usize = 8;

/// The driver broke the queue protocol; the device must be reset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Broken;

/// One descriptor, as read from the table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Desc {
    /// Guest-physical address.
    pub addr: u64,
    /// Length in bytes.
    pub len: u32,
    /// The device writes it (otherwise it reads it).
    pub write: bool,
}

/// A request's chain: its descriptors in order.
#[derive(Clone, Copy, Debug, Default)]
pub struct Chain {
    /// The head index, which completes the request.
    pub head: u16,
    descs: [Desc; MAX_CHAIN],
    n: usize,
}

impl Chain {
    /// No descriptors.
    pub const EMPTY: Self = Self { head: 0, descs: [Desc { addr: 0, len: 0, write: false }; MAX_CHAIN], n: 0 };

    /// The descriptors.
    #[must_use]
    pub fn descs(&self) -> &[Desc] {
        &self.descs[..self.n]
    }

    /// Total bytes the device reads, then writes.
    #[must_use]
    pub fn lens(&self) -> (u64, u64) {
        self.descs().iter().fold((0, 0), |(r, w), d| {
            if d.write { (r, w + u64::from(d.len)) } else { (r + u64::from(d.len), w) }
        })
    }

    /// Copy up to `dst.len()` device-readable bytes, in chain order. Returns
    /// how many were copied, `None` if memory refused.
    pub fn read(&self, mem: &dyn GuestMem, dst: &mut [u8]) -> Option<usize> {
        let mut at = 0;
        for d in self.descs().iter().filter(|d| !d.write) {
            if at == dst.len() {
                break;
            }
            let n = (dst.len() - at).min(d.len as usize);
            if !mem.read(d.addr, &mut dst[at..at + n]) {
                return None;
            }
            at += n;
        }
        Some(at)
    }

    /// Write `src` at byte `off` of the device-writable part of the chain.
    /// False if it does not fit or memory refused.
    pub fn write_at(&self, mem: &dyn GuestMem, mut off: u64, mut src: &[u8]) -> bool {
        for d in self.descs().iter().filter(|d| d.write) {
            if src.is_empty() {
                break;
            }
            let len = u64::from(d.len);
            if off >= len {
                off -= len;
                continue;
            }
            // `off < len <= u32::MAX`, so both fit in usize on every target.
            let room = (len - off) as usize;
            let n = room.min(src.len());
            if !mem.write(d.addr + off, &src[..n]) {
                return false;
            }
            src = &src[n..];
            off = 0;
        }
        src.is_empty()
    }
}

/// One queue's configuration and the device's position in it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Queue {
    /// Entries (a power of two), 0 while unconfigured.
    pub num: u16,
    /// QueueReady.
    pub ready: bool,
    /// Descriptor table.
    pub desc: u64,
    /// Available ring.
    pub avail: u64,
    /// Used ring.
    pub used: u64,
    /// Next available slot to take (free-running).
    last_avail: u16,
    /// Next used slot to fill (free-running).
    used_idx: u16,
}

fn rd16(m: &dyn GuestMem, gpa: u64) -> Option<u16> {
    let mut b = [0u8; 2];
    m.read(gpa, &mut b).then(|| u16::from_le_bytes(b))
}

impl Queue {
    /// Unconfigured.
    pub const EMPTY: Self = Self { num: 0, ready: false, desc: 0, avail: 0, used: 0, last_avail: 0, used_idx: 0 };

    /// Forget the device's position (QueueReady going up).
    pub fn restart(&mut self) {
        self.last_avail = 0;
        self.used_idx = 0;
    }

    /// Is the queue usable?
    #[must_use]
    pub const fn live(&self) -> bool {
        self.ready && self.num != 0
    }

    /// The next available request, if the driver has made one available.
    pub fn take(&mut self, mem: &dyn GuestMem) -> Result<Option<Chain>, Broken> {
        if !self.live() {
            return Ok(None);
        }
        let idx = rd16(mem, self.avail + 2).ok_or(Broken)?;
        if idx == self.last_avail {
            return Ok(None);
        }
        // More outstanding than the ring holds is a broken driver, not a busy one.
        if idx.wrapping_sub(self.last_avail) > self.num {
            return Err(Broken);
        }
        let slot = u64::from(self.last_avail % self.num);
        let head = rd16(mem, self.avail + 4 + 2 * slot).ok_or(Broken)?;
        self.last_avail = self.last_avail.wrapping_add(1);
        self.chain(mem, head).map(Some)
    }

    fn chain(&self, mem: &dyn GuestMem, head: u16) -> Result<Chain, Broken> {
        let mut c = Chain { head, ..Chain::default() };
        let mut i = head;
        loop {
            if i >= self.num || c.n == MAX_CHAIN || c.n == usize::from(self.num) {
                return Err(Broken);
            }
            let mut b = [0u8; 16];
            if !mem.read(self.desc + 16 * u64::from(i), &mut b) {
                return Err(Broken);
            }
            let flags = u16::from_le_bytes([b[12], b[13]]);
            if flags & DESC_INDIRECT != 0 {
                return Err(Broken);
            }
            let mut addr = [0u8; 8];
            addr.copy_from_slice(&b[..8]);
            c.descs[c.n] = Desc {
                addr: u64::from_le_bytes(addr),
                len: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
                write: flags & DESC_WRITE != 0,
            };
            c.n += 1;
            if flags & DESC_NEXT == 0 {
                return Ok(c);
            }
            i = u16::from_le_bytes([b[14], b[15]]);
        }
    }

    /// Publish `head` as used with `len` bytes written. Returns whether the
    /// driver wants an interrupt for it; `Err` if memory refused.
    pub fn complete(&mut self, mem: &dyn GuestMem, head: u16, len: u32) -> Result<bool, Broken> {
        let slot = u64::from(self.used_idx % self.num);
        let mut elem = [0u8; 8];
        elem[..4].copy_from_slice(&u32::from(head).to_le_bytes());
        elem[4..].copy_from_slice(&len.to_le_bytes());
        if !mem.write(self.used + 4 + 8 * slot, &elem) {
            return Err(Broken);
        }
        self.used_idx = self.used_idx.wrapping_add(1);
        // The element is written before the index that publishes it.
        if !mem.write(self.used + 2, &self.used_idx.to_le_bytes()) {
            return Err(Broken);
        }
        let flags = rd16(mem, self.avail).ok_or(Broken)?;
        Ok(flags & AVAIL_NO_INTERRUPT == 0)
    }
}
