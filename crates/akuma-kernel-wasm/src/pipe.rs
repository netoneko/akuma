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
use crate::process::{State, Wait, gva};
use crate::fs::EMFILE;
use crate::syscall::{EFAULT, EINVAL, neg};

pub const PIPE_SIZE: usize = 4096;
pub const EPIPE: u64 = 32;
pub const SIGPIPE: i32 = 13;

#[derive(Clone, Copy)]
pub struct Pipe {
    used: bool,
    buf: [u8; PIPE_SIZE],
    head: usize,
    len: usize,
    readers: u16,
    writers: u16,
}

impl Pipe {
    pub const EMPTY: Self = Self { used: false, buf: [0; PIPE_SIZE], head: 0, len: 0, readers: 0, writers: 0 };

    #[must_use]
    pub fn can_read(&self) -> bool {
        self.len > 0 || self.writers == 0
    }

    #[must_use]
    pub fn can_write(&self) -> bool {
        self.len < PIPE_SIZE || self.readers == 0
    }

    /// The oldest bytes, contiguous (up to the end of the ring).
    fn readable(&self) -> &[u8] {
        &self.buf[self.head..(self.head + self.len).min(PIPE_SIZE)]
    }

    fn consume(&mut self, n: usize) {
        self.head = (self.head + n) % PIPE_SIZE;
        self.len -= n;
    }

    /// The free space after the newest byte, contiguous.
    fn writable(&mut self) -> &mut [u8] {
        let tail = (self.head + self.len) % PIPE_SIZE;
        let end = if tail >= self.head && self.len < PIPE_SIZE { PIPE_SIZE } else { self.head };
        &mut self.buf[tail..end]
    }

    fn produce(&mut self, n: usize) {
        self.len += n;
    }

    /// What `ppoll` reports for one end of this pipe.
    #[must_use]
    pub fn poll_bits(&self, write: bool, events: i16) -> i16 {
        use crate::net::{POLLERR, POLLHUP, POLLIN, POLLOUT};
        let mut r = 0;
        if write {
            if events & POLLOUT != 0 && self.len < PIPE_SIZE {
                r |= POLLOUT;
            }
            if self.readers == 0 {
                r |= POLLERR;
            }
        } else {
            if events & POLLIN != 0 && self.len > 0 {
                r |= POLLIN;
            }
            if self.writers == 0 {
                r |= POLLHUP;
            }
        }
        r
    }

    pub fn retain(&mut self, write: bool) {
        if write {
            self.writers += 1;
        } else {
            self.readers += 1;
        }
    }

    /// Drops one end; the slot is free once both are gone.
    pub fn release(&mut self, write: bool) {
        if write {
            self.writers = self.writers.saturating_sub(1);
        } else {
            self.readers = self.readers.saturating_sub(1);
        }
        if self.readers == 0 && self.writers == 0 {
            self.used = false;
            self.head = 0;
            self.len = 0;
        }
    }
}

/// `pipe2(fds, flags)`: two descriptors, read end first, written to `fds` as two `i32`.
pub fn pipe2(k: &mut Kernel, fds: u64, flags: u64) -> u64 {
    let cloexec = flags & crate::fs::O_CLOEXEC != 0;
    let Some(id) = k.pipes.iter().position(|p| !p.used) else { return neg(EMFILE) };
    k.pipes[id] = Pipe { used: true, ..Pipe::EMPTY }; // the two `install`s below take the references
    let id8 = id as u8;
    let cur = k.cur;
    let Some(r) = k.install(cur, Fd::Pipe { id: id8, write: false }, 0, cloexec) else {
        k.pipes[id].used = false;
        return neg(EMFILE);
    };
    let Some(w) = k.install(cur, Fd::Pipe { id: id8, write: true }, 0, cloexec) else {
        k.close_fd(cur, r);
        return neg(EMFILE);
    };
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

pub fn read(k: &mut Kernel, id: u8, buf: u64, len: u64) -> u64 {
    let cur = k.cur;
    let pipe = &mut k.pipes[usize::from(id)];
    let p = &mut k.tasks[cur];
    let mut done = 0usize;
    let want = len as usize;
    while done < want {
        let seg = pipe.readable();
        let n = seg.len().min(want - done);
        if n == 0 {
            break;
        }
        if !p.space.copy_out(gva(buf + done as u64), &seg[..n]) {
            return if done > 0 { done as u64 } else { neg(EFAULT) };
        }
        pipe.consume(n);
        crate::kernel::bump();
        done += n;
    }
    if done > 0 || len == 0 || pipe.writers == 0 {
        return done as u64; // data, a zero-length read, or end of file
    }
    p.state = State::Blocked(Wait::PipeRead(id));
    0
}

pub fn write(k: &mut Kernel, id: u8, buf: u64, len: u64) -> u64 {
    let cur = k.cur;
    let pipe = &mut k.pipes[usize::from(id)];
    let p = &mut k.tasks[cur];
    if pipe.readers == 0 {
        p.die(SIGPIPE, format_args!("write to a pipe with no reader"));
        return neg(EPIPE);
    }
    let mut done = 0usize;
    let want = len as usize;
    while done < want {
        let seg = pipe.writable();
        let n = seg.len().min(want - done);
        if n == 0 {
            break;
        }
        if !p.space.copy_in(gva(buf + done as u64), &mut seg[..n]) {
            return if done > 0 { done as u64 } else { neg(EFAULT) };
        }
        pipe.produce(n);
        crate::kernel::bump();
        done += n;
    }
    if done > 0 || len == 0 {
        return done as u64;
    }
    p.state = State::Blocked(Wait::PipeWrite(id));
    0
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
