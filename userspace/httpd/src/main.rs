//! Userspace HTTP Server
//!
//! An HTTP/1.0 server that serves static files from /public and runs CGI
//! scripts from /public/cgi-bin/, in **one loop over many connections, on one
//! thread**.
//!
//! The old shape was one connection at a time with a fork whenever a visitor
//! was slow (`Kids.hand_off`): a CGI script, a big file, or merely a slow
//! client each cost a fork, 32 children was the ceiling, and one slow visitor
//! still stalled the loop between forks. This file is the replacement: a
//! single-threaded event loop (`poll` from libakuma — see below) over a fixed
//! table of 64 connection slots (`httpd::table`), each slot a small state
//! machine (`httpd::conn`) with its own buffers and timers. Nothing is
//! allocated per visitor; large files are streamed in 4 KiB pieces, never
//! read whole; CGI children are one per slot, polled like any other fd, and
//! killed then reaped on every teardown path, with a reaping sweep at the top
//! of every loop round.
//!
//! Why `poll` and not epoll: the kernel serves epoll too, but libakuma has no
//! epoll wrapper — reaching it would mean adding one, and `poll` at this
//! table size is one syscall per round over ~1 KB of `pollfd`s. When a
//! wrapper exists in libakuma, revisiting is cheap; until then `poll` is the
//! honest choice.
//!
//! Timeouts (all decided in `httpd::conn`, host-tested): 10 s for a visitor
//! who connects and says nothing or stalls mid-request-head (the old child's
//! `REQUEST_LIMIT_MS`), 60 s for a visitor who stops *reading* (new: the old
//! child would wait forever for a stalled reader), 10 min wall clock for any
//! one connection, and the old CGI pair kept as it was — 3 min idle, 10 min
//! wall. When all 64 slots are busy the next visitor is answered **503** and
//! closed, rather than left hanging in the listen backlog.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::vec::Vec;

mod stats;
use stats::{Phase, Stats};

use core::fmt::Write as _;

use httpd::cgi::cgi_content_type;
use httpd::conn::{
    Conn, CgiStep, Flushed, Phase as SlotPhase, TimeoutAct, WriteResult, DATA_BUF,
};
use httpd::head::Feed;
use httpd::parse::{content_type, Method};
use httpd::resp::{self, DateCache};
use httpd::table::{Table, MAX_CONNS};

use libakuma::net::{ErrorKind, TcpListener, TcpStream};
use libakuma::{close, fstat, kill_signal, open, open_flags, poll, print};
use libakuma::{lseek, read_fd, seek_mode, set_nonblocking, spawn_with_env, wait_any};
use libakuma::{waitpid_status, PollFd, POLLIN, POLLOUT, SIGKILL};

const DEFAULT_HTTP_PORT: u16 = 8080;

/// `poll(2)` bits libakuma does not name. They only ever appear in `revents`,
/// never requested, so naming them next to the loop that reads them is as far
/// as they need to reach.
const POLLERR: i16 = 0x008;
const POLLHUP: i16 = 0x010;
const POLLNVAL: i16 = 0x020;

/// Read size for POST body bytes that arrive after the head (the head buffer
/// may already hold some of the body — that piece moves across without a
/// read).
const BODY_SCRATCH: usize = 1024;

/// Pieces of a file one visitor may be sent before the others have their turn.
const PUMP_CHUNKS: usize = 16;

/// Poll wait with no visitors: just the listener, checked a few times a
/// second. With visitors, the wait is the nearest per-slot deadline, capped.
const IDLE_POLL_MS: i32 = 250;
const MAX_POLL_MS: i32 = 500;

/// What a client read means for the loop.
enum ClientRead {
    /// This many bytes.
    Bytes(usize),
    /// The visitor closed its side: the request will never complete.
    Eof,
    /// Nothing readable right now (spurious wakeup): ignore.
    Stalled,
    /// The socket failed: the slot dies.
    Failed,
}

