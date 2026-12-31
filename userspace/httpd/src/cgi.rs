//! CGI output scanning: finding the header/body boundary and the declared
//! `Content-Type` in a CGI script's stdout.
//!
//! Moved out of `main.rs` unchanged in behaviour so the host tests can hit
//! both terminator styles, the scan cap, and the static content-type mapping.

/// Find the CGI header/body boundary in `data`: the first `\r\n\r\n`
/// (preferred, like the old `find`-based code) or `\n\n`. Returns the offset
/// just *past* the terminator. `None` when the boundary has not arrived yet.
#[must_use]
pub fn cgi_boundary(data: &[u8]) -> Option<usize> {
    // scan as bytes to avoid UTF-8 conversion overhead on each chunk
    let len = data.len();
    if len >= 4 {
        for i in 0..len - 3 {
            if data[i] == b'\r' && data[i + 1] == b'\n' && data[i + 2] == b'\r' && data[i + 3] == b'\n'
            {
                return Some(i + 4);
            }
        }
    }
    if len >= 2 {
        for i in 0..len - 1 {
            if data[i] == b'\n' && data[i + 1] == b'\n' {
                return Some(i + 2);
            }
        }
    }
    None
}

/// The static `Content-Type` the CGI response is served with: taken from the
/// script's `Content-Type:` header (case-insensitive name, both spellings the
/// old code matched) when a header/body boundary is present, with the old
/// function's exact fallbacks otherwise — `application/octet-stream` for
/// non-UTF-8 output, bare `text/plain` when no boundary has arrived, and
/// `text/plain; charset=utf-8` for an unmatched `Content-Type`.
///
/// `scan` is the CGI output accumulated so far, boundary included or not.
#[must_use]
pub fn cgi_content_type(scan: &[u8]) -> &'static str {
    let scan_str = match core::str::from_utf8(scan) {
        Ok(s) => s,
        Err(_) => return "application/octet-stream",
    };

    let headers = match boundary_header_region(scan_str) {
        Some(h) => h,
        // No boundary: the old `parse_cgi_headers` answered bare `text/plain`
        // without looking for a Content-Type at all — keep that.
        None => return "text/plain",
    };

    let mut content_type = "text/plain";
    for line in headers.lines() {
        if let Some(v) = line.strip_prefix("Content-Type:") {
            content_type = v.trim();
            break;
        }
        if let Some(v) = line.strip_prefix("content-type:") {
            content_type = v.trim();
            break;
        }
    }

    // The matched value points into `scan_str`, which does not outlive this
    // function — the same constraint the old code hit. Use the same static
    // match for the types that matter; fall back to text/plain.
    match content_type {
        t if t.starts_with("text/html") => "text/html; charset=utf-8",
        t if t.starts_with("text/plain") => "text/plain; charset=utf-8",
        t if t.starts_with("application/json") => "application/json; charset=utf-8",
        t if t.starts_with("application/javascript") => "application/javascript; charset=utf-8",
        _ => "text/plain; charset=utf-8",
    }
}

/// The header region of `s` (everything before the first terminator), or
/// `None` when no terminator is present.
fn boundary_header_region(s: &str) -> Option<&str> {
    if let Some(pos) = s.find("\r\n\r\n") {
        Some(&s[..pos])
    } else {
        let pos = s.find("\n\n")?;
        Some(&s[..pos])
    }
}
