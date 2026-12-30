//! The per-connection state machine.
//!
//! One [`Conn`] is one visitor. The server (`main.rs`) owns the poll loop and
//! does the syscalls; everything that is a *decision* — what to do with bytes
//! that arrived, what to stage for writing, whether a connection has outlived
//! its limits — is a method here, over plain data, so the host tests can drive
//! a connection without a socket, a file, or a CGI child.
//!
//! Syscalls cross into this type only as plain values: the write side is a
//! caller-supplied closure ([`Conn::flush_out`]), the read side is "main read
//! into the spare, then call `fed_*`". No allocation happens anywhere in this
//! type — every buffer below is a fixed array, one per slot, alive for the
//! life of the server (see [`table::Table`]).

use crate::cgi;
use crate::head::{Feed, HeadBuf};
use crate::parse::{self, Method, PATH_BUF};
use crate::resp::{self, FixedBuf};

use core::fmt::Write as _;

/// Per-connection request-head buffer. 4 KiB × 64 slots is 256 KiB of static
/// storage; the old server had a single shared 8 KiB buffer but could only
/// serve one visitor at a time, which is precisely what this file exists to
/// change. A head that does not fit is refused with 400, not truncated.
pub const REQ_BUF: usize = 4096;

/// Per-connection staging buffer, three jobs, never two at once: the file
/// chunk being sent (large files are streamed in pieces, never read whole —
/// the old server also streamed, through a shared buffer), the CGI scan buffer
/// while the header/body boundary is being looked for, and the pending CGI
/// output waiting for a slow client. 4 KiB, the old `CGI_BUF`.
pub const DATA_BUF: usize = 4096;

/// The staged response header block. Sized by [`resp::HEAD_BUF`].
pub const HDR_BUF: usize = resp::HEAD_BUF;

/// Largest accepted POST body. The old server grew a `Vec` to whatever
/// `Content-Length` claimed, forever — an unbounded allocation on a path any
/// visitor could hit. CGI input still accumulates (the spawn hands the child
/// one contiguous buffer), but now with a ceiling.
pub const POST_BODY_MAX: usize = 64 * 1024;

/// A visitor who connects and says nothing — or stops mid-request-head — is
/// dropped after this long. The old server's child waited 10 s
/// (`REQUEST_LIMIT_MS`) for a slow request; a silent one then got a silent
/// close, and this is the same value and the same close.
pub const HEAD_IDLE_MS: u64 = 10_000;

/// A visitor who stops *reading* (socket send buffer full) is dropped after
/// this long without progress. There was no such limit before — a slow reader
/// of a big file parked a child forever — so this is the "reads very slowly"
/// limit the one-loop server needs to keep one visitor from squatting on a
/// slot for good.
pub const SEND_IDLE_MS: u64 = 60_000;

/// Hard wall-clock limit for any one connection, whatever its phase.
pub const WALL_MS: u64 = 600_000;

/// CGI: bail if the script produces nothing for this long. Kept from
/// `CGI_IDLE_TIMEOUT_MS`.
pub const CGI_IDLE_MS: u64 = 180_000;

/// CGI: hard wall-clock limit regardless of activity. Kept from
/// `CGI_WALL_TIMEOUT_MS`.
pub const CGI_WALL_MS: u64 = 600_000;

/// Max bytes of CGI output scanned while looking for the header/body boundary
/// before treating everything as body (the script printed no CGI headers).
/// Kept from `CGI_HEADER_SCAN`. Fits [`DATA_BUF`] by construction.
pub const CGI_HEADER_SCAN: usize = 4096;

/// Query-string storage per slot. 512 covers any query a 4 KiB head can
/// carry along with its own headers in practice; over that the request is
/// refused (400) rather than silently shortened.
pub const QUERY_BUF: usize = 512;

/// How a slot dies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expired {
    /// Nothing arrived within [`HEAD_IDLE_MS`] of the last byte (or of the
    /// connection itself).
    HeadIdle,
    /// The client stopped taking bytes within [`SEND_IDLE_MS`].
    SendIdle,
    /// The connection outlived [`WALL_MS`].
    Wall,
    /// The CGI script produced nothing within [`CGI_IDLE_MS`].
    CgiIdle,
    /// The CGI script outlived [`CGI_WALL_MS`].
    CgiWall,
}