/// The server's own per-slot pieces, alongside the table: the socket object
/// (the slot stores the fd *number*), the POST body (the child needs one
/// contiguous buffer at spawn — the same allocation the old server made per
/// CGI POST, now capped at [`httpd::conn::POST_BODY_MAX`]).
struct Server {
    tbl: Table,
    streams: [Option<TcpStream>; MAX_CONNS],
    bodies: [Option<Vec<u8>>; MAX_CONNS],
}

#[no_mangle]
pub extern "C" fn main() {
    // Listen port resolution: `HTTP_PORT` env var, then the first CLI arg, then
    // the default. This lets a second instance run on a non-default port (e.g.
    // for testing a freshly-built binary alongside the autostarted server).
    let port = libakuma::env("HTTP_PORT")
        .or_else(|| libakuma::arg(1))
        .and_then(|s| s.trim().parse::<u16>().ok())
        .unwrap_or(DEFAULT_HTTP_PORT);

    print(&format!("httpd: Starting HTTP server on port {}\n", port));

    let addr = format!("0.0.0.0:{}", port);
    let listener = match TcpListener::bind(&addr) {
        Ok(l) => l,
        Err(e) => {
            print("httpd: Failed to bind: ");
            print(&format!("{:?}\n", e));
            return;
        }
    };
    // One loop, no forks: accept must never park the loop in the kernel.
    if listener.set_nonblocking(true).is_err() {
        print("httpd: Failed to set the listener non-blocking\n");
        return;
    }

    print("httpd: Listening for connections...\n");

    // Phase timing for the request path (`HTTPD_STATS=1`). See stats.rs. With
    // many connections in flight the phases interleave, so the report is the
    // aggregate split of the server's time, not a per-request profile.
    let mut st = Stats::new();
    // One cache for the process: the `Date` header only changes once a second.
    let mut dates = DateCache::new();
    let mut srv = Server {
        tbl: Table::new(),
        streams: [const { None }; MAX_CONNS],
        bodies: [const { None }; MAX_CONNS],
    };
    let mut scratch = [0u8; BODY_SCRATCH];
    // One pollfd array, rebuilt each round; only `fds[..nf]` is submitted.
    let mut fds: [PollFd; 1 + 2 * MAX_CONNS] =
        [PollFd { fd: -1, events: 0, revents: 0 }; 1 + 2 * MAX_CONNS];

    loop {
        st.begin();

        // Reap every exited child now, so no CGI child sits as a zombie
        // longer than one loop round, however it died. Zeroing the slot's
        // pid here is what keeps a later teardown from SIGKILLing a *recycled*
        // pid: once the child is reaped, the slot no longer owns it.
        while let Some(child) = wait_any() {
            for slot in srv.tbl.slots.iter_mut() {
                if slot.cgi_pid == child.pid {
                    slot.cgi_pid = 0;
                }
            }
        }

        // ---- 1. Accept ----------------------------------------------------
        loop {
            match listener.try_accept() {
                Ok((stream, _addr)) => {
                    if set_nonblocking(stream.as_raw_fd(), true) < 0 {
                        continue; // stream drops here; the visitor sees a close
                    }
                    let now = libakuma::uptime();
                    let fd = stream.as_raw_fd();
                    match srv.tbl.take(fd, now) {
                        Some(i) => srv.streams[i] = Some(stream),
                        None => {
                            // Table full: an answer now beats the visitor
                            // hanging in the backlog until someone else
                            // leaves.
                            let _ = stream.write(resp::error_response(503));
                            if st.verbose() {
                                print("httpd: table full, answered 503\n");
                            }
                        }
                    }
                    st.mark(Phase::Accept);
                }
                Err(e) => {
                    if e.kind != ErrorKind::WouldBlock {
                        print("httpd: Accept error: ");
                        print(&format!("{:?}\n", e));
                        // Out of descriptors, for one: the listener stays readable, so without a pause this spins.
                        libakuma::sleep_ms(50);
                    }
                    break;
                }
            }
        }

        // ---- 2. Poll ------------------------------------------------------
        let mut nf = 1usize;
        fds[0] = PollFd { fd: listener.as_raw_fd(), events: POLLIN, revents: 0 };
        for slot in srv.tbl.slots.iter() {
            if slot.fd < 0 {
                continue;
            }
            let mut events = 0i16;
            if slot.want_read() {
                events |= POLLIN;
            }
            if slot.has_output() {
                events |= POLLOUT;
            }
            // Also with no event wanted: a hangup is reported all the same, and
            // it is how a visitor who leaves a thinking script is noticed.
            fds[nf] = PollFd { fd: slot.fd, events, revents: 0 };
            nf += 1;
            // The CGI pipe is polled only when there is room to receive:
            // reading into an empty spare would look like EOF.
            if slot.is_cgi && slot.cgi_pipe_open && slot.data_len < DATA_BUF {
                fds[nf] = PollFd { fd: slot.cgi_fd, events: POLLIN, revents: 0 };
                nf += 1;
            }
        }

        // Wait until the nearest per-slot deadline, so timeouts fire on time
        // without a busy loop.
        let now = libakuma::uptime();
        let mut timeout_ms = if srv.tbl.count() == 0 { IDLE_POLL_MS } else { MAX_POLL_MS };
        for slot in srv.tbl.slots.iter() {
            if slot.fd < 0 {
                continue;
            }
            let delta_us = slot.next_deadline_us().saturating_sub(now);
            let ms = i32::try_from(delta_us / 1000 + 1).unwrap_or(MAX_POLL_MS);
            if ms < timeout_ms {
                timeout_ms = ms.clamp(1, MAX_POLL_MS);
            }
        }

        let ready = poll(&mut fds[..nf], timeout_ms);
        // The wait itself is the gap between requests — charge it to `accept`,
        // the same story the old server's parked accept told.
        st.mark(Phase::Accept);
        if ready < 0 {
            // EINTR or a poll failure: loop around and retry; the timeout
            // still applies on the next call, so this cannot spin hot.
            continue;
        }

        // Copy revents out before touching the table, then dispatch in slot
        // order — the same order the pollfds were built in.
        let mut client_ev = [0i16; MAX_CONNS];
        let mut cgi_ev = [0i16; MAX_CONNS];
        {
            let mut idx = 1usize;
            for i in 0..MAX_CONNS {
                let slot = &srv.tbl.slots[i];
                if slot.fd < 0 {
                    continue;
                }
                client_ev[i] = fds[idx].revents;
                idx += 1;
                if slot.is_cgi && slot.cgi_pipe_open && slot.data_len < DATA_BUF {
                    cgi_ev[i] = fds[idx].revents;
                    idx += 1;
                }
            }
        }

        // ---- 3. Dispatch --------------------------------------------------
        for i in 0..MAX_CONNS {
            if srv.tbl.slots[i].fd < 0 {
                continue;
            }

            // The visitor went away (reset/hangup/bad fd): tear down whatever
            // was in flight, child included, before doing any more work for
            // someone who is not there.
            if client_ev[i] & (POLLERR | POLLHUP | POLLNVAL) != 0 {
                if st.verbose() {
                    print("httpd: visitor left mid-connection\n");
                }
                close_slot(&mut srv, i, &mut st);
                continue;
            }

            // Writable: flush staged bytes; a static file keeps its chunks
            // moving through the staging buffer while the socket accepts.
            if client_ev[i] & POLLOUT != 0 {
                let flushed = pump(&mut srv, i, &mut st);
                match flushed {
                    Flushed::Failed => close_slot(&mut srv, i, &mut st),
                    _ => maybe_finish(&mut srv, i, &mut st),
                }
                if srv.tbl.slots[i].fd < 0 {
                    continue;
                }
            }

            // Client readable: head bytes, or the rest of a POST body.
            if client_ev[i] & POLLIN != 0 && srv.tbl.slots[i].want_read() {
                let now = libakuma::uptime();
                let head_done = srv.tbl.slots[i].head_end != 0;
                if !head_done {
                    read_head(&mut srv, i, &mut st, &mut dates, now);
                } else {
                    read_post_body(&mut srv, i, &mut st, &mut dates, &mut scratch, now);
                }
                if srv.tbl.slots[i].fd < 0 {
                    continue;
                }
            }

            // CGI stdout readable: scan for the header boundary, then stream.
            if cgi_ev[i] & (POLLIN | POLLHUP | POLLERR) != 0 {
                read_cgi_output(&mut srv, i, &mut st, &mut dates);
                if srv.tbl.slots[i].fd < 0 {
                    continue;
                }
            }
        }

        // ---- 4. Timeouts --------------------------------------------------
        let now = libakuma::uptime();
        let mut i = 0;
        while i < MAX_CONNS {
            if srv.tbl.slots[i].fd < 0 {
                i += 1;
                continue;
            }
            if let Some(e) = srv.tbl.slots[i].expired(now) {
                let act = srv.tbl.slots[i].on_timeout(e);
                if st.verbose() {
                    print(&format!("httpd: dropped a visitor: {e:?}\n"));
                }
                match act {
                    TimeoutAct::Drop => close_slot(&mut srv, i, &mut st),
                    TimeoutAct::Drop504 => {
                        // Answer 504 first (the old server did this when a CGI
                        // script timed out before producing headers): kill the
                        // child, close its pipe, stage the error, flush what
                        // the socket will take right now, and let POLLOUT
                        // finish the rest if the socket is slow.
                        {
                            let slot = &mut srv.tbl.slots[i];
                            if slot.cgi_pid != 0 {
                                let _ = kill_signal(slot.cgi_pid, SIGKILL);
                                // Non-blocking; if the child has not died this
                                // instant, the top-of-loop sweep reaps it.
                                let _ = waitpid_status(slot.cgi_pid);
                                slot.cgi_pid = 0;
                            }
                            if slot.cgi_fd >= 0 {
                                close(slot.cgi_fd);
                                slot.cgi_fd = -1;
                            }
                            slot.cgi_pipe_closed();
                            slot.fail(504);
                            let _ = flush_slot(slot, srv.streams[i].as_ref(), &mut st);
                        }
                        if srv.tbl.slots[i].all_flushed() {
                            close_slot(&mut srv, i, &mut st);
                        }
                    }
                }
            }
            i += 1;
        }
    }
}

