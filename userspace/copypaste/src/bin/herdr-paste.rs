//! Type the clipboard into herdr's focused pane: `herdr pane send-text
//! $HERDR_ACTIVE_PANE_ID <text>`, run with this process's environment (herdr's
//! CLI finds its server through `HERDR_*`). herdr has no paste action, so its
//! config binds `super+v` to this as a `type = "shell"` command, which gets
//! `HERDR_ACTIVE_PANE_ID` and `HERDR_BIN_PATH`. Typed by hand in a pane it
//! pastes into that pane (`HERDR_PANE_ID`) with `/bin/herdr`.
//!
//! Not bracketed: `send-text` writes raw bytes and cannot see the pane's mode
//! 2004, so a multi-line paste into a shell runs line by line, as in a terminal
//! with bracketed paste off.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use copypaste::{Selection, herdr_bin, paste_pane, sys, typed};

const TOOL: &str = "herdr-paste";

#[unsafe(no_mangle)]
pub extern "C" fn main() {
    let text = sys::load(Selection::Clipboard).unwrap_or_else(|e| sys::fail(TOOL, &e, 1));
    if text.is_empty() {
        libakuma::exit(0);
    }
    let Some(pane) = paste_pane(libakuma::env("HERDR_ACTIVE_PANE_ID"), libakuma::env("HERDR_PANE_ID")) else {
        sys::fail(TOOL, "not in a herdr pane (no HERDR_ACTIVE_PANE_ID or HERDR_PANE_ID); wl-paste prints the clipboard", 1);
    };
    let herdr = herdr_bin(libakuma::env("HERDR_BIN_PATH"));
    let typed: Vec<u8> = typed(&text).collect();
    let Ok(typed) = String::from_utf8(typed) else {
        sys::fail(TOOL, "the clipboard is not UTF-8 text", 1);
    };
    let env: Vec<&str> = libakuma::env_all().collect();
    let argv = ["pane", "send-text", pane, typed.as_str()];
    let Some(child) = libakuma::spawn_with_env(herdr, Some(&argv), None, &env) else {
        sys::fail(TOOL, &format!("cannot run {herdr}"), 1);
    };
    // Drain what it prints so it never blocks on a full pipe, then reap it.
    let _ = sys::read_all(child.stdout_fd.cast_signed());
    libakuma::close(child.stdout_fd.cast_signed());
    // EOF on its stdout means it is exiting; reap it (non-blocking, so a few
    // tries) and report whether it succeeded.
    for _ in 0..200 {
        if let Some(st) = libakuma::waitpid_status(child.pid) {
            libakuma::exit(i32::from(!(st.exited() && st.exit_code() == 0)));
        }
        libakuma::sleep_ms(10);
    }
    sys::fail(TOOL, "herdr did not exit", 1);
}
