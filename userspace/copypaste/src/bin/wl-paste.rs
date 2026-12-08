//! `wl-paste` without a compositor: the clipboard file to stdout. `copypaste`'s
//! lib header says why.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;

use copypaste::{ArgError, TYPES, parse_paste, paste_appends_newline, sys};

const TOOL: &str = "wl-paste";

#[unsafe(no_mangle)]
pub extern "C" fn main() {
    let args = sys::args();
    let p = match parse_paste(&args) {
        Ok(p) => p,
        Err(ArgError::Unsupported(a)) => sys::fail(TOOL, &format!("unsupported option {a}"), 1),
        Err(ArgError::MissingValue(a)) => sys::fail(TOOL, &format!("{a} needs a value"), 1),
        Err(ArgError::NotText(t)) => sys::fail(TOOL, &format!("unsupported type {t}"), 1),
    };
    let text = sys::load(p.selection).unwrap_or_else(|e| sys::fail(TOOL, &e, 1));
    if text.is_empty() {
        sys::fail(TOOL, "Nothing is copied", 1);
    }
    if p.wants_other_type {
        sys::fail(TOOL, "No suitable type of content copied", 1);
    }
    let out = if p.list_types { TYPES.as_bytes() } else { &text };
    let mut r = sys::write_all(1, out);
    if r.is_ok() && !p.list_types && !p.no_newline && paste_appends_newline(&text) {
        r = sys::write_all(1, b"\n");
    }
    if let Err(e) = r {
        sys::fail(TOOL, &e, 1);
    }
    libakuma::exit(0);
}