// ============================================================================
// Per-event handlers
// ============================================================================

/// Read request-head bytes for slot `i` and advance the slot's state machine.
fn read_head(srv: &mut Server, i: usize, st: &mut Stats, dates: &mut DateCache, now: u64) {
    // The head buffer hands out its own spare, so no scratch is needed here.
    #[derive(PartialEq)]
    enum HeadStep {
        NeedMore,
        Refused,
        Parsed,
        Waiting,
    }
    let step = {
        let slot = &mut srv.tbl.slots[i];
        match read_client(srv.streams[i].as_ref(), slot.head_spare()) {
            ClientRead::Bytes(n) => {
                st.mark(Phase::Read);
                slot.note_progress(now);
                match slot.fed_head(n) {
                    Feed::NeedMore => HeadStep::NeedMore,
                    Feed::TooLong => {
                        // Head buffer filled with no terminator: refuse,
                        // never truncate.
                        slot.fail(400);
                        HeadStep::Refused
                    }
                    Feed::Complete(head_end) => {
                        slot.head_end = head_end;
                        match slot.parse_request() {
                            Err(code) => {
                                slot.fail(code);
                                HeadStep::Refused
                            }
                            Ok(()) => {
                                if slot.method == Method::Post && slot.is_cgi {
                                    // Move the body piece that rode in with
                                    // the head into the server's body buffer.
                                    let rem = slot.head.remainder(head_end);
                                    let body = srv.bodies[i].get_or_insert_with(Vec::new);
                                    body.extend_from_slice(rem);
                                }
                                // A CGI POST whose body has not all arrived
                                // yet waits for read_post_body to finish
                                // collecting it; spawning now would hand the
                                // child a truncated stdin.
                                let body_pending = slot.needs_body();
                                if body_pending {
                                    HeadStep::Waiting
                                } else {
                                    log_request(slot, dates, st);
                                    dispatch_request(
                                        slot,
                                        srv.bodies[i].as_deref(),
                                        dates,
                                        now,
                                        st,
                                    );
                                    HeadStep::Parsed
                                }
                            }
                        }
                    }
                }
            }
            ClientRead::Eof => {
                // The visitor left before finishing the request.
                if st.verbose() {
                    print("httpd: visitor left mid-request\n");
                }
                close_slot(srv, i, st);
                return;
            }
            ClientRead::Stalled => return,
            ClientRead::Failed => {
                close_slot(srv, i, st);
                return;
            }
        }
    };

    // Anything that produced a response (an error, a staged file head, a
    // spawned CGI) gets one flush attempt right away and a finish check.
    if step == HeadStep::Refused || step == HeadStep::Parsed {
        let _ = pump(srv, i, st);
        maybe_finish(srv, i, st);
    }
}
/// Read POST body bytes that arrive after the head, until the announced
/// `Content-Length` is in hand, then dispatch (spawn the CGI child).
fn read_post_body(
    srv: &mut Server,
    i: usize,
    st: &mut Stats,
    dates: &mut DateCache,
    scratch: &mut [u8; BODY_SCRATCH],
    now: u64,
) {
    #[derive(PartialEq)]
    enum BodyStep {
        Waiting,
        Spawned,
    }
    let step = {
        let slot = &mut srv.tbl.slots[i];
        let want = slot.content_length - slot.body_have;
        let cap = want.min(scratch.len());
        match read_client(srv.streams[i].as_ref(), &mut scratch[..cap]) {
            ClientRead::Bytes(n) => {
                st.mark(Phase::Read);
                slot.note_progress(now);
                slot.body_note(n);
                if let Some(body) = srv.bodies[i].as_mut() {
                    body.extend_from_slice(&scratch[..n]);
                }
                if slot.body_complete() {
                    log_request(slot, dates, st);
                    dispatch_request(slot, srv.bodies[i].as_deref(), dates, now, st);
                    BodyStep::Spawned
                } else {
                    BodyStep::Waiting
                }
            }
            ClientRead::Eof => {
                if st.verbose() {
                    print("httpd: visitor left mid-request\n");
                }
                close_slot(srv, i, st);
                return;
            }
            ClientRead::Stalled => return,
            ClientRead::Failed => {
                close_slot(srv, i, st);
                return;
            }
        }
    };
    if step == BodyStep::Spawned {
        let _ = pump(srv, i, st);
        maybe_finish(srv, i, st);
    }
}

