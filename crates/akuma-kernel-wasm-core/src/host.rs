// SPDX-License-Identifier: BSD-2-Clause
// Copyright (C) 2026 Akuma contributors
//! What the machine's host provides: the console, two clocks and the network.
//!
//! A table of functions the machine half installs once ([`install`]) before [`crate::start`]; the kernel calls the
//! free functions below.

use core::fmt::{self, Write};

use crate::mem::Global;

/// The host's side. Every function returns at once; a network outcome comes back later through [`crate::net`]'s
/// `event`/`rx_*` entry points.
#[derive(Clone, Copy)]
pub struct Host {
    /// Console output: `fd` 1 is stdout, 2 stderr (the guest's and the kernel's own text).
    pub write: fn(fd: i32, bytes: &[u8]),
    /// Monotonic nanoseconds.
    pub now_ns: fn() -> u64,
    /// Wall-clock nanoseconds since the Unix epoch (0 if the host has none).
    pub wall_ns: fn() -> u64,
    /// Starts a TCP connection for socket slot `id` to `ip:port` (`ip` a big-endian word).
    pub net_connect: fn(id: u32, ip: u32, port: u16),
    /// Sends bytes on socket `id`'s connection.
    pub net_send: fn(id: u32, bytes: &[u8]),
    /// Closes socket `id`'s connection (or datagram socket).
    pub net_close: fn(id: u32),
    /// Sends one datagram from socket `id`.
    pub net_udp: fn(id: u32, ip: u32, port: u16, bytes: &[u8]),
}

fn nothing(_: i32, _: &[u8]) {}
fn zero() -> u64 {
    0
}

static HOST: Global<Host> = Global::new(Host {
    write: nothing,
    now_ns: zero,
    wall_ns: zero,
    net_connect: |_, _, _| {},
    net_send: |_, _| {},
    net_close: |_| {},
    net_udp: |_, _, _, _| {},
});

/// The machine half's host. Once, before anything else.
pub fn install(h: Host) {
    *HOST.get() = h;
}

pub fn write(fd: i32, bytes: &[u8]) {
    (HOST.get().write)(fd, bytes);
}

#[must_use]
pub fn now_ns() -> u64 {
    (HOST.get().now_ns)()
}

#[must_use]
pub fn wall_ns() -> u64 {
    (HOST.get().wall_ns)()
}

pub fn net_connect(id: u32, ip: u32, port: u16) {
    (HOST.get().net_connect)(id, ip, port);
}

pub fn net_send(id: u32, bytes: &[u8]) {
    (HOST.get().net_send)(id, bytes);
}

pub fn net_close(id: u32) {
    (HOST.get().net_close)(id);
}

pub fn net_udp(id: u32, ip: u32, port: u16, bytes: &[u8]) {
    (HOST.get().net_udp)(id, ip, port, bytes);
}

/// Bytes of kernel log kept for `dmesg` (the tail; older text is dropped).
pub const KLOG_CAP: usize = 16 * 1024;

/// The kernel's log: everything [`print`] says, read back by `syslog(2)` (`dmesg`). The ring is `akuma-dmesg`'s,
/// the one both other kernels' consoles keep.
pub static KLOG: Global<akuma_dmesg::Ring<KLOG_CAP>> = Global::new(akuma_dmesg::Ring::new());

/// [`crate::process::TRACE`] bit 1: **quiet**.
///
/// Kernel messages go to the log only, not the console (Linux's `quiet`, or `dmesg -n 1`), unless syscall tracing
/// (bit 0) is on. `syslog(2)`'s console off/on actions flip it.
pub const TRACE_QUIET: u32 = 1 << 1;

struct Klog {
    console: bool,
}

impl Write for Klog {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        KLOG.get().push_bytes(s.as_bytes());
        if self.console {
            write(2, s.as_bytes());
        }
        Ok(())
    }
}

/// Kernel text: into the log, and on the console unless quiet. Formatted straight through, no buffer and no
/// allocation.
pub fn print(args: fmt::Arguments<'_>) {
    let t = *crate::process::TRACE.get();
    let _ = Klog { console: t & TRACE_QUIET == 0 || t & 1 != 0 }.write_fmt(args);
}
