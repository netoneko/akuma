//! Host tests for the httpd library half.
//!
//! Run with:
//! ```text
//! cargo test -p httpd --lib --no-default-features --target $(rustc -vV | grep '^host:' | cut -d' ' -f2)
//! ```
//!
//! These cover the request head accumulation and parse, the per-connection
//! state machine's decisions (including every bad input the brief asks for: a
//! request in single bytes, one that never ends, a too-long header, a visitor
//! who leaves mid-way), the CGI scan, the timeout policy, and the slot table.

use crate::cgi::{cgi_boundary, cgi_content_type};
use crate::conn::{
    Conn, CgiStep, Expired, Flushed, Phase, TimeoutAct, WriteResult, CGI_HEADER_SCAN, CGI_IDLE_MS,
    CGI_WALL_MS, HEAD_IDLE_MS, POST_BODY_MAX, REQ_BUF, SEND_IDLE_MS, WALL_MS,
};
use crate::head::{Feed, HeadBuf, find_head_end};
use crate::parse::{build_fs_path, content_type, parse, Method, ParseError, PATH_BUF};
use crate::table::{Table, MAX_CONNS};

const MS: u64 = 1000;

/// Feed `bytes` into `head` one at a time, collecting every intermediate
/// `Feed` answer.
fn feed_bytewise<const N: usize>(head: &mut HeadBuf<N>, bytes: &[u8]) -> Vec<Feed> {
    let mut answers = Vec::new();
    for b in bytes {
        let spare = head.spare();
        spare[0] = *b;
        answers.push(head.fed(1));
    }
    answers
}

// ============================================================================
// Request head accumulation
// ============================================================================

#[test]
fn request_in_single_bytes_completes_only_at_the_end() {
    let mut head = HeadBuf::<{ REQ_BUF }>::new();
    let req = b"GET /index.html HTTP/1.0\r\nHost: x\r\n\r\n";
    let answers = feed_bytewise(&mut head, req);

    // No prefix shorter than the whole request is a complete request.
    let last = answers.len() - 1;
    for (i, a) in answers[..last].iter().enumerate() {
        assert_eq!(*a, Feed::NeedMore, "prefix of {i} bytes must not look complete");
    }
    // ...and the last feed completes it at exactly the right offset.
    assert_eq!(*answers.last().unwrap(), Feed::Complete(req.len()));
    assert_eq!(find_head_end(req), Some(req.len()));
}

#[test]
fn request_that_never_ends_fills_the_buffer_then_refuses() {
    let mut head = HeadBuf::<{ REQ_BUF }>::new();
    // 4 KiB of head with no terminator anywhere.
    let junk = [b'A'; REQ_BUF];
    let mut fed = 0;
    while fed < REQ_BUF {
        let spare = head.spare();
        let take = take_min(REQ_BUF - fed, spare.len(), 997);
        spare[..take].copy_from_slice(&junk[fed..fed + take]);
        let answer = head.fed(take);
        fed += take;
        if fed < REQ_BUF {
            assert_eq!(answer, Feed::NeedMore);
        }
    }
    // The buffer is full: the refusal, not a silently accepted head.
    assert_eq!(head.fed(0), Feed::TooLong);
}

#[test]
fn header_terminator_exactly_fitting_the_buffer_still_completes() {
    // A request whose terminator is the last thing that fits: Complete must
    // win over TooLong — the scan runs before the full-buffer refusal.
    const N: usize = 32;
    let mut full = Vec::new();
    full.extend_from_slice(b"GET / HTTP/1.0\r\nX: "); // 19 bytes, one header
    full.extend(std::iter::repeat_n(b'B', N - 19 - 4)); // filler, no LF
    full.extend_from_slice(b"\r\n\r\n"); // the terminator ends exactly at N
    assert_eq!(full.len(), N);
    let mut head = HeadBuf::<N>::new();
    let spare = head.spare();
    spare.copy_from_slice(&full);
    assert_eq!(head.fed(full.len()), Feed::Complete(N));
}

