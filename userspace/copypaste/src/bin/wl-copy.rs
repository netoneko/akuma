//! `wl-copy` without a compositor: the text (arguments, else stdin) into the
//! clipboard file. `copypaste`'s lib header says why.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;

use copypaste::{ArgError, parse_copy, sys, trim_newline};

const TOOL: &str = "wl-copy";

#[unsafe(no_mangle)]
pub extern "C" fn main() {
    let args = sys::args();
    let c = match parse_copy(&args) {
        Ok(c) => c,
        Err(ArgError::Unsupported(a)) => sys::fail(TOOL, &format!("unsupported option {a}"), 1),
        Err(ArgError::MissingValue(a)) => sys::fail(TOOL, &format!("{a} needs a value"), 1),
        Err(ArgError::NotText(t)) => sys::fail(TOOL, &format!("only text is supported, not {t}"), 1),
    };
    if c.clear {
        sys::clear(c.selection);
        libakuma::exit(0);
    }
    let owned = if let Some(i) = c.text_from {
        args[i..].join(" ").into_bytes()
    } else {
        sys::read_all(0).unwrap_or_else(|e| sys::fail(TOOL, &format!("stdin: {e}"), 1))
    };
    let text: &[u8] = &owned;
    let text = if c.trim_newline { trim_newline(text) } else { text };
    if let Err(e) = sys::store(c.selection, text) {
        sys::fail(TOOL, &e, 1);
    }
    libakuma::exit(0);
}
