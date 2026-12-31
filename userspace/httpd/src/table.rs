//! The fixed connection table.
//!
//! 64 slots, allocated once as a `static`-shaped array in `main`, for the life
//! of the server. There is no allocation per visitor: accepting a connection
//! claims an unused slot, closing it wipes it for the next one. When the table
//! is full the new visitor is answered **503 Service Unavailable** immediately
//! and closed — telling the client now beats letting it hang in the listen
//! backlog until some other visitor leaves, and beats dropping it silently
//! (a silent drop looks like a network fault and browsers retry on their own
//! schedule; a 503 is an honest, legible answer).
//!
//! Why 64: the old server kept 32 forked children at once (`MAX_KIDS`) plus
//! itself, so 64 slots is a strict widening, and the per-slot cost — a 4 KiB
//! head buffer, a 4 KiB staging buffer, a 256-byte header block and some
//! dozen words of timers — is ~8.3 KiB of static storage per slot.

use crate::conn::Conn;

/// Connections served at once. The brief said 64 is enough; that matches the
/// kernel's own process-table instincts (`MAX_PROCESSES = 64`) too.
pub const MAX_CONNS: usize = 64;

/// Per-visitor static storage in bytes (head + staging + header block), so the
/// cost of a wider table is stated where the width is chosen.
pub const PER_SLOT_BYTES: usize =
    crate::conn::REQ_BUF + crate::conn::DATA_BUF + crate::conn::HDR_BUF;

/// The slot table. `count` tracks how many slots are open so the accept path
/// can answer the full-table case without a scan.
pub struct Table {
    pub slots: [Conn; MAX_CONNS],
    count: usize,
}

impl Table {
    /// All slots fresh; no syscall happens here, so this is `const`.
    #[must_use]
    pub const fn new() -> Self {
        Self { slots: [const { Conn::new() }; MAX_CONNS], count: 0 }
    }

    /// Slots currently serving visitors.
    #[must_use]
    pub const fn count(&self) -> usize {
        self.count
    }

    /// Whether a new visitor can be taken.
    #[must_use]
    pub const fn is_full(&self) -> bool {
        self.count >= MAX_CONNS
    }

    /// Claim the first free slot, if any. Slots are scanned from 0, so the
    /// lowest-indexed slot is reused first — a deliberate, predictable order.
    pub fn take(&mut self, fd: i32, now_us: u64) -> Option<usize> {
        let mut i = 0;
        while i < MAX_CONNS {
            if self.slots[i].fd < 0 {
                self.slots[i].open(fd, now_us);
                self.count += 1;
                return Some(i);
            }
            i += 1;
        }
        None
    }

    /// Release slot `i` (the server must already have closed its fds and
    /// reaped its child).
    pub fn release(&mut self, i: usize) {
        if i < MAX_CONNS && self.slots[i].fd >= 0 {
            self.slots[i].reset();
            self.count -= 1;
        }
    }
}

impl Default for Table {
    fn default() -> Self {
        Self::new()
    }
}