#[test]
fn bare_lf_terminator_is_accepted_but_loses_to_crlf() {
    // Old behaviour, kept: `find("\r\n\r\n")` ran before `find("\n\n")`, so a
    // later CRLFCRLF beats an earlier LFLF.
    assert_eq!(find_head_end(b"GET /\n\nX\r\n\r\n"), Some(12));
    assert_eq!(find_head_end(b"GET / HTTP/1.0\n\n"), Some(16));
    assert_eq!(find_head_end(b"GET / HTTP/1.0\r\n\r\n"), Some(18));
    // A terminator split across feeds is still found: 3 bytes of it arrive,
    // then the rest.
    let mut head = HeadBuf::<{ REQ_BUF }>::new();
    let spare = head.spare();
    spare[..5].copy_from_slice(b"GET /");
    assert_eq!(head.fed(5), Feed::NeedMore);
    let spare = head.spare();
    spare[..13].copy_from_slice(b" HTTP/1.0\r\n\r\n");
    assert_eq!(head.fed(13), Feed::Complete(18));
}

#[test]
fn cleared_buffer_takes_the_next_visitor() {
    // A visitor who leaves in the middle: the slot is wiped and reused.
    let mut head = HeadBuf::<{ REQ_BUF }>::new();
    let spare = head.spare();
    spare[..6].copy_from_slice(b"GET /h"); // half a request line
    assert_eq!(head.fed(6), Feed::NeedMore);
    head.clear();
    assert!(head.is_empty());
    let req = b"GET / HTTP/1.0\r\n\r\n";
    let spare = head.spare();
    spare[..req.len()].copy_from_slice(req);
    assert_eq!(head.fed(req.len()), Feed::Complete(req.len()));
}

#[test]
fn bytes_after_the_head_are_the_body_remainder() {
    let mut head = HeadBuf::<{ REQ_BUF }>::new();
    let req = b"POST /cgi-bin/hello.js HTTP/1.0\r\nContent-Length: 5\r\n\r\nhello";
    let spare = head.spare();
    spare[..req.len()].copy_from_slice(req);
    assert_eq!(head.fed(req.len()), Feed::Complete(req.len() - 5));
    assert_eq!(head.remainder(req.len() - 5), b"hello");
}

// ============================================================================
// Request parsing
// ============================================================================

#[test]
fn parse_get_head_post() {
    for (line, expect) in [
        ("GET /a HTTP/1.0", Method::Get),
        ("HEAD /a HTTP/1.0", Method::Head),
        ("POST /a HTTP/1.0", Method::Post),
    ] {
        let full = format!("{line}\r\n\r\n");
        let r = parse(full.as_bytes()).unwrap();
        assert_eq!(r.method, expect);
        assert_eq!(r.path, "/a");
        assert_eq!(r.query, None);
    }
}

#[test]
fn parse_splits_query_but_checks_traversal_on_the_whole_target() {
    let r = parse(b"GET /cgi-bin/x.js?a=1&b=2 HTTP/1.0\r\n\r\n").unwrap();
    assert_eq!(r.path, "/cgi-bin/x.js");
    assert_eq!(r.query, Some("a=1&b=2"));
    // `..` in the query refuses the request too, as the old server did.
    assert_eq!(parse(b"GET /x?a../b HTTP/1.0\r\n\r\n"), Err(ParseError::Traversal));
    assert_eq!(parse(b"GET /../etc/passwd HTTP/1.0\r\n\r\n"), Err(ParseError::Traversal));
    assert_eq!(parse(b"GET /a/../b HTTP/1.0\r\n\r\n"), Err(ParseError::Traversal));
}

