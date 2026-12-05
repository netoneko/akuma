// SPDX-License-Identifier: BSD-2-Clause
// Copyright (C) 2026 Akuma contributors
//! The console as a terminal, for an interactive host (a shell under Node, or in a page).
//!
//! It is one `akuma_tty::pty::PtyPair`, the pty engine the other kernels run, with the **host as the master side**:
//! keys the host hands over (`akuma_tty_input`) are master writes, so they go through the N_TTY line discipline
//! (canonical editing, echo, `ICRNL`, `ISIG`); what the guest writes to its console descriptors is a slave write, so it
//! goes through output processing (`ONLCR`) and comes back out of the master to `host_write(1)`, echo included.
//! Termios, the window size and the read decisions (`VMIN`/`VTIME`) are the engine's; this file only connects the
//! ends and keeps the restart-model wait of [`crate::kernel`].
//!
//! Optional: without `akuma_tty_open` the console stays what it was (stdin reads end of file, output goes to the host
//! descriptor unchanged, `TCGETS` is `ENOTTY`), which is what the non-interactive test runs want.
//!
//! One session, one process group: `TIOCGPGRP`, `getpgid` and `getsid` all answer 1 and `TIOCSPGRP`/`setpgid` are
//! accepted and change nothing, so a job-control shell's handshake (`tcgetpgrp() == getpgrp()`) completes. A
//! terminal signal therefore goes to every process ([`Kernel::signal_all`]), and the ones that catch or ignore it
//! (the shell) survive it.

use akuma_primitives::errno::{EAGAIN, EFAULT, EINVAL, ENOTTY, neg_errno};
use akuma_syscalls_poll::readiness::FdState;
use akuma_tty::pty::{MasterRead, PtyPair, SlaveRead, ioctl};
use akuma_tty::{Termios, Winsize};

use crate::host;
use crate::kernel::{self, Kernel};
use crate::mem::Global;
use crate::process::{State, Wait, gva};

/// The host's input buffer: it writes up to this many bytes, then calls `akuma_tty_input`.
pub const IN_MAX: usize = 4096;

static TTY: Global<Option<PtyPair<()>>> = Global::new(None);
static IN_BUF: Global<[u8; IN_MAX]> = Global::new([0; IN_MAX]);

fn tty() -> Option<crate::mem::Mapped<'static, PtyPair<()>>> {
    crate::mem::Guard::try_map(TTY.get(), Option::as_mut).ok()
}

/// Makes the console a terminal of `rows` x `cols`. False if its buffers cannot be allocated.
pub fn open(rows: u16, cols: u16) -> bool {
    if TTY.get().is_none() {
        let Some(mut pair) = PtyPair::try_new() else { return false };
        pair.set_locked(false);
        if pair.slave_open().is_err() {
            return false;
        }
        (pair.fg_pgid, pair.session) = (1, 1);
        *TTY.get() = Some(pair);
    }
    resize(rows, cols);
    true
}

/// Is the console a terminal?
#[must_use]
pub fn attached() -> bool {
    TTY.get().is_some()
}

pub fn resize(rows: u16, cols: u16) {
    if let Some(mut t) = tty() {
        // `SIGWINCH` is ignored by default and handlers are not run, so the change is only what `TIOCGWINSZ` reads.
        let _ = t.set_winsize(Winsize { row: rows, col: cols, xpixel: 0, ypixel: 0 });
    }
}

#[must_use]
pub fn in_buf() -> usize {
    IN_BUF.addr()
}

/// Sends whatever the master has to read (program output, echo) to the host.
fn drain(t: &mut PtyPair<()>) {
    let mut buf = [0u8; 512];
    while let MasterRead::Data(n @ 1..) = t.master_read(&mut buf) {
        host::write(1, &buf[..n]);
    }
}

/// The host typed the first `n` bytes of the input buffer. Returns how many the line discipline took; the host
/// offers the rest again after the next step (a full input queue is backpressure, not loss).
pub fn input(n: usize) -> usize {
    let Some(mut t) = tty() else { return 0 };
    let bytes = &IN_BUF.get()[..n.min(IN_MAX)];
    let Ok(got) = t.master_write(bytes) else { return 0 };
    drain(&mut t);
    kernel::with(|k| {
        for sig in got.signals.iter() {
            k.signal_all(u64::from(sig));
        }
    });
    kernel::bump();
    got.accepted
}

