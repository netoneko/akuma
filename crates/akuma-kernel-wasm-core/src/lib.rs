// SPDX-License-Identifier: BSD-2-Clause
// Copyright (C) 2026 Akuma contributors
//! A whole small Akuma kernel for a software EL0 CPU, without its machine.
//!
//! Everything a Linux aarch64 program sees of the kernel is here: the process table and its round-robin scheduler,
//! `fork` / `execve` / `wait4`, the syscall dispatcher, files over `akuma-rootfs`, pipes, eventfds, AF_INET sockets
//! whose NIC is the host, `ppoll`/`pselect6`, signals delivered to handlers, the console as a terminal, `/proc`.
//! **Blocking is a restart**: there are no kernel stacks; a call that cannot finish rewinds the user `pc` onto its
//! `SVC` and runs again when the scheduler wakes the process ([`kernel`]).
//!
//! What it does not have is a machine. The CPU arrives as a [`machine::Cpu`] (run a slice, switch page tables), the
//! clocks, console and network as a [`host::Host`] table; guest RAM is whatever `akuma-pmm` was given. Akuma's wasm64
//! kernel (`akuma-kernel-wasm`) supplies all three from unkernel's kwemu and the JavaScript host, and is otherwise
//! only its exports (`docs/reference/subsystems/wasm.md`). Split out of it 2026-11-26.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod eventfd;
pub mod fs;
pub mod futex;
pub mod host;
pub mod kernel;
pub mod machine;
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
pub const IMAGE_MAX: usize = 16 << 20;
/// Largest NUL-separated `argv` + `envp` block the host may hand over.
pub const ARGS_MAX: usize = 64 << 10;
const INTERP_MAX: usize = 4 << 20;

static IMAGE: Global<[u8; IMAGE_MAX]> = Global::new([0; IMAGE_MAX]);
static INTERP: Global<[u8; INTERP_MAX]> = Global::new([0; INTERP_MAX]);
static ARGS: Global<[u8; ARGS_MAX]> = Global::new([0; ARGS_MAX]);

/// Where an interpreter written by the guest is gathered while a program is being loaded.
pub(crate) fn interp_scratch() -> mem::Guard<'static, [u8; INTERP_MAX]> {
    INTERP.get()
}

/// The image buffer once the boot image has been loaded: `execve` gathers a file written by the guest into it.
pub(crate) fn image_scratch() -> mem::Guard<'static, [u8; IMAGE_MAX]> {
    IMAGE.get()
}

/// Where the host writes the boot ELF image, or 0 when `len` does not fit.
#[must_use]
pub fn image_buf(len: usize) -> usize {
    if len <= IMAGE_MAX { IMAGE.addr() } else { 0 }
}

/// Where the host writes the `argv` then `envp` strings, NUL-terminated each; 0 when `len` does not fit.
#[must_use]
pub fn args_buf(len: usize) -> usize {
    if len <= ARGS_MAX { ARGS.addr() } else { 0 }
}

/// Boots the machine on `cpu` and loads the image the host wrote as pid 1: 0, or -3 when it cannot be loaded (bad
/// lengths, arguments or image) and -1 when there is no memory. [`kernel::step`] then runs it.
#[must_use]
pub fn start(cpu: &'static mut dyn machine::Cpu, image_len: usize, args_len: usize, argc: usize) -> i32 {
    if image_len > IMAGE_MAX || args_len > ARGS_MAX {
        return -3;
    }
    kernel::start(cpu, &IMAGE.get()[..image_len], &ARGS.get()[..args_len], argc)
}