/// Read CGI stdout: scan for the header/body boundary while headers are still
/// possible, then buffer output for the (possibly slow) client. The script's
/// output joins the same loop as every socket.
fn read_cgi_output(srv: &mut Server, i: usize, st: &mut Stats, dates: &mut DateCache) {
    st.mark(Phase::Other);
    let now = libakuma::uptime();
    let slot = &mut srv.tbl.slots[i];
    slot.note_cgi_progress(now);
    let start = slot.data_len;
    let fd = slot.cgi_fd;
    let n = {
        let spare = slot.cgi_spare();
        read_fd(fd, spare)
    };
    st.mark(Phase::Read);
    if n > 0 {
        let n = n as usize;
        {
            // Debug aid kept from the old server: raw output to a temp file.
            let end = start + n;
            let chunk = &slot.data[start..end.min(DATA_BUF)];
            cgi_tmp_write(slot.tmp_fd, chunk);
        }
        match slot.fed_cgi(n) {
            CgiStep::GotChunk => {}
            CgiStep::HeaderReady(body_off) => {
                stage_cgi_head(slot, dates, body_off);
                let _ = flush_slot(slot, srv.streams[i].as_ref(), st);
            }
            CgiStep::TreatAllAsBody => {
                stage_cgi_head(slot, dates, 0);
                let _ = flush_slot(slot, srv.streams[i].as_ref(), st);
            }
            CgiStep::PipeClosed => {} // only produced by the n <= 0 arm below
        }
    } else {
        // 0: the script closed stdout (normally, by exiting); negative: a
        // pipe error, same practical answer. Whatever is buffered is the
        // response; if no header boundary ever came, the old server treated
        // the whole buffer as body, and so does this one.
        slot.cgi_pipe_closed();
        if !slot.cgi_scan_done {
            stage_cgi_head(slot, dates, 0);
        }
    }
    maybe_finish(srv, i, st);
}

