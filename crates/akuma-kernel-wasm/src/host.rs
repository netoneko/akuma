// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! What the JavaScript host provides (imports from the wasm module `env`): the console, two clocks and the network,
//! installed as `akuma_kernel_wasm_core::host::Host` by [`install`].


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

/// Hands the imports to the kernel. Once, before it starts.
pub fn install() {
    akuma_kernel_wasm_core::host::install(akuma_kernel_wasm_core::host::Host {
        // SAFETY (each): the host reads `len` bytes at `ptr` during the call and keeps nothing, or takes plain
        // integers; it never re-enters the module.
        write: |fd, bytes| unsafe { host_write(fd, bytes.as_ptr(), bytes.len()) },
        now_ns: || clock(unsafe { host_now_ns() }),
        wall_ns: || clock(unsafe { host_wall_ns() }),
        net_connect: |id, ip, port| unsafe { host_net_connect(id, ip, u32::from(port)) },
        net_send: |id, bytes| unsafe { host_net_send(id, bytes.as_ptr(), bytes.len()) },
        net_close: |id| unsafe { host_net_close(id) },
        net_udp: |id, ip, port, bytes| unsafe { host_net_udp(id, ip, u32::from(port), bytes.as_ptr(), bytes.len()) },
    });
}

/// A host clock reading (a JS number of nanoseconds) as a count; 0 when the host has none.
fn clock(t: f64) -> u64 {
    if t > 0.0 { t as u64 } else { 0 }
}
