// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! Pipe syscalls over `akuma_pipes`. A blocked call restarts when the pipe changes.

use akuma_primitives::errno::{EFAULT, EMFILE, EPIPE, neg_errno};
use crate::fs::Fd;
use crate::kernel::Kernel;
use crate::process::gva;
use akuma_pipes::{PipeId, PipeTable, WriteOutcome};
use akuma_syscalls_poll::readiness::FdState;
use akuma_user_walk::transfer_chunks;

pub const SIGPIPE: i32 = 13;
/// Bytes moved between user memory and the pipe per step (a stack buffer, so no allocation).
const CHUNK: usize = 4096;

/// The kernel's pipes: `akuma_pipes`' table, with no waiter tokens (a blocked call restarts when `kernel::bump` says
/// something changed, so there is nothing to register).
pub type Pipes = PipeTable<()>;

/// `pipe2(fds, flags)`: two descriptors, read end first, written to `fds` as two `i32`.
pub fn pipe2(k: &mut Kernel, fds: u64, flags: u64) -> u64 {
    let cloexec = flags & u64::from(akuma_syscalls_linux::flags::open::O_CLOEXEC) != 0;
    if k.me().names.len() > crate::fs::NFD - 2 {
        return neg_errno(EMFILE);
    }
    // Creation already holds one reference for each of these descriptors.
    let id = k.pipes.create();
    let cur = k.cur;
    let p = k.me();
    let r = p.install(Fd::Pipe { id, write: false }, 0, cloexec).expect("two free descriptors");
    let w = p.install(Fd::Pipe { id, write: true }, 0, cloexec).expect("two free descriptors");
    let out = [i32::try_from(r).unwrap_or(-1), i32::try_from(w).unwrap_or(-1)];
    if k.tasks[cur].space.copy_out(gva(fds), akuma_pod::bytes_of(&out)) {
        0
    } else {
        k.close_fd(cur, r);
        k.close_fd(cur, w);
        neg_errno(EFAULT)
    }
}

/// `read` on a pipe: what is there; 0 at end of file; blocks (restarts) if empty with a writer left.
pub fn read(k: &mut Kernel, id: PipeId, buf: u64, len: u64) -> u64 {
    transfer_chunks(len, &mut [0; CHUNK], |done, chunk| {
        let (got, _) = k.pipes.read(id, chunk);
        if got.bytes == 0 {
            if done == 0 && !got.eof {
                k.block_until_change();
            }
            return Ok(0);
        }
        if !k.me().space.copy_out(gva(buf + done), &chunk[..got.bytes]) {
            return Err(EFAULT);
        }
        crate::kernel::bump();
        Ok(got.bytes)
    }).unwrap_or_else(neg_errno)
}

/// A full pipe blocks only before the first byte. Losing its reader raises SIGPIPE.
pub fn write(k: &mut Kernel, id: PipeId, buf: u64, len: u64) -> u64 {
    transfer_chunks(len, &mut [0; CHUNK], |done, chunk| {
        if !k.me().space.copy_in(gva(buf + done), chunk) {
            return Err(EFAULT);
        }
        match k.pipes.write(id, chunk).0 {
            WriteOutcome::Wrote(0) if done == 0 => {
                k.block_until_change();
                Ok(0)
            }
            WriteOutcome::Wrote(n) => {
                if n != 0 {
                    crate::kernel::bump();
                }
                Ok(n)
            }
            WriteOutcome::BrokenPipe | WriteOutcome::NoSuchPipe => {
                let cur = k.cur;
                crate::signal::post(k, cur, SIGPIPE as u64, true);
                Err(EPIPE)
            }
        }
    }).unwrap_or_else(neg_errno)
}

/// What the readiness map needs to know about one end of pipe `id`.
#[must_use]
pub fn fd_state(pipes: &Pipes, id: PipeId, write: bool) -> FdState {
    if write {
        FdState::PipeWrite { can_write: pipes.writable(id) }
    } else {
        let hup = pipes.counts(id).is_none_or(|(_, writers)| writers == 0);
        FdState::PipeRead { can_read: pipes.buffered(id) > 0, hup }
    }
}