// ============================================================================
// Request dispatch: static files and CGI
// ============================================================================

/// Send a parsed request on its way: open the file, or spawn the CGI child.
fn dispatch_request(
    slot: &mut Conn,
    body: Option<&[u8]>,
    dates: &mut DateCache,
    now: u64,
    st: &mut Stats,
) {
    if slot.is_cgi {
        start_cgi(slot, body, dates, now, st);
    } else {
        serve_static(slot, dates);
    }
}

/// Open `fs_path`, stage a 200 with its size, and let [`pump`] stream the
/// content in pieces. A file larger than the staging buffer is **never** read
/// whole: `Content-Length` comes from `fstat`, so the framing is right no
/// matter how many chunks it takes. HEAD stages the same headers and stops.
fn serve_static(slot: &mut Conn, dates: &mut DateCache) {
    let path = match core::str::from_utf8(slot.fs_path.as_bytes()) {
        Ok(p) => p,
        Err(_) => {
            slot.fail(400);
            return;
        }
    };
    let fd = open(path, open_flags::O_RDONLY);
    if fd < 0 {
        slot.fail(404);
        return;
    }
    let size = match fstat(fd) {
        Ok(s) => s.st_size as usize,
        Err(_) => {
            close(fd);
            slot.fail(404);
            return;
        }
    };
    let _ = lseek(fd, 0, seek_mode::SEEK_SET);

    let date = dates.get(libakuma::time());
    let head = resp::head_200(date, content_type(path), size);
    if !slot.stage(head.as_bytes()) {
        // The header block is sized for the longest possible one; this is a
        // bug guard, not an expected path.
        close(fd);
        slot.fail(500);
        return;
    }
    if slot.method == Method::Head {
        close(fd);
    } else {
        slot.file_fd = fd;
        slot.file_remaining = size;
    }
    slot.begin_send();
}