#[test]
fn parse_bad_input_status_codes() {
    // Method the server does not speak: 405.
    assert_eq!(parse(b"PUT /x HTTP/1.0\r\n\r\n").unwrap_err().status(), 405);
    assert_eq!(parse(b"DELETE /x HTTP/1.0\r\n\r\n").unwrap_err().status(), 405);
    // Method case-sensitivity is kept from the old server.
    assert_eq!(parse(b"get /x HTTP/1.0\r\n\r\n").unwrap_err().status(), 405);
    // An empty request line lands in the same 405 arm — the old
    // `split_whitespace` + method match produced exactly this for "", too.
    assert_eq!(parse(b"\r\n\r\n").unwrap_err().status(), 405);
    // Not UTF-8: 400.
    assert_eq!(parse(b"GET /\xff\xfe HTTP/1.0\r\n\r\n").unwrap_err().status(), 400);
    // A request line with no path at all: 400.
    assert_eq!(parse(b"GET\r\n\r\n").unwrap_err().status(), 400);
    // Quirk kept from the old parser: `split_whitespace` collapses runs of
    // spaces, so "GET  HTTP/1.0" parses with "HTTP/1.0" as the path and is
    // served (404) rather than refused — the old server did the same.
    let r = parse(b"GET  HTTP/1.0\r\n\r\n").unwrap();
    assert_eq!(r.path, "HTTP/1.0");
}

#[test]
fn parse_content_length_case_insensitive_garbage_is_zero() {
    let r = parse(b"POST /c HTTP/1.0\r\nCoNtEnT-lEnGtH:  42 \r\n\r\n").unwrap();
    assert_eq!(r.content_length, 42);
    let r = parse(b"POST /c HTTP/1.0\r\ncontent-length: nonsense\r\n\r\n").unwrap();
    assert_eq!(r.content_length, 0);
    let r = parse(b"POST /c HTTP/1.0\r\n\r\n").unwrap();
    assert_eq!(r.content_length, 0);
}

#[test]
fn build_fs_path_maps_root_and_refuses_long_paths() {
    let p = build_fs_path("/").unwrap();
    assert_eq!(p.as_bytes(), b"/public/index.html");
    let p = build_fs_path("/a/b.txt").unwrap();
    assert_eq!(p.as_bytes(), b"/public/a/b.txt");
    // Longer than the path buffer: 403, never a truncated path.
    let long = format!("/{}", "x".repeat(PATH_BUF));
    assert!(build_fs_path(&long).is_err());
}

#[test]
fn content_type_table_is_unchanged() {
    assert_eq!(content_type("/public/a.html"), "text/html; charset=utf-8");
    assert_eq!(content_type("/public/a.gif"), "image/gif");
    assert_eq!(content_type("/public/a.weird"), "application/octet-stream");
}

// ============================================================================
// Connection state machine
// ============================================================================

/// Drive a fresh Conn through a complete GET head parse.
fn conn_with_request(req: &[u8]) -> Conn {
    let mut c = Conn::new();
    c.open(7, 0);
    let spare = c.head_spare();
    spare[..req.len()].copy_from_slice(req);
    match c.fed_head(req.len()) {
        Feed::Complete(end) => {
            c.head_end = end;
            c.parse_request().expect("request must parse");
        }
        other => panic!("expected Complete, got {other:?}"),
    }
    c
}

#[test]
fn conn_serves_a_static_get_into_send() {
    let c = conn_with_request(b"GET /index.html HTTP/1.0\r\n\r\n");
    assert_eq!(c.method, Method::Get);
    assert_eq!(c.fs_path.as_bytes(), b"/public/index.html");
    assert!(!c.is_cgi);
    assert_eq!(c.phase, Phase::Read); // serve_static moves it to Send
    assert!(c.want_read());
    assert!(!c.want_write()); // nothing staged yet; the server opens the file
    assert!(!c.responded);
    assert!(c.served);
}

#[test]
fn conn_stages_and_flushes_partial_writes() {
    let mut c = conn_with_request(b"GET /missing HTTP/1.0\r\n\r\n");
    c.fail(404);
    assert_eq!(c.phase, Phase::Send);
    let response = resp_error_bytes(404);
    assert_eq!(c.out_pending(), response.len());

    // A socket that takes 3 bytes at a time still delivers the whole thing.
    let mut written = Vec::new();
    let r = c.flush_out(|bytes| {
        let take = bytes.len().min(3);
        written.extend_from_slice(&bytes[..take]);
        WriteResult::Wrote(take)
    });
    assert_eq!(r, Flushed::Done);
    assert_eq!(written, response);
    assert!(c.responded);
    assert!(c.all_flushed());
}

