// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! Pipes: a 4 KiB ring and the two reference counts that decide end of file and broken pipe.
//!
//! A pipe is a fixed slot in a static table (16 of them), so a pipe allocates nothing. `read` and `write` never
//! sleep: a call that cannot make progress marks the process blocked and returns, and the scheduler runs the
//! `SVC` again once the pipe could answer (`crate::kernel`'s restart model). A `write` that fits only in part
//! returns the bytes taken, which is what a blocking `write(2)` on a pipe may do for a large buffer.

use crate::fs::Fd;
use crate::kernel::Kernel;
use crate::process::gva;
use crate::fs::EMFILE;
use akuma_pipes::{PipeId, PipeTable, WriteOutcome};
use akuma_syscalls_poll::readiness::FdState;
use crate::syscall::{EFAULT, EINVAL, neg};

pub const EPIPE: u64 = 32;
pub const SIGPIPE: i32 = 13;
/// Bytes moved between user memory and the pipe per step (a stack buffer, so no allocation).
const CHUNK: usize = 4096;

/// The kernel's pipes: `akuma_pipes`' table, with no waiter tokens (a blocked call restarts when `kernel::bump` says
/// something changed, so there is nothing to register).
pub type Pipes = PipeTable<()>;

/// `pipe2(fds, flags)`: two descriptors, read end first, written to `fds` as two `i32`.
pub fn pipe2(k: &mut Kernel, fds: u64, flags: u64) -> u64 {
    let cloexec = flags & crate::fs::O_CLOEXEC != 0;
    let id = k.pipes.create(); // one reader and one writer already, which the two `install`s below would double
    let cur = k.cur;
    let installed = k.install(cur, Fd::Pipe { id, write: false }, 0, cloexec).and_then(|r| {
        let w = k.install(cur, Fd::Pipe { id, write: true }, 0, cloexec);
        if w.is_none() {
            k.close_fd(cur, r);
        }
        w.map(|w| (r, w))
    });
    // The creation references go: each end is now held by exactly its descriptor.
    let _ = k.pipes.close_read(id);
    let _ = k.pipes.close_write(id);
    let Some((r, w)) = installed else { return neg(EMFILE) };
    let mut out = [0u8; 8];
    out[..4].copy_from_slice(&i32::try_from(r).unwrap_or(-1).to_le_bytes());
    out[4..].copy_from_slice(&i32::try_from(w).unwrap_or(-1).to_le_bytes());
    if k.tasks[cur].space.copy_out(gva(fds), &out) {
        0
    } else {
        k.close_fd(cur, r);
        k.close_fd(cur, w);
        neg(EFAULT)
    }
}

/// `read` on a pipe: what is there; 0 at end of file; blocks (restarts) if empty with a writer left.
pub fn read(k: &mut Kernel, id: PipeId, buf: u64, len: u64) -> u64 {
    let cur = k.cur;
    let mut done = 0usize;
    let want = usize::try_from(len).unwrap_or(usize::MAX);
    let mut chunk = [0u8; CHUNK];
    while done < want {
        let take = (want - done).min(CHUNK);
        let (got, _) = k.pipes.read(id, &mut chunk[..take]);
        if got.bytes == 0 {
            if done == 0 && !got.eof && want > 0 {
                k.block_until_change();
            }
            break;
        }
        if !k.tasks[cur].space.copy_out(gva(buf + done as u64), &chunk[..got.bytes]) {
            // The bytes are gone from the pipe; report what already arrived, or the fault.
            return if done > 0 { done as u64 } else { neg(EFAULT) };
        }
        crate::kernel::bump();
        done += got.bytes;
        if got.bytes < take {
            break;
        }
    }
    done as u64
}

/// `write` on a pipe: what fits (a short count, never data dropped); blocks (restarts) if full; SIGPIPE and `EPIPE`
/// with no reader.
pub fn write(k: &mut Kernel, id: PipeId, buf: u64, len: u64) -> u64 {
    let cur = k.cur;
    let mut done = 0usize;
    let want = usize::try_from(len).unwrap_or(usize::MAX);
    let mut chunk = [0u8; CHUNK];
    while done < want {
        let take = (want - done).min(CHUNK);
        if !k.tasks[cur].space.copy_in(gva(buf + done as u64), &mut chunk[..take]) {
            return if done > 0 { done as u64 } else { neg(EFAULT) };
        }
        match k.pipes.write(id, &chunk[..take]).0 {
            WriteOutcome::Wrote(0) => {
                if done == 0 {
                    k.block_until_change();
                }
                break;
            }
            WriteOutcome::Wrote(n) => {
                crate::kernel::bump();
                done += n;
                if n < take {
                    break;
                }
            }
            WriteOutcome::BrokenPipe | WriteOutcome::NoSuchPipe => {
                k.tasks[cur].die(SIGPIPE, format_args!("write to a pipe with no reader"));
                return neg(EPIPE);
            }
        }
    }
    done as u64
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

/// `dup`, `dup3` and `fcntl(F_DUPFD*)` share this: a copy of `fd` at the lowest free descriptor `>= min`.
pub fn dup(k: &mut Kernel, fd: u64, min: u64, cloexec: bool) -> u64 {
    let cur = k.cur;
    let Some(f) = k.tasks[cur].fds.get(fd as usize).copied() else { return neg(crate::syscall::EBADF) };
    if matches!(f, Fd::Free) {
        return neg(crate::syscall::EBADF);
    }
    if min as usize >= crate::fs::NFD {
        return neg(EINVAL);
    }
    k.install(cur, f, min as usize, cloexec).map_or(neg(EMFILE), |n| n as u64)
}
