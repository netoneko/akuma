//! HTTP request-line and header parsing, plus the filesystem path build.
//!
//! Everything here is pure bytes-in, values-out so the host test suite can
//! throw arbitrary garbage at it. The old parser did the same work inline in
//! `handle_connection` with one `read()`'s worth of bytes and no test coverage;
//! the decisions it made are preserved here one for one, with the two bugs
//! noted at [`build_fs_path`] and [`parse`] fixed rather than carried over.

use crate::head::find_head_end;
use crate::resp::FixedBuf;

use core::fmt::Write as _;

/// Longest filesystem path this server will build. Anything longer is refused
/// with a 403 rather than truncated — a truncated path resolves to a different
/// file, which is a correctness bug wearing a buffer-size costume.
pub const PATH_BUF: usize = 512;

/// The method on the request line. Only the three the old server accepted are
/// here; anything else is `405`, exactly as before. Comparison is
/// case-sensitive — HTTP methods are, and the old server was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Head,
    Post,
}

impl Method {
    /// The spelling used in logs and the `REQUEST_METHOD` CGI variable.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Head => "HEAD",
            Method::Post => "POST",
        }
    }
}

/// Why a request head was refused. The `status` mapping is the old server's,
/// byte for byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseError {
    /// Head bytes were not UTF-8. 400 (the old server 400'd on this).
    Utf8,
    /// No request line / no path on it. 400.
    Malformed,
    /// Method is not GET/HEAD/POST. 405.
    Method,
    /// Path contains `..`. 403 — refused, never resolved.
    Traversal,
    /// `/public` + path does not fit the path buffer. 403, same as the old
    /// `truncated()` check: truncation would resolve to some *other* file.
    PathTooLong,
}

impl ParseError {
    /// The HTTP status this refusal is answered with.
    #[must_use]
    pub const fn status(self) -> u16 {
        match self {
            ParseError::Utf8 | ParseError::Malformed => 400,
            ParseError::Method => 405,
            ParseError::Traversal | ParseError::PathTooLong => 403,
        }
    }
}

/// A parsed request head. Borrows from the head buffer, so nothing is copied
/// out of it; the connection slot copies what it needs (`method`, the built
/// filesystem path, `content_length`) into its own storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request<'a> {
    pub method: Method,
    /// The path as sent, query string included. Traversal checks run on this —
    /// `..` in a query string is refused too, exactly as the old server (which
    /// never split the two for this check) refused it.
    pub raw_path: &'a str,
    /// Path with any `?query` stripped. Static files are served from this.
    pub path: &'a str,
    /// Query string, without the `?`.
    pub query: Option<&'a str>,
    /// `Content-Length` from the head, 0 when absent. A garbage value parses
    /// as 0 (the old code treated an unparseable length as "no body" too).
    pub content_length: usize,
}

/// Parse a complete request head (`buf` ends with the terminator, as reported
/// by [`Feed::Complete`](crate::head::Feed::Complete)).
///
/// One deliberate fix against the old inline parser: the static-file path is
/// the *decoded request path with the query stripped*. The old code built the
/// filesystem path from the target *with* the query still on it, so
/// `GET /index.html?x=1` looked for a file literally named `/public/index.html?x`
/// and 404'd. CGI kept the split (`parse_path_and_query`), static files did
/// not; here the split happens once, for both.
pub fn parse(buf: &[u8]) -> Result<Request<'_>, ParseError> {
    let s = core::str::from_utf8(buf).map_err(|_| ParseError::Utf8)?;

    // The request line: up to the first LF, minus a trailing CR if present.
    let lf = s.find('\n').ok_or(ParseError::Malformed)?;
    let line_end = if lf > 0 && s.as_bytes()[lf - 1] == b'\r' { lf - 1 } else { lf };
    let line = &s[..line_end];

    let mut parts = line.split_whitespace();
    let method = match parts.next().unwrap_or("") {
        "GET" => Method::Get,
        "HEAD" => Method::Head,
        "POST" => Method::Post,
        _ => return Err(ParseError::Method),
    };
    let raw_path = parts.next().ok_or(ParseError::Malformed)?;
    // The protocol token (and any garbage after it) is ignored, exactly as the
    // old server ignored it: it speaks HTTP/1.0 and closes after one response.

    let (path, query) = match raw_path.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (raw_path, None),
    };

    if raw_path.contains("..") {
        return Err(ParseError::Traversal);
    }

    let content_length = find_content_length(s).unwrap_or(0);

    Ok(Request { method, raw_path, path, query, content_length })
}

/// Scan a request head for a `Content-Length:` header, case-insensitively on
/// the name. `None` when absent or not a decimal number.
#[must_use]
pub fn find_content_length(head: &str) -> Option<usize> {
    for line in head.lines() {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                return value.trim().parse::<usize>().ok();
            }
        }
    }
    None
}

/// Build the filesystem path for a static request: `/public` + path, with `/`
/// meaning `/public/index.html`.
///
/// # Errors
/// [`ParseError::PathTooLong`] — the built path does not fit [`PATH_BUF`];
/// the caller answers 403 rather than truncate.
pub fn build_fs_path(path: &str) -> Result<FixedBuf<PATH_BUF>, ParseError> {
    let mut fs_path = FixedBuf::<PATH_BUF>::new();
    let _ = fs_path.write_str("/public");
    let _ = fs_path.write_str(if path == "/" { "/index.html" } else { path });
    if fs_path.truncated() {
        return Err(ParseError::PathTooLong);
    }
    Ok(fs_path)
}

/// MIME type by suffix, the same table the old server had. Nothing here can
/// fail; the fallback is `application/octet-stream`, as before.
#[must_use]
pub fn content_type(path: &str) -> &'static str {
    if path.ends_with(".html") || path.ends_with(".htm") {
        "text/html; charset=utf-8"
    } else if path.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if path.ends_with(".js") {
        "application/javascript; charset=utf-8"
    } else if path.ends_with(".json") {
        "application/json; charset=utf-8"
    } else if path.ends_with(".txt") {
        "text/plain; charset=utf-8"
    } else if path.ends_with(".png") {
        "image/png"
    } else if path.ends_with(".jpg") || path.ends_with(".jpeg") {
        "image/jpeg"
    } else if path.ends_with(".gif") {
        "image/gif"
    } else if path.ends_with(".svg") {
        "image/svg+xml"
    } else if path.ends_with(".ico") {
        "image/x-icon"
    } else {
        "application/octet-stream"
    }
}

/// Whether `head` (a full request head, terminator included) is well-formed
/// enough to be parsed — a cheap pre-check used by tests; the real parse is
/// [`parse`].
#[must_use]
pub fn head_complete(buf: &[u8]) -> bool {
    find_head_end(buf).is_some()
}
