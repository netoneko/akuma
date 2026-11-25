// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! What the JavaScript host provides: the console and a monotonic clock. Imports from the wasm module `env`.

use core::fmt::{self, Write};

#[link(wasm_import_module = "env")]
unsafe extern "C" {
    /// `fd` 1 is stdout, 2 stderr (the guest's and the kernel's own text).
    fn host_write(fd: i32, ptr: *const u8, len: usize);
    /// Monotonic nanoseconds.
    fn host_now_ns() -> f64;
    /// Wall-clock nanoseconds since the Unix epoch.
    fn host_wall_ns() -> f64;
    /// Starts a TCP connection for socket slot `id`; the outcome comes back as `akuma_net_event`.
    fn host_net_connect(id: u32, ip: u32, port: u32);
    /// Sends bytes on socket `id`'s connection.
    fn host_net_send(id: u32, ptr: *const u8, len: usize);
    /// Closes socket `id`'s connection (or datagram socket).
    fn host_net_close(id: u32);
    /// Sends one datagram from socket `id`; a reply, if any, comes back through `akuma_net_rx_*`.
    fn host_net_udp(id: u32, ip: u32, port: u32, ptr: *const u8, len: usize);
}

/// Writes `bytes` to the host console on `fd`.
pub fn write(fd: i32, bytes: &[u8]) {
    // SAFETY: the host reads `len` bytes at `ptr` during the call and keeps nothing.
    unsafe { host_write(fd, bytes.as_ptr(), bytes.len()) }
}

/// Monotonic time in nanoseconds.
#[must_use]
pub fn now_ns() -> u64 {
    // SAFETY: a pure host query.
    let t = unsafe { host_now_ns() };
    if t > 0.0 { t as u64 } else { 0 }
}

struct Stderr;

impl Write for Stderr {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        write(2, s.as_bytes());
        Ok(())
    }
}

/// Kernel text on the console: formatted straight into the host, no buffer and no allocation.
pub fn print(args: fmt::Arguments<'_>) {
    let _ = Stderr.write_fmt(args);
}

/// Wall-clock time in nanoseconds since the Unix epoch (0 if the host has none).
#[must_use]
pub fn wall_ns() -> u64 {
    // SAFETY: a pure host query.
    let t = unsafe { host_wall_ns() };
    if t > 0.0 { t as u64 } else { 0 }
}

/// Starts connecting socket `id` to `ip:port` (`ip` as a big-endian word).
pub fn net_connect(id: u32, ip: u32, port: u16) {
    // SAFETY: plain integers; the host answers later through exports.
    unsafe { host_net_connect(id, ip, u32::from(port)) }
}

/// Sends `bytes` on socket `id`.
pub fn net_send(id: u32, bytes: &[u8]) {
    // SAFETY: the host reads `len` bytes at `ptr` during the call and keeps nothing.
    unsafe { host_net_send(id, bytes.as_ptr(), bytes.len()) }
}

pub fn net_close(id: u32) {
    // SAFETY: plain integers.
    unsafe { host_net_close(id) }
}

/// Sends one datagram.
pub fn net_udp(id: u32, ip: u32, port: u16, bytes: &[u8]) {
    // SAFETY: the host reads `len` bytes at `ptr` during the call and keeps nothing.
    unsafe { host_net_udp(id, ip, u32::from(port), bytes.as_ptr(), bytes.len()) }
}
