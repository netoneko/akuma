// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! Akuma on unkernel: the wasm64 machine half (proof of concept).
//!
//! The kernel is a wasm module; there is no MMU, no exception level and no interrupt controller. User space is
//! unmodified aarch64 ELF, executed by **kwemu**, a software EL0 CPU that unkernel links into its kernel and that
//! this module links too (`libkwemu.a`). The contract is unkernel's `include/kw_emu.h`, ABI 4: the kernel owns a
//! `struct kw_cpu` and a `struct kw_regs`, calls `kw_run`, gets an event back (syscall, fault, budget, ...), and
//! maintains the user page tables, in RISC-V Sv48 layout, that kwemu walks itself.
//!
//! wasm64 on purpose: Akuma's address vocabulary is `usize` for guest virtual addresses, and a 48-bit aarch64 VA
//! does not fit a 32-bit `usize`. With memory64 `usize` is 64 bits, so the shared crates build unchanged
//! (`docs/reference/subsystems/wasm.md`).
//!
//! Layering, leaf first: [`kw`] the FFI and the one place the CPU storage is touched, [`mem`] guest RAM (linear
//! memory, `phys_base = 0`, handed to `akuma-pmm`), `akuma_mmu::UserAddressSpace` the page tables and user copies,
//! [`process`] the exec and the event loop, [`syscall`] the dispatcher.
#![no_std]
#![cfg(target_arch = "wasm64")]
// `core::arch::wasm64` (`memory_grow`, `unreachable`) is gated behind this feature on the pinned nightly.
#![feature(simd_wasm64)]

extern crate alloc;

pub mod eventfd;
pub mod fs;
pub mod host;
pub mod heap;
pub mod kernel;
pub mod kw;
pub mod mem;
pub mod net;
pub mod pipe;
pub mod poll;
pub mod process;
pub mod procfs;
pub mod rootfs;
pub mod signal;
pub mod syscall;
pub mod tty;

use mem::Global;

/// Largest ELF image the host may hand over.
const IMAGE_MAX: usize = 16 << 20;
/// Largest NUL-separated `argv` + `envp` block the host may hand over.
const ARGS_MAX: usize = 64 << 10;
/// Physical RAM the guest gets, in bytes.
const RAM_BYTES: u64 = 256 << 20;

static IMAGE: Global<[u8; IMAGE_MAX]> = Global::new([0; IMAGE_MAX]);
const INTERP_MAX: usize = 4 << 20;
static INTERP: Global<[u8; INTERP_MAX]> = Global::new([0; INTERP_MAX]);
static ARGS: Global<[u8; ARGS_MAX]> = Global::new([0; ARGS_MAX]);

/// Where an interpreter written by the guest is gathered while a program is being loaded.
#[must_use]
pub fn interp_scratch() -> &'static mut [u8] {
    &mut INTERP.get()[..]
}

/// The image buffer once the boot image has been loaded: `execve` gathers a file written by the guest into it.
#[must_use]
pub fn image_scratch() -> &'static mut [u8] {
    &mut IMAGE.get()[..]
}

/// Where the host writes the ELF image (at most [`IMAGE_MAX`] bytes), or 0 when `len` does not fit.
#[unsafe(no_mangle)]
pub extern "C" fn akuma_image_buf(len: usize) -> usize {
    if len <= IMAGE_MAX { IMAGE.addr() } else { 0 }
}

/// Where the host writes the `argv` then `envp` strings, NUL-terminated each; 0 when `len` does not fit.
#[unsafe(no_mangle)]
pub extern "C" fn akuma_args_buf(len: usize) -> usize {
    if len <= ARGS_MAX { ARGS.addr() } else { 0 }
}

/// Where the host writes the root file system, a ustar archive (at most 48 MiB); 0 when `len` does not fit.
/// Optional: without it the file system is empty.
#[unsafe(no_mangle)]
pub extern "C" fn akuma_rootfs_buf(len: usize) -> usize {
    rootfs::buf(len)
}

/// Bit 0: trace every syscall and fault on the console (`[trace] ...`). Off by default.
#[unsafe(no_mangle)]
pub extern "C" fn akuma_trace(flags: u32) {
    *process::TRACE.get() = flags;
}