/// `write` to a console descriptor while the console is a terminal.
pub fn write(k: &mut Kernel, buf: u64, len: u64) -> u64 {
    let Some(mut t) = tty() else { return 0 };
    let mut done = 0u64;
    let ok = k.me().space.read_chunks(gva(buf), len, |mut bytes| {
        // The output queue is drained after every piece, so each `slave_write` makes room for the next.
        while !bytes.is_empty() {
            let n = t.slave_write(bytes).unwrap_or(bytes.len());
            drain(&mut t);
            bytes = &bytes[n..];
            done += n as u64;
        }
    });
    if ok || done > 0 { done } else { neg_errno(EFAULT) }
}

/// `read` from a console descriptor `fd` while the console is a terminal: a line (canonical) or what `VMIN`/`VTIME`
/// say (raw); blocks by restart until the host types something.
pub fn read(k: &mut Kernel, fd: u64, buf: u64, len: u64) -> u64 {
    let Some(mut t) = tty() else { return 0 };
    let p = k.me();
    let now = host::now_ns();
    let expired = p.sleep_until != 0 && now >= p.sleep_until;
    let mut tmp = [0u8; 1024];
    let want = (len as usize).min(tmp.len());
    match t.slave_read(&mut tmp[..want], expired) {
        SlaveRead::Data(n) => {
            p.sleep_until = 0;
            kernel::bump(); // room in the input queue: the host may offer what it held back
            if p.space.copy_out(gva(buf), &tmp[..n]) { n as u64 } else { neg_errno(EFAULT) }
        }
        SlaveRead::Hangup => 0,
        SlaveRead::Block { timeout_ds } => {
            if u32::try_from(fd).is_ok_and(|n| p.table().is_nonblock(n)) {
                return neg_errno(EAGAIN);
            }
            let deadline = match timeout_ds {
                Some(ds) => {
                    if p.sleep_until == 0 {
                        p.sleep_until = now.saturating_add(u64::from(ds) * 100_000_000).max(1);
                    }
                    p.sleep_until
                }
                None => 0,
            };
            p.state = State::Blocked(Wait::Event { seen: kernel::generation(), deadline });
            0
        }
    }
}

/// Readiness of a console descriptor, for `ppoll`/`pselect6`.
#[must_use]
pub fn fd_state() -> FdState {
    match tty() {
        Some(t) => {
            let s = t.slave_poll();
            FdState::Pty { can_read: s.readable, can_write: s.writable, hup: s.hup }
        }
        None => FdState::Unmodelled,
    }
}

/// The terminal `ioctl`s on a console descriptor; `ENOTTY` when the console is not a terminal.
pub fn ioctl(k: &mut Kernel, cmd: u64, arg: u64) -> u64 {
    let Some(mut t) = tty() else { return neg_errno(ENOTTY) };
    let p = k.me();
    let put = |p: &mut crate::process::Process, bytes: &[u8]| if p.space.copy_out(gva(arg), bytes) { 0 } else { neg_errno(EFAULT) };
    let Ok(cmd) = u32::try_from(cmd) else { return neg_errno(ENOTTY) };
    match cmd {
        ioctl::TCGETS => put(p, &t.termios().to_wire()),
        ioctl::TCSETS | ioctl::TCSETSW | ioctl::TCSETSF => {
            let mut w = [0u8; Termios::WIRE_LEN];
            if !p.space.copy_in(gva(arg), &mut w) {
                return neg_errno(EFAULT);
            }
            if cmd == ioctl::TCSETSF {
                t.flush(true, false);
            }
            t.set_termios(Termios::from_wire(&w));
            kernel::bump();
            0
        }
        ioctl::TIOCGWINSZ => put(p, &t.winsize.to_wire()),
        ioctl::TIOCSWINSZ => {
            let mut w = [0u8; Winsize::WIRE_LEN];
            if !p.space.copy_in(gva(arg), &mut w) {
                return neg_errno(EFAULT);
            }
            let _ = t.set_winsize(Winsize::from_wire(&w));
            0
        }
        ioctl::FIONREAD => put(p, &(t.input_queued() as u32).to_le_bytes()),
        ioctl::TIOCOUTQ => put(p, &0u32.to_le_bytes()), // output reaches the host at once
        ioctl::TCFLSH => match arg {
            ioctl::TCIFLUSH | ioctl::TCOFLUSH | ioctl::TCIOFLUSH => {
                t.flush(arg != ioctl::TCOFLUSH, arg != ioctl::TCIFLUSH);
                0
            }
            _ => neg_errno(EINVAL),
        },
        ioctl::TIOCGPGRP | ioctl::TIOCGSID => put(p, &1u32.to_le_bytes()),
        ioctl::TIOCSPGRP | ioctl::TIOCSCTTY | ioctl::TIOCNOTTY | ioctl::TCSBRK | ioctl::TCSBRKP | ioctl::TCXONC => 0,
        _ => neg_errno(ENOTTY),
    }
}