/// Spawn the CGI child for a parsed `/cgi-bin/` request, wiring its stdout fd
/// and pid into the slot so its output joins the loop.
fn start_cgi(slot: &mut Conn, body: Option<&[u8]>, dates: &mut DateCache, now: u64, st: &mut Stats) {
    let script = match core::str::from_utf8(slot.cgi_path.as_bytes()) {
        Ok(s) => s,
        Err(_) => {
            slot.fail(500);
            return;
        }
    };

    // Existence probe first, exactly as the old server did: a missing script
    // is a 404, not a failed spawn.
    let probe = open(script, open_flags::O_RDONLY);
    if probe < 0 {
        slot.fail(404);
        return;
    }
    close(probe);

    // The old server printed this line unconditionally (only the static-file
    // log lines were quiet-able) — keep that.
    st.mark(Phase::Log);
    {
        let date = dates.get(libakuma::time());
        let mut w = resp::FixedBuf::<192>::new();
        let _ = w.write_str("[");
        let _ = w.write_str(core::str::from_utf8(date).unwrap_or(""));
        let _ = w.write_str("] CGI ");
        let _ = w.write_str(slot.method.as_str());
        let _ = w.write_str(" ");
        let _ = w.write_str(core::str::from_utf8(slot.log_path.as_bytes()).unwrap_or(""));
        let _ = w.write_str("\n");
        if let Ok(s) = core::str::from_utf8(w.as_bytes()) {
            print(s);
        }
    }

    let query = core::str::from_utf8(slot.query.as_bytes()).unwrap_or("");
    let method_env = format!("REQUEST_METHOD={}", slot.method.as_str());
    let query_env = format!("QUERY_STRING={query}");
    let cgi_env: [&str; 2] = [&method_env, &query_env];

    // The old server handed the child `path method query` (interpreter case)
    // or `method query` (a binary CGI); keep both spellings.
    let spawn_result = if script.ends_with(".js") {
        let args: [&str; 3] = [script, slot.method.as_str(), query];
        spawn_with_env("/bin/qjs", Some(&args), stdin_for(slot.method, body), &cgi_env)
    } else {
        let args: [&str; 2] = [slot.method.as_str(), query];
        spawn_with_env(script, Some(&args), stdin_for(slot.method, body), &cgi_env)
    };

    match spawn_result {
        Some(r) => {
            slot.cgi_begin(r.pid, r.stdout_fd as i32, now);
            srv_tmp_open(slot, r.pid);
        }
        None => slot.fail(500),
    }
}

