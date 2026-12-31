//! Incremental accumulation of an HTTP request head.
//!
//! The old server did **one** `read()` per connection and treated whatever
//! arrived as the whole request. That is wrong twice: a request split across
//! TCP segments (the normal case for anything but the tiniest requests) was
//! parsed truncated, and a client sending slowly held the server — which is why
//! the server forked a child per slow request.
//!
//! [`HeadBuf`] is the replacement: bytes are fed in as they arrive (any number
//! of reads), and the buffer reports the moment a full head is present — the
//! first `\r\n\r\n` (or bare-`\n\n`) terminator — or that the buffer filled
//! without one, which maps to `400 Bad Request`.
//!
//! Nothing here allocates: the buffer is a fixed array inside the connection
//! slot, sized [`conn::REQ_BUF`]. A head larger than that is a refused request,
//! not a grown buffer — the same trade as the 403 on a too-long path.

/// Result of feeding bytes into a [`HeadBuf`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feed {
    /// No terminator yet; keep reading.
    NeedMore,
    /// A complete head is in the buffer; `usize` is its total length including
    /// the terminator. Bytes after it (if any) are the start of a POST body.
    Complete(usize),
    /// The buffer filled without a terminator. The request is refused (400);
    /// there is no point reading further.
    TooLong,
}

/// A fixed buffer that accumulates bytes until an HTTP head terminator shows
/// up. One per connection slot; reused across visitors via [`clear`].
///
/// [`clear`]: HeadBuf::clear
pub struct HeadBuf<const N: usize> {
    buf: [u8; N],
    /// Bytes received so far (write position).
    len: usize,
    /// Bytes already scanned for a terminator, so a growing buffer is scanned
    /// once, not once per fed byte.
    scanned: usize,
}

impl<const N: usize> HeadBuf<N> {
    #[must_use]
    pub const fn new() -> Self {
        Self { buf: [0; N], len: 0, scanned: 0 }
    }

    /// Empty the buffer for the next visitor on this slot.
    pub fn clear(&mut self) {
        self.len = 0;
        self.scanned = 0;
    }

    /// Where the next read should land.
    #[must_use]
    pub fn spare(&mut self) -> &mut [u8] {
        &mut self.buf[self.len..]
    }

    /// Account for `n` bytes written into [`spare`](HeadBuf::spare) and rescan
    /// for a terminator.
    ///
    /// The scan is two passes over the newly-relevant range — `\r\n\r\n`
    /// first, then bare `\n\n` — matching the old single-shot
    /// `find("\r\n\r\n")` / `find("\n\n")` precedence exactly: a `\n\n` that
    /// appears *before* a later `\r\n\r\n` does not end the head, exactly as
    /// the old `find`-based code behaved.
    pub fn fed(&mut self, n: usize) -> Feed {
        self.len += n;
        // A 4-byte pattern can span the previous scan boundary by up to 3
        // bytes, so back up before scanning the new tail.
        let from = self.scanned.saturating_sub(3);
        if let Some(end) = find_head_end(&self.buf[from..self.len]) {
            self.scanned = self.len;
            return Feed::Complete(from + end);
        }
        self.scanned = self.len;
        if self.len >= N {
            Feed::TooLong
        } else {
            Feed::NeedMore
        }
    }

    /// The head accumulated so far (`buf[..len]`), for logging or parsing.
    #[must_use]
    pub fn head(&self) -> &[u8] {
        &self.buf[..self.len]
    }

    /// Bytes after the head — the first piece of a POST body. Only meaningful
    /// once [`Feed::Complete`] returned `head_end`.
    #[must_use]
    pub fn remainder(&self, head_end: usize) -> &[u8] {
        &self.buf[head_end..self.len]
    }

    /// Bytes received so far.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether nothing has been fed yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl<const N: usize> Default for HeadBuf<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// Find where the head ends in `data`: the first `\r\n\r\n` (preferred) or
/// `\n\n`, returning the offset *past* the terminator. `None` if absent.
#[must_use]
pub fn find_head_end(data: &[u8]) -> Option<usize> {
    let len = data.len();
    if len >= 4 {
        let mut i = 0;
        while i + 4 <= len {
            if data[i] == b'\r' && data[i + 1] == b'\n' && data[i + 2] == b'\r' && data[i + 3] == b'\n'
            {
                return Some(i + 4);
            }
            i += 1;
        }
    }
    if len >= 2 {
        let mut i = 0;
        while i + 2 <= len {
            if data[i] == b'\n' && data[i + 1] == b'\n' {
                return Some(i + 2);
            }
            i += 1;
        }
    }
    None
}