/// Boots the machine and loads the image as pid 1: 0, or a negative code (-1 no RAM, -2 ABI mismatch, -3 cannot
/// load). [`akuma_step`] then runs it.
///
/// `argc` of the `args_len` bytes in the args buffer are `argv`; the rest are `envp`.
#[unsafe(no_mangle)]
pub extern "C" fn akuma_start(image_len: usize, args_len: usize, argc: usize) -> i32 {
    heap::init();
    if image_len > IMAGE_MAX || args_len > ARGS_MAX {
        return -3;
    }
    if !mem::init(RAM_BYTES) {
        return -1;
    }
    let image = &IMAGE.get()[..image_len];
    let args = &ARGS.get()[..args_len];
    kernel::start(image, args, argc)
}

static STATUS: Global<i32> = Global::new(0);
static WAKE_AT: Global<f64> = Global::new(-1.0);

/// One scheduling pass.
///
/// 0: pid 1 has exited ([`akuma_status`] says how). 1: more to do, call again. 2: idle until
/// a host event (a socket's data or state, through the `akuma_net_*` exports) or until the host clock reaches
/// [`akuma_wake_at`].
#[unsafe(no_mangle)]
pub extern "C" fn akuma_step() -> i32 {
    match kernel::step() {
        kernel::Step::Done(s) => {
            *STATUS.get() = s;
            0
        }
        kernel::Step::Busy => 1,
        kernel::Step::Idle(at) => {
            *WAKE_AT.get() = at.map_or(-1.0, |t| t as f64);
            2
        }
    }
}

/// Pid 1's exit status after [`akuma_step`] returned 0 (`128 + signal` after a fatal one, -4 after a deadlock).
#[unsafe(no_mangle)]
pub extern "C" fn akuma_status() -> i32 {
    *STATUS.get()
}

/// When [`akuma_step`] returned 2: the host-clock time (ns) the next timer fires, or -1 for none.
#[unsafe(no_mangle)]
pub extern "C" fn akuma_wake_at() -> f64 {
    *WAKE_AT.get()
}

/// A connection's progress: `kind` 1 connected, 2 failed (`arg` an errno), 3 the peer closed.
#[unsafe(no_mangle)]
pub extern "C" fn akuma_net_event(id: u32, kind: u32, arg: u32) {
    net::event(id, kind, arg);
}

/// Where the host writes the next bytes for socket `id`; 0 if the socket is gone.
#[unsafe(no_mangle)]
pub extern "C" fn akuma_net_rx_buf(id: u32) -> usize {
    net::rx_buf(id)
}

/// How many bytes the host may write at [`akuma_net_rx_buf`] now; 0 means full, try again after the next step.
#[unsafe(no_mangle)]
pub extern "C" fn akuma_net_rx_space(id: u32) -> usize {
    net::rx_space(id)
}

/// The host has written `n` bytes (one datagram on a UDP socket).
#[unsafe(no_mangle)]
pub extern "C" fn akuma_net_rx_commit(id: u32, n: usize) {
    net::rx_commit(id, n);
}

/// The source `ip:port` of the datagram about to be committed on a UDP socket.
#[unsafe(no_mangle)]
pub extern "C" fn akuma_net_rx_peer(id: u32, ip: u32, port: u32) {
    net::rx_peer(id, ip, port);
}

/// Makes the console a terminal of `rows` x `cols`, for an interactive host (call before [`akuma_start`]).
///
/// Stdin then reads what the host types through [`akuma_tty_input`], with line editing and echo, and `isatty` holds. 0, or -1 if its
/// buffers cannot be allocated. Without it stdin is end of file and output is passed through unchanged.
#[unsafe(no_mangle)]
pub extern "C" fn akuma_tty_open(rows: u32, cols: u32) -> i32 {
    if tty::open(rows as u16, cols as u16) { 0 } else { -1 }
}

/// Where the host writes typed bytes (at most 4096) before [`akuma_tty_input`].
#[unsafe(no_mangle)]
pub extern "C" fn akuma_tty_in_buf() -> usize {
    tty::in_buf()
}

/// The host typed `n` bytes at [`akuma_tty_in_buf`]: how many the terminal took (offer the rest after a step).
#[unsafe(no_mangle)]
pub extern "C" fn akuma_tty_input(n: usize) -> usize {
    tty::input(n)
}

/// The host's terminal is now `rows` x `cols`.
#[unsafe(no_mangle)]
pub extern "C" fn akuma_tty_resize(rows: u32, cols: u32) {
    tty::resize(rows as u16, cols as u16);
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    host::print(format_args!("akuma panic: {info}\n"));
    core::arch::wasm64::unreachable()
}