/// POST bodies go to the child on stdin; GET/HEAD spawn with no stdin at all,
/// exactly as before.
fn stdin_for(method: Method, body: Option<&[u8]>) -> Option<&[u8]> {
    if method == Method::Post {
        body
    } else {
        None
    }
}

#[cfg(feature = "cgi-log")]
fn srv_tmp_open(slot: &mut Conn, pid: u32) {
    let path = format!("/tmp/cgi_{pid}.out");
    let fd = open(&path, open_flags::O_WRONLY | open_flags::O_CREAT | open_flags::O_TRUNC);
    slot.tmp_fd = fd;
}

#[cfg(not(feature = "cgi-log"))]
fn srv_tmp_open(_slot: &mut Conn, _pid: u32) {}

#[cfg(feature = "cgi-log")]
fn cgi_tmp_write(fd: i32, bytes: &[u8]) {
    if fd >= 0 {
        libakuma::write_fd(fd, bytes);
    }
}

#[cfg(not(feature = "cgi-log"))]
fn cgi_tmp_write(_fd: i32, _bytes: &[u8]) {}

#[cfg(feature = "cgi-log")]
fn srv_tmp_close(slot: &mut Conn) {
    if slot.tmp_fd >= 0 {
        close(slot.tmp_fd);
        slot.tmp_fd = -1;
    }
}

#[cfg(not(feature = "cgi-log"))]
fn srv_tmp_close(_slot: &mut Conn) {}

/// Stage the streamed CGI response head: `Content-Type` comes out of the scan
/// buffer *before* [`Conn::cgi_take_body`] compacts the body over it.
fn stage_cgi_head(slot: &mut Conn, dates: &mut DateCache, body_off: usize) {
    let ct = cgi_content_type(&slot.data[..slot.data_len]);
    let date = dates.get(libakuma::time());
    let head = resp::head_200_streaming(date, ct);
    slot.cgi_take_body(head.as_bytes(), body_off);
}

// ============================================================================
// Write pumping, finishing, tearing down
// ============================================================================

/// Flush what is staged and, while the socket keeps accepting and the file
/// has bytes left, pull the next chunk through. A large file moves through
/// [`DATA_BUF`] in pieces; nothing reads it whole. At most [`PUMP_CHUNKS`]
/// pieces a round: a fast visitor could otherwise hold the loop for the whole
/// of a large file. `Partial` means there is more, and `POLLOUT` brings it back.
fn pump(srv: &mut Server, i: usize, st: &mut Stats) -> Flushed {
    let mut chunks = 0;
    loop {
        let slot = &mut srv.tbl.slots[i];
        let flushed = flush_slot(slot, srv.streams[i].as_ref(), st);
        match flushed {
            Flushed::Failed | Flushed::Partial => return flushed,
            Flushed::Done => {
                if slot.file_fd >= 0 && slot.file_remaining > 0 {
                    if chunks == PUMP_CHUNKS {
                        return Flushed::Partial;
                    }
                    chunks += 1;
                    if !refill_file_chunk(slot, st) {
                        return Flushed::Failed;
                    }
                    continue;
                }
                return Flushed::Done;
            }
        }
    }
}

/// One flush round for a slot's socket, through the slot's own staging
/// buffers: partial writes keep their place and resume on the next POLLOUT.
fn flush_slot(slot: &mut Conn, stream: Option<&TcpStream>, st: &mut Stats) -> Flushed {
    st.mark(Phase::Other);
    let Some(s) = stream else {
        return Flushed::Failed;
    };
    let mut written = 0usize;
    let result = slot.flush_out(|bytes| match s.write(bytes) {
        Ok(0) => WriteResult::Failed,
        Ok(n) => {
            written += n;
            WriteResult::Wrote(n)
        }
        Err(e) if e.kind == ErrorKind::WouldBlock => WriteResult::WouldBlock,
        Err(_) => WriteResult::Failed,
    });
    st.mark(Phase::Write);
    st.add_tx(written);
    result
}