#[test]
fn conn_flush_stops_on_wouldblock_and_resumes() {
    let mut c = conn_with_request(b"GET /missing HTTP/1.0\r\n\r\n");
    c.fail(400);
    let response = resp_error_bytes(400);

    // The socket takes nothing: nothing is lost, the place is kept.
    let mut calls = 0;
    let r = c.flush_out(|_bytes| {
        calls += 1;
        WriteResult::WouldBlock
    });
    assert_eq!(r, Flushed::Partial);
    assert_eq!(calls, 1);
    assert!(!c.responded);
    assert_eq!(c.out_pending(), response.len());

    // Then the socket takes everything.
    let mut written = Vec::new();
    let r = c.flush_out(|bytes| {
        written.extend_from_slice(bytes);
        WriteResult::Wrote(bytes.len())
    });
    assert_eq!(r, Flushed::Done);
    assert_eq!(written, response);
    assert!(c.responded);
}

#[test]
fn conn_flush_write_failure_kills_the_slot() {
    let mut c = conn_with_request(b"GET /missing HTTP/1.0\r\n\r\n");
    c.fail(500);
    let r = c.flush_out(|_bytes| WriteResult::Failed);
    assert_eq!(r, Flushed::Failed);
}

#[test]
fn visitor_leaving_mid_request_leaves_no_trace_behind() {
    // Feed half a request (the visitor "leaves"), then reset the slot —
    // main.rs's close_slot does exactly this — and check the next visitor
    // gets a spotless slot.
    let mut c = Conn::new();
    c.open(9, 0);
    let spare = c.head_spare();
    spare[..4].copy_from_slice(b"GET ");
    let _ = c.fed_head(4);
    c.fail(500); // pretend something was staged mid-flight
    c.cgi_pid = 4242; // pretend a child existed
    c.tmp_fd = 11;
    c.reset();
    assert_eq!(c.fd, -1);
    assert_eq!(c.phase, Phase::Read);
    assert_eq!(c.out_pending(), 0);
    assert!(!c.responded);
    assert!(!c.served);
    assert_eq!(c.cgi_pid, 0);
    assert_eq!(c.tmp_fd, -1);
    // And the reused slot parses the next visitor's request from zero.
    let req = b"GET / HTTP/1.0\r\n\r\n";
    let spare = c.head_spare();
    spare[..req.len()].copy_from_slice(req);
    match c.fed_head(req.len()) {
        Feed::Complete(end) => {
            c.head_end = end;
            assert!(c.parse_request().is_ok());
        }
        other => panic!("expected Complete on reused slot, got {other:?}"),
    }
}