/// What the server does with the slot after a timeout fires. Returned by
/// [`Conn::on_timeout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutAct {
    /// Close the slot, say nothing (the client never completed a request, or
    /// stalled mid-response — the old server closed these silently too).
    Drop,
    /// Answer `504 Gateway Timeout` first (the old server did this when a CGI
    /// script timed out before producing headers), then close.
    Drop504,
}

/// Result of feeding the socket-write closure into [`Conn::flush_out`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteResult {
    /// The closure wrote this many bytes.
    Wrote(usize),
    /// The socket would block; stop and resume on the next writable event.
    WouldBlock,
    /// The write failed for real (reset, broken pipe, …): the slot dies.
    Failed,
}

/// Outcome of a flush round.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flushed {
    /// Nothing left to write.
    Done,
    /// Progress, more pending — resume on the next writable event.
    Partial,
    /// The write failed; the slot is dead.
    Failed,
}

/// What a CGI read means for the slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CgiStep {
    /// More scan/stream data buffered; keep going.
    GotChunk,
    /// The header/body boundary was found at `usize` (offset past it) — the
    /// response head can be staged. The caller must first pull the
    /// `Content-Type` out of `data[..data_len]` (it is destroyed by the
    /// compaction that follows) and then call [`Conn::cgi_take_body`].
    HeaderReady(usize),
    /// The scan buffer filled with no boundary: none of it is headers, all of
    /// it is body. The response head can be staged (`cgi_take_body(0)`).
    TreatAllAsBody,
    /// The script closed its stdout (normally: it exited). Either the boundary
    /// is already handled or the caller stages one last response head over the
    /// whole buffer (the old code's drain-at-exit path); flush and finish.
    PipeClosed,
}

/// Which half of a connection the slot is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Accumulating the request head (and, for POST, the body).
    Read,
    /// Response head (and any body) staged, being flushed to the client.
    Send,
}

/// One visitor: its state, its buffers, its timers. All plain data — the
/// kernel objects behind `fd`/`file_fd`/`cgi_fd`/`cgi_pid` are owned by the
/// server loop; the numbers are here because the decisions need them.
pub struct Conn {
    pub phase: Phase,
    /// Client socket fd. A copy of the fd the server holds in its `TcpStream`
    /// slot; the server closes the real object.
    pub fd: i32,
    pub head: HeadBuf<{ REQ_BUF }>,
    /// Offset just past the request-head terminator, once fed returns
    /// [`Feed::Complete`].
    pub head_end: usize,
    pub method: Method,
    /// Built filesystem path for a static request (empty for CGI).
    pub fs_path: FixedBuf<{ PATH_BUF }>,
    /// `/cgi-bin/` request: run a script instead of opening `fs_path`.
    pub is_cgi: bool,
    /// Built script path for a CGI request (`/public` + script), split from
    /// the query. A script path that does not fit is refused with 403, the
    /// same rule as a too-long static path.
    pub cgi_path: FixedBuf<{ PATH_BUF }>,
    /// Query string, without the `?`, for the CGI's `QUERY_STRING`. A query
    /// that does not fit is refused with 400 rather than silently shortened —
    /// a truncated query would change what the script computes.
    pub query: FixedBuf<QUERY_BUF>,
    /// The raw request path as sent, for the one-line request log. Truncated
    /// freely: it is display text, never resolved.
    pub log_path: FixedBuf<160>,
    /// cgi-log temp file fd for this slot's child (-1 when none or when the
    /// `cgi-log` feature is off). Owned by the server; the number lives here
    /// so the slot's teardown closes what its spawn opened.
    pub tmp_fd: i32,
    pub content_length: usize,
    /// POST body bytes accounted for so far (the body itself accumulates in
    /// the server's per-slot `Vec`, because the child needs one contiguous
    /// buffer at spawn — the same allocation the old server made, now capped
    /// at [`POST_BODY_MAX`]).
    pub body_have: usize,

    /// Open file fd while streaming a static response (-1 otherwise).
    pub file_fd: i32,
    /// Bytes of the file still to send.
    pub file_remaining: usize,

    /// Staging buffer: file chunk, CGI scan, or pending CGI output.
    pub data: [u8; DATA_BUF],
    pub data_len: usize,
    pub data_sent: usize,
    /// How far into `data` the CGI boundary scan has looked.
    pub cgi_scanned: usize,

