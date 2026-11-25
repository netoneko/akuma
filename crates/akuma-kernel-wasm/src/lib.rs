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
//! Layering, leaf first: [`kw`] the FFI and the one place the CPU storage is touched, [`mem`] the physical frames
//! (linear memory, `phys_base = 0`), [`sv48`] the page tables and user copies, [`process`] the exec and the event
//! loop, [`syscall`] the dispatcher.
#![no_std]
#![cfg(target_arch = "wasm64")]
// `core::arch::wasm64` (`memory_grow`, `unreachable`) is gated behind this feature on the pinned nightly.
#![feature(simd_wasm64)]

pub mod fs;
pub mod host;
pub mod kernel;
pub mod kw;
pub mod mem;
pub mod pipe;
pub mod process;
pub mod rootfs;
pub mod sv48;
pub mod syscall;
pub mod tmpfs;

use mem::Global;

/// Largest ELF image the host may hand over.
const IMAGE_MAX: usize = 16 << 20;
/// Largest NUL-separated `argv` + `envp` block the host may hand over.
const ARGS_MAX: usize = 64 << 10;
/// Physical RAM the guest gets, in bytes.
const RAM_BYTES: u64 = 256 << 20;

static IMAGE: Global<[u8; IMAGE_MAX]> = Global::new([0; IMAGE_MAX]);
static ARGS: Global<[u8; ARGS_MAX]> = Global::new([0; ARGS_MAX]);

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

/// Where the host writes the root file system, a ustar archive (at most 32 MiB); 0 when `len` does not fit.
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

/// Boots the machine, runs the image to its exit and returns the exit status (`128 + signal` on a fatal trap;
/// negative on a boot failure: -1 no RAM, -2 ABI mismatch, -3 cannot load).
///
/// `argc` of the `args_len` bytes in the args buffer are `argv`; the rest are `envp`.
#[unsafe(no_mangle)]
pub extern "C" fn akuma_run(image_len: usize, args_len: usize, argc: usize) -> i32 {
    if image_len > IMAGE_MAX || args_len > ARGS_MAX {
        return -3;
    }
    if !mem::init(RAM_BYTES) {
        return -1;
    }
    let image = &IMAGE.get()[..image_len];
    let args = &ARGS.get()[..args_len];
    kernel::boot(image, args, argc)
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    host::print(format_args!("akuma panic: {info}\n"));
    core::arch::wasm64::unreachable()
}