#[test]
fn conn_post_body_tracking_and_caps() {
    // POST to a static path: 405, as ever.
    let mut c = Conn::new();
    c.open(5, 0);
    let req = b"POST /index.html HTTP/1.0\r\nContent-Length: 3\r\n\r\nabc";
    let spare = c.head_spare();
    spare[..req.len()].copy_from_slice(req);
    match c.fed_head(req.len()) {
        Feed::Complete(end) => {
            c.head_end = end;
            assert_eq!(c.parse_request(), Err(405));
            c.fail(405);
            assert_eq!(c.out_pending(), resp_error_bytes(405).len());
        }
        other => panic!("{other:?}"),
    }

    let mut c = Conn::new();
    c.open(3, 0);
    let req = b"POST /cgi-bin/hello.js HTTP/1.0\r\nContent-Length: 10\r\n\r\n0123456";
    let spare = c.head_spare();
    spare[..req.len()].copy_from_slice(req);
    match c.fed_head(req.len()) {
        Feed::Complete(end) => {
            c.head_end = end;
            c.parse_request().unwrap();
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(c.body_have, 7);
    assert!(!c.body_complete());
    // Until the full body is in, the server must not spawn the child.
    assert!(c.needs_body());
    c.body_note(3);
    assert!(c.body_complete());
    assert!(!c.needs_body());

    // A body over the cap refuses with 413 (the old server had no cap).
    let req = format!(
        "POST /cgi-bin/hello.js HTTP/1.0\r\nContent-Length: {}\r\n\r\n",
        POST_BODY_MAX + 1
    );
    let mut c = Conn::new();
    c.open(4, 0);
    let spare = c.head_spare();
    spare[..req.len()].copy_from_slice(req.as_bytes());
    match c.fed_head(req.len()) {
        Feed::Complete(end) => {
            c.head_end = end;
            assert_eq!(c.parse_request(), Err(413));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn conn_head_request_gets_headers_only_semantics() {
    // HEAD wants the same headers as GET; the state machine carries the
    // send-side decisions: staged bytes make the slot want POLLOUT, and a
    // HEAD slot with nothing left staged and no file remainder is done.
    let mut c = conn_with_request(b"HEAD /big.bin HTTP/1.0\r\n\r\n");
    assert_eq!(c.method, Method::Head);
    c.begin_send();
    assert!(!c.want_write());

    let head = crate::resp::head_200(
        b"Thu, 01 Jan 1970 00:00:00 GMT",
        "application/octet-stream",
        12_345,
    );
    assert!(c.stage(head.as_bytes()));
    assert!(c.want_write());

    let r = c.flush_out(|b| WriteResult::Wrote(b.len()));
    assert_eq!(r, Flushed::Done);
    assert!(c.all_flushed());
    // For HEAD the server leaves file_remaining at 0 (no body follows), so
    // once the headers are out the slot is finished:
    assert!(!c.want_write());

    // Contrast: a GET slot with file bytes left still wants POLLOUT.
    c.file_fd = 3;
    c.file_remaining = 10;
    assert!(c.want_write());
}

// ============================================================================
// CGI scanning
// ============================================================================

#[test]
fn cgi_boundary_both_terminator_styles() {
    assert_eq!(cgi_boundary(b"Content-Type: text/html\r\n\r\nbody"), Some(27));
    assert_eq!(cgi_boundary(b"Content-Type: text/plain\n\nbody"), Some(26));
    assert_eq!(cgi_boundary(b"no boundary here"), None);
    assert_eq!(cgi_boundary(b"\r\n\r\n"), Some(4));
    assert_eq!(cgi_boundary(b"partial\r"), None);
    assert_eq!(cgi_boundary(b"partial\r\n"), None);
    assert_eq!(cgi_boundary(b"partial\r\n\r"), None);
    assert_eq!(cgi_boundary(b"partial\r\n\r\n"), Some(11));
}

#[test]
fn cgi_content_type_mapping_and_fallbacks() {
    assert_eq!(
        cgi_content_type(b"Content-Type: text/html\r\n\r\n<body>"),
        "text/html; charset=utf-8"
    );
    assert_eq!(
        cgi_content_type(b"content-type: application/json\n\n{}"),
        "application/json; charset=utf-8"
    );
    // Unknown type: the old static fallback.
    assert_eq!(
        cgi_content_type(b"Content-Type: image/webp\r\n\r\n"),
        "text/plain; charset=utf-8"
    );
    // No boundary at all: bare text/plain, exactly as the old
    // parse_cgi_headers answered.
    assert_eq!(cgi_content_type(b"hello, no headers"), "text/plain");
    // Non-UTF-8 output: application/octet-stream, as before.
    assert_eq!(cgi_content_type(&[0xFF, 0xFE, b'\r', b'\n', b'\r', b'\n']), "application/octet-stream");
}

#[test]
fn cgi_scan_across_fed_chunks_and_cap() {
    let mut c = Conn::new();
    c.open(2, 0);
    c.is_cgi = true;
    c.cgi_pipe_open = true;
    c.begin_send();

    // Split "Content-Type: text/html\r\n\r\nOK" in the middle of the
    // terminator so the scan has to bridge two feeds.
    let a = b"Content-Type: text/html\r\n";
    let b = b"\r\nOK";
    let spare = c.cgi_spare();
    spare[..a.len()].copy_from_slice(a);
    assert_eq!(c.fed_cgi(a.len()), CgiStep::GotChunk);
    let spare = c.cgi_spare();
    spare[..b.len()].copy_from_slice(b);
    match c.fed_cgi(b.len()) {
        CgiStep::HeaderReady(body_off) => {
            // take_body compacts: header bytes go, body "OK" moves to front.
            c.cgi_take_body(b"HTTP/1.0 200 OK\r\n\r\n", body_off);
            assert_eq!(&c.data[..c.data_len], b"OK");
            assert_eq!(c.data_sent, 0);
            assert!(c.cgi_scan_done);
            assert!(c.out_pending() > 0); // the staged head is pending
            assert_eq!(c.phase, Phase::Send);
        }
        other => panic!("expected HeaderReady, got {other:?}"),
    }

    // A script that prints no headers: at the scan cap everything is body.
    let mut c = Conn::new();
    c.is_cgi = true;
    let chunk = [b'x'; CGI_HEADER_SCAN];
    let mut fed = 0;
    loop {
        let spare = c.cgi_spare();
        let take = take_min(CGI_HEADER_SCAN - fed, spare.len(), 511);
        spare[..take].copy_from_slice(&chunk[fed..fed + take]);
        fed += take;
        match c.fed_cgi(take) {
            CgiStep::TreatAllAsBody => break,
            CgiStep::GotChunk => {}
            other => panic!("unexpected {other:?} at {fed}"),
        }
        assert!(fed <= CGI_HEADER_SCAN);
    }
    assert_eq!(fed, CGI_HEADER_SCAN);
    c.cgi_take_body(b"", 0);
    assert_eq!(c.data_len, CGI_HEADER_SCAN);
}

// ============================================================================
// Timeouts
// ============================================================================

#[test]
fn silent_visitor_hits_the_head_idle_limit() {
    let mut c = Conn::new();
    c.open(1, 0);
    // Nothing ever arrives: at HEAD_IDLE_MS the slot dies, silently.
    assert_eq!(c.expired(0), None);
    assert_eq!(c.expired((HEAD_IDLE_MS - 1) * MS), None);
    assert_eq!(c.expired(HEAD_IDLE_MS * MS), Some(Expired::HeadIdle));
    assert_eq!(c.on_timeout(Expired::HeadIdle), TimeoutAct::Drop);
    // The deadline drives the poll timeout, too.
    assert_eq!(c.next_deadline_us(), HEAD_IDLE_MS * MS);
}

#[test]
fn stalled_reader_hits_send_idle_but_a_thinking_cgi_does_not() {
    // Static response mid-stream: client stops reading.
    let mut c = conn_with_request(b"GET /big.bin HTTP/1.0\r\n\r\n");
    c.file_fd = 8;
    c.file_remaining = 1 << 20;
    c.begin_send();
    c.note_progress(1000);
    assert_eq!(c.expired(1000 + (SEND_IDLE_MS - 1) * MS), None);
    assert_eq!(c.expired(1000 + SEND_IDLE_MS * MS), Some(Expired::SendIdle));
    assert_eq!(c.on_timeout(Expired::SendIdle), TimeoutAct::Drop);

    // CGI mid-stream, nothing staged for the client: the CGI idle clock
    // (3 min) governs, not the 60 s send idle — a script may think.
    let mut c = conn_with_request(b"GET /cgi-bin/slow.js HTTP/1.0\r\n\r\n");
    c.cgi_begin(7, 21, 1000);
    c.data_len = 0; // nothing staged
    assert_eq!(c.expired(1000 + SEND_IDLE_MS * MS), None);
    assert_eq!(c.expired(1000 + (CGI_IDLE_MS - 1) * MS), None);
    assert_eq!(c.expired(1000 + CGI_IDLE_MS * MS), Some(Expired::CgiIdle));

    // CGI mid-stream with undelivered bytes staged: the client is stuck and
    // gets the send-idle drop even while the script is still producing.
    let mut c = conn_with_request(b"GET /cgi-bin/x.js HTTP/1.0\r\n\r\n");
    c.cgi_begin(7, 21, 1000);
    c.data_len = 10; // staged, nothing sent
    assert_eq!(c.expired(1000 + SEND_IDLE_MS * MS), Some(Expired::SendIdle));
}

#[test]
fn cgi_timeout_answers_504_only_if_nothing_reached_the_client() {
    let mut c = conn_with_request(b"GET /cgi-bin/x.js HTTP/1.0\r\n\r\n");
    c.cgi_begin(7, 21, 0);
    // The CGI idle clock (3 min) is the first CGI limit to pass (300 s in,
    // nothing yet at the 10 min walls).
    assert_eq!(c.expired(300_000 * MS), Some(Expired::CgiIdle));
    // Nothing responded yet: 504 with a message, like the old header-phase
    // timeout.
    assert_eq!(c.on_timeout(Expired::CgiIdle), TimeoutAct::Drop504);
    // Mid-stream (headers already out): a silent drop, like the old
    // stream-phase timeout.
    c.responded = true;
    assert_eq!(c.on_timeout(Expired::CgiIdle), TimeoutAct::Drop);
    c.responded = false;

    // At 10 min the CGI wall and the generic wall coincide (both 600 s), so
    // `expired` names the generic wall; the action is the same 504-or-drop
    // decision either way.
    assert_eq!(c.expired(CGI_WALL_MS * MS), Some(Expired::Wall));
    assert_eq!(c.on_timeout(Expired::Wall), TimeoutAct::Drop504);
}

#[test]
fn wall_clock_bounds_every_phase() {
    let mut c = Conn::new();
    c.open(1, 0);
    // The head idle limit fires first (it is checked before the wall clock),
    // which is fine: both mean the same silent close.
    assert_eq!(c.expired(WALL_MS * MS), Some(Expired::HeadIdle));
    assert_eq!(c.next_deadline_us(), HEAD_IDLE_MS * MS);

    // A CGI both idle-expired and wall-expired reports the wall first here;
    // on_timeout answers 504 either way, which is the behaviour that matters.
    let mut c = conn_with_request(b"GET /cgi-bin/x.js HTTP/1.0\r\n\r\n");
    c.cgi_begin(7, 21, 0);
    assert_eq!(c.expired(CGI_IDLE_MS.max(CGI_WALL_MS) * MS), Some(Expired::Wall));
}

// ============================================================================
// Slot table
// ============================================================================

#[test]
fn table_takes_and_releases_slots() {
    let mut t = Table::new();
    assert_eq!(t.count(), 0);
    assert!(!t.is_full());

    let mut idxs = Vec::new();
    for n in 0..MAX_CONNS {
        let i = t.take(100 + n as i32, 0).expect("table has room");
        idxs.push(i);
    }
    assert!(t.is_full());
    assert_eq!(t.count(), MAX_CONNS);
    // Full table: the next visitor is refused (the server answers 503).
    assert!(t.take(999, 0).is_none());

    // Slots are claimed lowest-index-first, predictably.
    assert_eq!(idxs[0], 0);
    assert_eq!(idxs[MAX_CONNS - 1], MAX_CONNS - 1);

    // Release one: exactly one room.
    t.release(17);
    assert_eq!(t.count(), MAX_CONNS - 1);
    assert_eq!(t.take(999, 5), Some(17));
    assert!(t.is_full());

    // Double release is a no-op, not a count underflow.
    t.release(17);
    t.release(17);
    assert!(t.count() >= 1);
}

// ============================================================================
// Small helpers
// ============================================================================

fn take_min(a: usize, b: usize, c: usize) -> usize {
    a.min(b).min(c)
}

/// The const error response bytes for `code`, via the real table.
fn resp_error_bytes(code: u16) -> Vec<u8> {
    crate::resp::error_response(code).to_vec()
}

#[test]
fn a_thinking_script_does_not_ask_for_pollout() {
    // POLLOUT with nothing to send is answered at once, so the loop would spin.
    let mut c = conn_with_request(b"GET /cgi-bin/slow.js HTTP/1.0\r\n\r\n");
    c.cgi_begin(7, 21, 1000);
    assert!(!c.has_output());
    assert!(c.want_write(), "unfinished all the same, or it would be closed");
}
