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
