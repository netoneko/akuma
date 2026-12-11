//! Type the clipboard into herdr's focused pane: a `pane.send_text` request on
//! herdr's API socket (`$HERDR_SOCKET_PATH`, else `~/.config/herdr/herdr.sock`)
//! for `$HERDR_ACTIVE_PANE_ID`. herdr has no paste action, so its config binds
//! `super+v` to this as a `type = "shell"` command, which gets
//! `HERDR_ACTIVE_PANE_ID`. Typed by hand in a pane it pastes into that pane
//! (`HERDR_PANE_ID`).
//!
//! The socket, not `herdr pane send-text <text>`: an argument is readable by
//! every process on the box through `ps` and `/proc/<pid>/cmdline` while the
//! CLI runs, and the clipboard is often a password. It also saves exec'ing
//! herdr's 30 MB binary.
//!
//! Not bracketed: `send_text` writes raw bytes and cannot see the pane's mode
//! 2004, so a multi-line paste into a shell runs line by line, as in a terminal
//! with bracketed paste off.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use copypaste::{Selection, herdr_socket, paste_pane, send_text_reply, send_text_request, sys, typed};
use libakuma::syscall;

const TOOL: &str = "herdr-paste";
const AF_UNIX: u64 = 1;
const SOCK_STREAM_CLOEXEC: u64 = 1 | 0o2_000_000;

#[unsafe(no_mangle)]
pub extern "C" fn main() {
    let text = sys::load(Selection::Clipboard).unwrap_or_else(|e| sys::fail(TOOL, &e, 1));
    if text.is_empty() {
        libakuma::exit(0);
    }
    let Some(pane) = paste_pane(libakuma::env("HERDR_ACTIVE_PANE_ID"), libakuma::env("HERDR_PANE_ID")) else {
        sys::fail(TOOL, "not in a herdr pane (no HERDR_ACTIVE_PANE_ID or HERDR_PANE_ID); wl-paste prints the clipboard", 1);
    };
    let typed: Vec<u8> = typed(&text).collect();
    if core::str::from_utf8(&typed).is_err() {
        sys::fail(TOOL, "the clipboard is not UTF-8 text", 1);
    }
    let path: String = match herdr_socket(libakuma::env("HERDR_SOCKET_PATH")) {
        Some(p) => p.into(),
        None => format!("{}/.config/herdr/herdr.sock", libakuma::env("HOME").unwrap_or("/root")),
    };
    let fd = connect(&path).unwrap_or_else(|e| sys::fail(TOOL, &format!("cannot connect to {path}: errno {e}"), 1));

    let mut req = Vec::with_capacity(typed.len() + 128);
    send_text_request(pane, &typed, &mut |b| req.extend_from_slice(b));
    let mut sent = 0;
    while sent < req.len() {
        let n = libakuma::write(fd, &req[sent..]);
        if n <= 0 {
            sys::fail(TOOL, "herdr closed its socket", 1);
        }
        sent += n.cast_unsigned();
    }
    // One line back.
    let mut reply = Vec::new();
    let mut buf = [0u8; 512];
    while !reply.contains(&b'\n') && reply.len() < 64 * 1024 {
        let n = libakuma::read(fd, &mut buf);
        if n <= 0 {
            break;
        }
        reply.extend_from_slice(&buf[..n.cast_unsigned()]);
    }
    libakuma::close(fd);
    match send_text_reply(&String::from_utf8_lossy(&reply)) {
        Ok(()) => libakuma::exit(0),
        Err(msg) => sys::fail(TOOL, &format!("herdr: {msg}"), 1),
    }
}

/// An `AF_UNIX` stream connected to `path`, or the errno.
fn connect(path: &str) -> Result<i32, i64> {
    let mut addr = [0u8; 110];
    let p = path.as_bytes();
    if p.len() >= addr.len() - 2 {
        return Err(36); // ENAMETOOLONG
    }
    addr[..2].copy_from_slice(&(AF_UNIX as u16).to_ne_bytes());
    addr[2..2 + p.len()].copy_from_slice(p);
    let fd = libakuma::syscall(syscall::SOCKET, AF_UNIX, SOCK_STREAM_CLOEXEC, 0, 0, 0, 0).cast_signed();
    if fd < 0 {
        return Err(-fd);
    }
    let len = (2 + p.len() + 1) as u64;
    let r = libakuma::syscall(syscall::CONNECT, fd.cast_unsigned(), addr.as_ptr() as u64, len, 0, 0, 0).cast_signed();
    if r < 0 {
        libakuma::close(fd as i32);
        return Err(-r);
    }
    Ok(fd as i32)
}