/// Read the next file chunk into the staging buffer. `false`: the file ended
/// early (or read failed) — the caller tears the slot down, which is what the
/// old server's `break` did.
fn refill_file_chunk(slot: &mut Conn, st: &mut Stats) -> bool {
    let fd = slot.file_fd;
    let cap = slot.file_remaining;
    st.mark(Phase::File);
    let n = {
        let buf = slot.file_spare();
        let cap = cap.min(buf.len());
        read_fd(fd, &mut buf[..cap])
    };
    st.mark(Phase::File);
    if n <= 0 {
        return false;
    }
    slot.fed_file(n as usize);
    true
}

/// Close the slot if its response is fully delivered: everything staged has
/// been flushed and nothing is still being awaited (no file bytes left, no
/// live CGI pipe). A finished request counts toward the phase statistics.
fn maybe_finish(srv: &mut Server, i: usize, st: &mut Stats) {
    let done = {
        let slot = &srv.tbl.slots[i];
        slot.phase == SlotPhase::Send && !slot.want_write() && slot.all_flushed()
    };
    if done {
        close_slot(srv, i, st);
    }
}

/// Tear slot `i` down completely: no zombie, no orphan, no fd leak. The
/// child (if any) is killed and reaped before the slot is reused; the global
/// sweep at the top of the loop catches anything that dies between here and
/// there.
fn close_slot(srv: &mut Server, i: usize, st: &mut Stats) {
    let served = srv.tbl.slots[i].served;
    let slot = &mut srv.tbl.slots[i];
    if slot.cgi_pid != 0 {
        let _ = kill_signal(slot.cgi_pid, SIGKILL);
        // Non-blocking; if the kill has not landed this instant, the
        // top-of-loop `wait_any` sweep reaps the child.
        let _ = waitpid_status(slot.cgi_pid);
        slot.cgi_pid = 0;
    }
    if slot.cgi_fd >= 0 {
        close(slot.cgi_fd);
        slot.cgi_fd = -1;
    }
    if slot.file_fd >= 0 {
        close(slot.file_fd);
        slot.file_fd = -1;
    }
    srv_tmp_close(slot);
    srv.bodies[i] = None;
    srv.streams[i] = None; // Drop closes the client fd
    srv.tbl.release(i);
    if served {
        st.finish_request();
    }
}

// ============================================================================
// Small helpers
// ============================================================================

/// Read from the client socket. `Stalled` is the spurious-wakeup case; a
/// zero-length buffer is never handed to `read`, because recv returning 0
/// means EOF, not silence.
fn read_client(stream: Option<&TcpStream>, buf: &mut [u8]) -> ClientRead {
    let Some(s) = stream else {
        return ClientRead::Failed;
    };
    if buf.is_empty() {
        return ClientRead::Stalled;
    }
    match s.read(buf) {
        Ok(0) => ClientRead::Eof,
        Ok(n) => ClientRead::Bytes(n),
        Err(e) if e.kind == ErrorKind::WouldBlock => ClientRead::Stalled,
        Err(_) => ClientRead::Failed,
    }
}

/// The one-line request log (`[date] GET /path`), quiet-able with
/// `HTTPD_QUIET=1` exactly as before.
fn log_request(slot: &Conn, dates: &mut DateCache, st: &mut Stats) {
    if !st.verbose() {
        return;
    }
    st.mark(Phase::Log);
    let date = dates.get(libakuma::time());
    let mut w = resp::FixedBuf::<192>::new();
    let _ = w.write_str("[");
    let _ = w.write_str(core::str::from_utf8(date).unwrap_or(""));
    let _ = w.write_str("] ");
    let _ = w.write_str(slot.method.as_str());
    let _ = w.write_str(" ");
    let _ = w.write_str(core::str::from_utf8(slot.log_path.as_bytes()).unwrap_or(""));
    let _ = w.write_str("\n");
    if let Ok(s) = core::str::from_utf8(w.as_bytes()) {
        print(s);
    }
}