    /// Staged response head (200 or an error), flushed before `data`.
    pub hdr: [u8; HDR_BUF],
    pub hdr_len: usize,
    pub hdr_sent: usize,

    /// CGI child pid (0 = no child; always reaped by the server before the
    /// slot is reused).
    pub cgi_pid: u32,
    /// CGI child's stdout fd (-1 when none).
    pub cgi_fd: i32,
    /// Boundary found (or scan capped): `data` is body, not headers.
    pub cgi_scan_done: bool,
    /// The child's stdout is still open; set false on `PipeClosed`.
    pub cgi_pipe_open: bool,

    /// Any staged bytes have reached the socket (an answer went out), which
    /// decides 504-with-message vs silent close.
    pub responded: bool,
    /// A request head was fully parsed: count it in the phase statistics when
    /// the slot closes.
    pub served: bool,

    pub start_us: u64,
    /// Last progress of any kind on the *client* side (head bytes in, response
    /// bytes out).
    pub last_us: u64,
    /// Start of the CGI phase (spawn time).
    pub cgi_start_us: u64,
    /// Last CGI output seen.
    pub cgi_last_us: u64,
}

impl Conn {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            phase: Phase::Read,
            fd: -1,
            head: HeadBuf::new(),
            head_end: 0,
            method: Method::Get,
            fs_path: FixedBuf::new(),
            is_cgi: false,
            cgi_path: FixedBuf::new(),
            query: FixedBuf::new(),
            log_path: FixedBuf::new(),
            tmp_fd: -1,
            content_length: 0,
            body_have: 0,
            file_fd: -1,
            file_remaining: 0,
            data: [0; DATA_BUF],
            data_len: 0,
            data_sent: 0,
            cgi_scanned: 0,
            hdr: [0; HDR_BUF],
            hdr_len: 0,
            hdr_sent: 0,
            cgi_pid: 0,
            cgi_fd: -1,
            cgi_scan_done: false,
            cgi_pipe_open: false,
            responded: false,
            served: false,
            start_us: 0,
            last_us: 0,
            cgi_start_us: 0,
            cgi_last_us: 0,
        }
    }

    /// Wipe the slot for its next visitor. Syscall-owned pieces (fds, child)
    /// must already be closed/reaped by the server; this only resets state.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// A new visitor took the slot.
    pub fn open(&mut self, fd: i32, now_us: u64) {
        self.reset();
        self.fd = fd;
        self.start_us = now_us;
        self.last_us = now_us;
    }

    /// Progress on the client side refreshes the idle timer.
    pub fn note_progress(&mut self, now_us: u64) {
        self.last_us = now_us;
    }

    // -- read side -----------------------------------------------------------

    /// The server should ask `poll` for readability only while a head (or a
    /// POST body) is still arriving.
    #[must_use]
    pub fn want_read(&self) -> bool {
        self.phase == Phase::Read
    }

    /// Where the next client read should land.
    #[must_use]
    pub fn head_spare(&mut self) -> &mut [u8] {
        self.head.spare()
    }

    /// Account for `n` bytes read into [`head_spare`](Conn::head_spare).
    #[must_use]
    pub fn fed_head(&mut self, n: usize) -> Feed {
        self.head.fed(n)
    }

    /// Parse the completed head (valid after [`Feed::Complete`], which is
    /// `self.head_end` on success) and fill in the slot's request fields.
    ///
    /// Errors carry the HTTP status to answer with ([`ParseError::status`];
    /// two extra refusals live here rather than in `parse` because they are
    /// about *this server's* limits, not the request's shape: POST outside
    /// `/cgi-bin/` (405, as the old server answered) and a POST body over
    /// [`POST_BODY_MAX`] (413 — new; the old server grew an unbounded `Vec`).
    ///
    /// # Errors
    /// The status code of the error response to send.
    pub fn parse_request(&mut self) -> Result<(), u16> {
        let head_end = self.head_end;
        let req = parse::parse(self.head.head()).map_err(|e| e.status())?;

        self.method = req.method;
        self.is_cgi = req.raw_path.starts_with("/cgi-bin/");
        self.content_length = req.content_length;
        self.body_have = self.head.len().saturating_sub(head_end);
        // Display copy of the raw path for the request log; truncation is
        // harmless here (it is never resolved), unlike the paths below.
        let _ = self.log_path.write_str(req.raw_path);

        if self.method == Method::Post {
            if !self.is_cgi {
                return Err(405);
            }
            if self.content_length > POST_BODY_MAX {
                return Err(413);
            }
        } else {
            // GET/HEAD carry no body; a Content-Length on them is ignored,
            // exactly as the old server ignored it (it never read a body for
            // anything but POST-to-CGI).
            self.content_length = 0;
        }

        if !self.is_cgi {
            self.fs_path = parse::build_fs_path(req.path).map_err(|e| e.status())?;
        } else {
            // The script path the child will run: /public + path, query
            // stripped. Too long is a 403, the same rule as a too-long
            // static path — never a silent truncation.
            self.cgi_path = FixedBuf::new();
            let _ = self.cgi_path.write_str("/public");
            let _ = self.cgi_path.write_str(req.path);
            if self.cgi_path.truncated() {
                return Err(403);
            }
            // A truncated query would change what the script computes, so it
            // is refused rather than shortened.
            self.query = FixedBuf::new();
            if let Some(q) = req.query {
                let _ = self.query.write_str(q);
                if self.query.truncated() {
                    return Err(400);
                }
            }
        }

        self.served = true;
        Ok(())
    }

    /// Whether the POST body is entirely in hand (the buffer remainder plus
    /// whatever the server accumulated in its `Vec`).
    #[must_use]
    pub fn body_complete(&self) -> bool {
        self.body_have >= self.content_length
    }

    /// A parsed CGI POST that is still missing body bytes: the server must
    /// keep reading and must not spawn yet — spawning now would hand the
    /// child a truncated stdin.
    #[must_use]
    pub fn needs_body(&self) -> bool {
        self.method == Method::Post && self.is_cgi && !self.body_complete()
    }

    /// Account for body bytes the server appended to its own buffer.
    pub fn body_note(&mut self, n: usize) {
        self.body_have += n;
    }

    // -- write side ----------------------------------------------------------

    /// Bytes staged but not yet on the wire (response head and/or data).
    #[must_use]
    pub fn out_pending(&self) -> usize {
        (self.hdr_len - self.hdr_sent) + (self.data_len - self.data_sent)
    }

    /// There are bytes to send now, or a file to take them from. This is what
    /// `POLLOUT` is asked for: asking while a script has nothing to say yet
    /// would be answered at once, every time, and the loop would spin.
    #[must_use]
    pub fn has_output(&self) -> bool {
        self.phase == Phase::Send && (self.out_pending() > 0 || (self.file_fd >= 0 && self.file_remaining > 0))
    }

    /// Whether the response is unfinished: something to send, or a script
    /// that may still say something.
    #[must_use]
    pub fn want_write(&self) -> bool {
        self.has_output() || (self.phase == Phase::Send && self.is_cgi && self.cgi_pipe_open)
    }

    /// Stage the response header block (the bytes from `resp::head_200`,
    /// `resp::head_200_streaming` or `resp::error_response`). `false` means it
    /// did not fit, which is a server bug — the buffers are sized to match.
    pub fn stage(&mut self, bytes: &[u8]) -> bool {
        if bytes.len() > HDR_BUF - self.hdr_len {
            return false;
        }
        self.hdr[self.hdr_len..self.hdr_len + bytes.len()].copy_from_slice(bytes);
        self.hdr_len += bytes.len();
        true
    }

    /// Stage an error response and move to Send. Any previous staged bytes are
    /// dropped: an error replaces whatever half-response was in flight.
    pub fn fail(&mut self, code: u16) {
        self.hdr_len = 0;
        self.hdr_sent = 0;
        let _ = self.stage(resp::error_response(code));
        self.phase = Phase::Send;
    }

    /// Move to Send (response head staged, flushing has begun).
    pub fn begin_send(&mut self) {
        self.phase = Phase::Send;
    }

    /// Flush staged bytes through `write` until it would block or they run
    /// out. The head block goes first, then the data buffer. Partial writes
    /// are fine: the slot keeps its place and resumes on the next POLLOUT.
    pub fn flush_out(&mut self, mut write: impl FnMut(&[u8]) -> WriteResult) -> Flushed {
        while self.hdr_sent < self.hdr_len {
            match write(&self.hdr[self.hdr_sent..self.hdr_len]) {
                WriteResult::Wrote(0) => return Flushed::Failed,
                WriteResult::Wrote(n) => {
                    self.hdr_sent += n;
                    self.responded = true;
                }
                WriteResult::WouldBlock => break,
                WriteResult::Failed => return Flushed::Failed,
            }
        }
        if self.hdr_sent >= self.hdr_len {
            self.hdr_len = 0;
            self.hdr_sent = 0;
        }
        while self.data_sent < self.data_len {
            match write(&self.data[self.data_sent..self.data_len]) {
                WriteResult::Wrote(0) => return Flushed::Failed,
                WriteResult::Wrote(n) => {
                    self.data_sent += n;
                    self.responded = true;
                }
                WriteResult::WouldBlock => break,
                WriteResult::Failed => return Flushed::Failed,
            }
        }
        if self.data_sent >= self.data_len {
            self.data_len = 0;
            self.data_sent = 0;
        }
        if self.out_pending() == 0 {
            Flushed::Done
        } else {
            Flushed::Partial
        }
    }

    /// Nothing staged anywhere: a static response is fully sent, a CGI pipe
    /// fully drained. The caller may close.
    #[must_use]
    pub fn all_flushed(&self) -> bool {
        self.out_pending() == 0
    }

    // -- static file streaming ----------------------------------------------

    /// Where the next file chunk read should land (the whole staging buffer:
    /// it is empty whenever this is called).
    #[must_use]
    pub fn file_spare(&mut self) -> &mut [u8] {
        &mut self.data
    }

    /// Account for `n` bytes read into [`file_spare`](Conn::file_spare) and
    /// cap the send at what the response promised (`Content-Length`): a file
    /// that grew between `fstat` and the last chunk is not an excuse to
    /// over-send, and one that shrank ends the stream early, as before.
    pub fn fed_file(&mut self, n: usize) {
        let take = n.min(self.file_remaining);
        self.data_len = take;
        self.data_sent = 0;
        self.file_remaining -= take;
    }

    // -- CGI -----------------------------------------------------------------

    /// Where the next CGI stdout read should land.
    #[must_use]
    pub fn cgi_spare(&mut self) -> &mut [u8] {
        &mut self.data[self.data_len..]
    }

    /// Account for `n` bytes read into [`cgi_spare`](Conn::cgi_spare) and run
    /// the boundary scan while headers are still possible. Note the timer
    /// refresh (`cgi_last_us`) happens in [`Conn::note_cgi_progress`], which
    /// the server calls alongside this.
    ///
    /// # Panics
    /// Never; `n` beyond the spare length is clamped.
    #[must_use]
    pub fn fed_cgi(&mut self, n: usize) -> CgiStep {
        self.data_len = (self.data_len + n).min(DATA_BUF);
        if !self.cgi_scan_done {
            // Scan the unexamined tail, backed up 3 bytes so a terminator can
            // straddle two reads. CRLF CRLF wins over a later LF LF, matching
            // the old find-based precedence.
            let from = self.cgi_scanned.saturating_sub(3);
            if let Some(off) = cgi::cgi_boundary(&self.data[from..self.data_len]) {
                let body_off = from + off;
                self.cgi_scanned = self.data_len;
                return CgiStep::HeaderReady(body_off);
            }
            self.cgi_scanned = self.data_len;
            if self.data_len >= CGI_HEADER_SCAN {
                return CgiStep::TreatAllAsBody;
            }
        }
        CgiStep::GotChunk
    }

    /// Copy the caller's `Content-Type` (pulled out of `data` before this) and
    /// hand back the staged streaming response head.
    ///
    /// `body_off` is where the body starts in the scan buffer ([`CgiStep::
    /// HeaderReady`]'s offset, or 0 for [`CgiStep::TreatAllAsBody`]/the
    /// pipe-closed drain). The body bytes are compacted to the front of
    /// `data`, ready to flush after the head.
    pub fn cgi_take_body(&mut self, head: &[u8], body_off: usize) {
        self.cgi_scan_done = true;
        self.cgi_scanned = 0;
        let keep = self.data_len - body_off.min(self.data_len);
        self.data.copy_within(body_off.min(self.data_len)..self.data_len, 0);
        self.data_len = keep;
        self.data_sent = 0;
        let _ = self.stage(head);
        self.begin_send();
    }

    /// The CGI script closed stdout (or was killed): the pipe is done.
    pub fn cgi_pipe_closed(&mut self) {
        self.cgi_pipe_open = false;
    }

    /// CGI progress (pipe bytes or spawn) refreshes the CGI idle timer.
    pub fn note_cgi_progress(&mut self, now_us: u64) {
        self.cgi_last_us = now_us;
    }

    /// The CGI phase begins: timers move to the spawn instant.
    pub fn cgi_begin(&mut self, pid: u32, fd: i32, now_us: u64) {
        self.cgi_pid = pid;
        self.cgi_fd = fd;
        self.cgi_start_us = now_us;
        self.cgi_last_us = now_us;
        self.cgi_pipe_open = true;
        self.begin_send();
    }

    // -- timeouts ------------------------------------------------------------

    /// The soonest instant any of this slot's limits can fire (drives the
    /// poll timeout). `u64::MAX` when nothing applies — never in practice:
    /// every phase has at least an idle limit.
    #[must_use]
    pub fn next_deadline_us(&self) -> u64 {
        let mut d = self.start_us.saturating_add(WALL_MS * 1000);
        match self.phase {
            Phase::Read => {
                d = d.min(self.last_us.saturating_add(HEAD_IDLE_MS * 1000));
            }
            Phase::Send => {
                // A healthy CGI keeps its own (longer) idle clock; the client
                // idle limit only applies while its staged bytes are going
                // nowhere. A static send always has the client idle limit.
                if !self.cgi_active() || self.staged_stuck() {
                    d = d.min(self.last_us.saturating_add(SEND_IDLE_MS * 1000));
                }
                if self.cgi_active() {
                    d = d.min(self.cgi_last_us.saturating_add(CGI_IDLE_MS * 1000));
                    d = d.min(self.cgi_start_us.saturating_add(CGI_WALL_MS * 1000));
                }
            }
        }
        d
    }

    /// Which limit fired, if any, at `now_us`. The client-side limits are
    /// checked first, then the wall clock, then the CGI-specific ones.
    #[must_use]
    pub fn expired(&self, now_us: u64) -> Option<Expired> {
        if self.phase == Phase::Read {
            // A visitor who connected and said nothing, or stopped sending
            // mid-request.
            if now_us.saturating_sub(self.last_us) >= HEAD_IDLE_MS * 1000 {
                return Some(Expired::HeadIdle);
            }
        }
        if self.phase == Phase::Send {
            // Static: no bytes accepted for SEND_IDLE_MS. CGI: only while
            // staged bytes sit undelivered — between a thinking script's
            // chunks the CGI idle clock governs, not the client's.
            let stuck = !self.cgi_active() || self.staged_stuck();
            if stuck && now_us.saturating_sub(self.last_us) >= SEND_IDLE_MS * 1000 {
                return Some(Expired::SendIdle);
            }
        }
        if now_us.saturating_sub(self.start_us) >= WALL_MS * 1000 {
            return Some(Expired::Wall);
        }
        if self.phase == Phase::Send && self.cgi_active() {
            if now_us.saturating_sub(self.cgi_last_us) >= CGI_IDLE_MS * 1000 {
                return Some(Expired::CgiIdle);
            }
            if now_us.saturating_sub(self.cgi_start_us) >= CGI_WALL_MS * 1000 {
                return Some(Expired::CgiWall);
            }
        }
        None
    }

    /// The CGI script's stdout is still open.
    #[must_use]
    fn cgi_active(&self) -> bool {
        self.is_cgi && self.cgi_pipe_open
    }

    /// Staged data has left the buffer untouched: the client is not taking
    /// bytes.
    #[must_use]
    fn staged_stuck(&self) -> bool {
        self.data_len > self.data_sent
    }

    /// What the server should do about a fired limit. A CGI script that
    /// timed out before its headers reached the client gets the old `504`
    /// answer (including when the limit that fired is the generic wall,
    /// which for CGI is the same instant as `CgiWall`); everything else
    /// closes silently, as the old server did.
    #[must_use]
    pub fn on_timeout(&self, e: Expired) -> TimeoutAct {
        let cgi_timed_out = match e {
            Expired::CgiIdle | Expired::CgiWall => true,
            Expired::Wall => self.is_cgi && self.cgi_pid != 0,
            _ => false,
        };
        if cgi_timed_out && !self.responded {
            TimeoutAct::Drop504
        } else {
            TimeoutAct::Drop
        }
    }
}

impl Default for Conn {
    fn default() -> Self {
        Self::new()
    }
}
