// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! Sockets: AF_INET `SOCK_STREAM` and `SOCK_DGRAM`, bridged to the host.
//!
//! The kernel has no network stack: a socket is a slot (32 of them, 16 KiB of receive buffer each) and the JS host
//! does the real work, so a browser can be the NIC (a WebSocket-to-TCP proxy, or a fake server in the page for tests).
//! The kernel calls the host on `connect`, `send`, `close` and for each UDP datagram (`host::net_*`); the host
//! answers between steps through exports (`akuma_net_event`, `akuma_net_rx_buf`/`_space`/`_commit`) and the kernel
//! wakes whoever waits (`kernel::bump`). A blocked `connect`/`recv`/`ppoll` restarts like every other blocking call
//! (`crate::kernel`): its saved phase is `connect_pending` and `Process::sleep_until`.
//!
//! One address-space fact is pinned: this machine is `10.0.2.15`, the gateway `10.0.2.2`, the resolver `10.0.2.3`
//! (the QEMU user-network numbers), so `getsockname` and `/etc/resolv.conf` have something to say.

use akuma_primitives::addr::VirtAddr;

use crate::fs::Fd;
use crate::host;
use crate::kernel::{self, Kernel};
use crate::mem::Global;
use crate::process::{State, Wait, gva};
use crate::syscall::{EBADF, EFAULT, EINVAL, neg};
use akuma_syscalls_linux::io::IoVec;
use akuma_syscalls_linux::net::MsgHdr;
use akuma_syscalls_net::sockaddr::{self, SockaddrError};
use akuma_syscalls_poll::readiness::FdState;

pub const NSOCK: usize = 32;
pub const RX_SIZE: usize = 16 << 10;
const DGRAM_SLOTS: usize = 4;
const DGRAM_MAX: usize = 1500;

pub const EAGAIN: u64 = 11;
pub const EAFNOSUPPORT: u64 = 97;
pub const EPROTONOSUPPORT: u64 = 93;
pub const EOPNOTSUPP: u64 = 95;
pub const EISCONN: u64 = 106;
pub const ENOTCONN: u64 = 107;
pub const EINPROGRESS: u64 = 115;
pub const EALREADY: u64 = 114;
pub const ECONNREFUSED: u64 = 111;
pub const EPIPE: u64 = 32;
pub const ENOTSOCK: u64 = 88;
pub const EDESTADDRREQ: u64 = 89;

const AF_INET: u64 = 2;
const SOCK_STREAM: u64 = 1;
const SOCK_DGRAM: u64 = 2;
const SOCK_NONBLOCK: u64 = 0o4000;
const SOCK_CLOEXEC: u64 = 0o2000000;

/// `host event` kinds for `akuma_net_event`.
pub const EV_CONNECTED: u32 = 1;
pub const EV_ERROR: u32 = 2;
pub const EV_EOF: u32 = 3;


#[derive(Clone, Copy, PartialEq, Eq)]
enum Conn {
    Unconnected,
    Connecting,
    Connected,
}

#[derive(Clone, Copy)]
struct Dgram {
    len: u16,
    ip: [u8; 4],
    port: u16,
    data: [u8; DGRAM_MAX],
}

#[allow(clippy::struct_excessive_bools)] // independent flags of one socket, each read on its own
pub struct Socket {
    used: bool,
    dgram: bool,
    state: Conn,
    nonblock: bool,
    /// A blocking `connect` is under way (the restarted call returns its result).
    connect_pending: bool,
    /// The peer closed its end: reads drain the buffer, then return 0.
    eof: bool,
    /// A pending error (`SO_ERROR`), an errno or 0.
    error: u64,
    refs: u16,
    peer_ip: [u8; 4],
    peer_port: u16,
    local_port: u16,
    rx: [u8; RX_SIZE],
    head: usize,
    len: usize,
    dgs: [Dgram; DGRAM_SLOTS],
    dg_head: usize,
    dg_count: usize,
}

const DG_FREE: Dgram = Dgram { len: 0, ip: [0; 4], port: 0, data: [0; DGRAM_MAX] };

impl Socket {
    const FREE: Self = Self {
        used: false,
        dgram: false,
        state: Conn::Unconnected,
        nonblock: false,
        connect_pending: false,
        eof: false,
        error: 0,
        refs: 0,
        peer_ip: [0; 4],
        peer_port: 0,
        local_port: 0,
        rx: [0; RX_SIZE],
        head: 0,
        len: 0,
        dgs: [DG_FREE; DGRAM_SLOTS],
        dg_head: 0,
        dg_count: 0,
    };

    fn readable(&self) -> bool {
        if self.dgram { self.dg_count > 0 || self.error != 0 } else { self.len > 0 || self.eof || self.error != 0 }
    }
}

static SOCKETS: Global<[Socket; NSOCK]> = Global::new([Socket::FREE; NSOCK]);
static NEXT_PORT: Global<u16> = Global::new(49152);

fn sock(id: u8) -> &'static mut Socket {
    &mut SOCKETS.get()[usize::from(id)]
}

// ---- the host's side ----

/// The host reports a connection's progress: `EV_CONNECTED`, `EV_ERROR` (with an errno), `EV_EOF`.
pub fn event(id: u32, kind: u32, arg: u32) {
    let Some(s) = SOCKETS.get().get_mut(id as usize) else { return };
    if !s.used {
        return;
    }
    match kind {
        EV_CONNECTED => {
            if s.state == Conn::Connecting {
                s.state = Conn::Connected;
            }
        }
        EV_ERROR => {
            s.error = u64::from(arg);
            s.state = Conn::Unconnected;
            s.eof = true;
        }
        EV_EOF => s.eof = true,
        _ => return,
    }
    kernel::bump();
}

/// Where the host writes the next bytes (a stream's ring tail, contiguous; a datagram's staging area).
#[must_use]
pub fn rx_buf(id: u32) -> usize {
    let Some(s) = SOCKETS.get().get_mut(id as usize) else { return 0 };
    if !s.used {
        return 0;
    }
    if s.dgram {
        s.dgs[(s.dg_head + s.dg_count) % DGRAM_SLOTS].data.as_ptr() as usize
    } else {
        let tail = (s.head + s.len) % RX_SIZE;
        s.rx[tail..].as_ptr() as usize
    }
}

/// How many bytes the host may write at `rx_buf` now (0: full, retry later).
#[must_use]
pub fn rx_space(id: u32) -> usize {
    let Some(s) = SOCKETS.get().get(id as usize) else { return 0 };
    if !s.used {
        return 0;
    }
    if s.dgram {
        if s.dg_count < DGRAM_SLOTS { DGRAM_MAX } else { 0 }
    } else if s.len == RX_SIZE {
        0
    } else {
        let tail = (s.head + s.len) % RX_SIZE;
        // Contiguous up to the end of the ring or up to the head.
        if tail >= s.head { RX_SIZE - tail } else { s.head - tail }
    }
}

/// The host has written `n` bytes at `rx_buf` (a datagram, with `ip:port` its source: set by `akuma_net_peer`).
pub fn rx_commit(id: u32, n: usize) {
    let Some(s) = SOCKETS.get().get_mut(id as usize) else { return };
    if !s.used {
        return;
    }
    if s.dgram {
        if s.dg_count < DGRAM_SLOTS && n <= DGRAM_MAX {
            let slot = (s.dg_head + s.dg_count) % DGRAM_SLOTS;
            s.dgs[slot].len = n as u16;
            s.dg_count += 1;
        }
    } else {
        s.len = (s.len + n.min(rx_space(id))).min(RX_SIZE);
    }
    kernel::bump();
}

/// Sets the source of the datagram the host is about to commit.
pub fn rx_peer(id: u32, ip: u32, port: u32) {
    let Some(s) = SOCKETS.get().get_mut(id as usize) else { return };
    if s.used && s.dgram && s.dg_count < DGRAM_SLOTS {
        let slot = (s.dg_head + s.dg_count) % DGRAM_SLOTS;
        s.dgs[slot].ip = ip.to_be_bytes();
        s.dgs[slot].port = port as u16;
    }
}

/// Sockets in use: while there are any, an idle machine may be waiting for the host.
#[must_use]
pub fn open_sockets() -> usize {
    SOCKETS.get().iter().filter(|s| s.used).count()
}

// ---- descriptors ----

pub fn retain(id: u8) {
    let s = sock(id);
    s.refs = s.refs.saturating_add(1);
}

pub fn release(id: u8) {
    let s = sock(id);
    s.refs = s.refs.saturating_sub(1);
    if s.refs == 0 && s.used {
        host::net_close(u32::from(id));
        *s = Socket::FREE;
        kernel::bump();
    }
}

/// What the readiness map needs to know about socket `id`. A stream that is not connected and not connecting is
/// `dead` (it reports `POLLHUP` and nothing else); `peer_closed` is the host's end-of-file.
#[must_use]
pub fn fd_state(id: u8) -> FdState {
    let s = sock(id);
    if s.dgram {
        FdState::Udp { can_recv: s.readable(), can_send: true }
    } else {
        FdState::Tcp { dead: s.state == Conn::Unconnected, can_recv: s.len > 0 || s.eof, can_send: s.state == Conn::Connected, peer_closed: s.eof }
    }
}

fn this_fd(k: &mut Kernel, fd: u64) -> Result<u8, u64> {
    match k.me().fds.get(fd as usize) {
        Some(Fd::Socket { id }) => Ok(*id),
        Some(Fd::Free) | None => Err(EBADF),
        Some(_) => Err(ENOTSOCK),
    }
}

fn block(k: &mut Kernel, deadline: u64) {
    k.me().state = State::Blocked(Wait::Event { seen: kernel::generation(), deadline });
}

// ---- syscalls ----

pub fn socket(k: &mut Kernel, domain: u64, ty: u64, proto: u64) -> u64 {
    if domain != AF_INET {
        return neg(EAFNOSUPPORT);
    }
    let kind = ty & 0xf;
    if (kind != SOCK_STREAM && kind != SOCK_DGRAM) || proto > 17 {
        return neg(EPROTONOSUPPORT);
    }
    let Some(id) = SOCKETS.get().iter().position(|s| !s.used) else { return neg(crate::fs::EMFILE) };
    *sock(id as u8) = Socket { used: true, dgram: kind == SOCK_DGRAM, nonblock: ty & SOCK_NONBLOCK != 0, ..Socket::FREE };
    let cur = k.cur;
    if let Some(n) = k.install(cur, Fd::Socket { id: id as u8 }, 0, ty & SOCK_CLOEXEC != 0) {
        n as u64
    } else {
        *sock(id as u8) = Socket::FREE;
        neg(crate::fs::EMFILE)
    }
}

/// Reads a `sockaddr_in` at `at`: `(ip, port)`. The wire format is `akuma_syscalls_net::sockaddr`'s.
fn read_addr(k: &mut Kernel, at: VirtAddr, len: u64) -> Result<([u8; 4], u16), u64> {
    let mut raw = [0u8; sockaddr::SOCKADDR_IN_LEN];
    if len < raw.len() as u64 {
        return Err(EINVAL);
    }
    if !k.me().space.copy_in(at, &mut raw) {
        return Err(EFAULT);
    }
    sockaddr::decode_sockaddr_in(len, &raw).map_err(|e| match e {
        SockaddrError::TooShort => EINVAL,
        SockaddrError::NotInet => EAFNOSUPPORT,
    })
}

/// The `(sockaddr, socklen_t *)` pair of a call that returns an address; `None` if the caller wants none.
fn addr_out(at: VirtAddr, len_at: VirtAddr) -> Option<(VirtAddr, VirtAddr)> {
    (at.get() != 0 && len_at.get() != 0).then_some((at, len_at))
}

fn write_addr(k: &mut Kernel, out: Option<(VirtAddr, VirtAddr)>, ip: [u8; 4], port: u16) -> u64 {
    let Some((at, len_ptr)) = out else { return 0 };
    let raw = sockaddr::encode_sockaddr_in(ip, port);
    let p = k.me();
    let Some(cap) = p.space.get_u64(len_ptr).map(|w| w & 0xffff_ffff) else { return neg(EFAULT) };
    let n = usize::try_from(cap).unwrap_or(usize::MAX).min(raw.len());
    if !p.space.copy_out(at, &raw[..n]) || !p.space.copy_out(len_ptr, &(raw.len() as u32).to_ne_bytes()) {
        return neg(EFAULT);
    }
    0
}

pub fn connect(k: &mut Kernel, fd: u64, addr: VirtAddr, len: u64) -> u64 {
    let id = match this_fd(k, fd) {
        Ok(i) => i,
        Err(e) => return neg(e),
    };
    let s = sock(id);
    if s.connect_pending {
        // The restart of a blocking connect.
        if s.state == Conn::Connected {
            s.connect_pending = false;
            return 0;
        }
        if s.error != 0 {
            s.connect_pending = false;
            return neg(core::mem::take(&mut s.error));
        }
        block(k, 0);
        return 0;
    }
    let (ip, port) = match read_addr(k, addr, len) {
        Ok(v) => v,
        Err(e) => return neg(e),
    };
    if s.dgram {
        s.peer_ip = ip;
        s.peer_port = port;
        s.state = Conn::Connected;
        return 0;
    }
    match s.state {
        Conn::Connected => return neg(EISCONN),
        Conn::Connecting => return neg(EALREADY),
        Conn::Unconnected => {}
    }
    s.peer_ip = ip;
    s.peer_port = port;
    s.state = Conn::Connecting;
    s.error = 0;
    s.eof = false;
    host::net_connect(u32::from(id), u32::from_be_bytes(ip), port);
    if s.nonblock {
        return neg(EINPROGRESS);
    }
    s.connect_pending = true;
    block(k, 0);
    0
}

pub fn bind(k: &mut Kernel, fd: u64, addr: VirtAddr, len: u64) -> u64 {
    let id = match this_fd(k, fd) {
        Ok(i) => i,
        Err(e) => return neg(e),
    };
    match read_addr(k, addr, len) {
        Ok((_, port)) => {
            sock(id).local_port = port;
            0
        }
        Err(e) => neg(e),
    }
}

fn ephemeral(id: u8) -> u16 {
    let s = sock(id);
    if s.local_port == 0 {
        let p = NEXT_PORT.get();
        s.local_port = *p;
        *p = if *p >= 65000 { 49152 } else { *p + 1 };
    }
    s.local_port
}

pub fn getsockname(k: &mut Kernel, fd: u64, addr: VirtAddr, len: VirtAddr) -> u64 {
    match this_fd(k, fd) {
        Ok(id) => write_addr(k, addr_out(addr, len), [10, 0, 2, 15], ephemeral(id)),
        Err(e) => neg(e),
    }
}

pub fn getpeername(k: &mut Kernel, fd: u64, addr: VirtAddr, len: VirtAddr) -> u64 {
    match this_fd(k, fd) {
        Ok(id) => {
            let s = sock(id);
            if s.state != Conn::Connected {
                return neg(ENOTCONN);
            }
            write_addr(k, addr_out(addr, len), s.peer_ip, s.peer_port)
        }
        Err(e) => neg(e),
    }
}

/// `sendto`/`send`/`write`: `dest` is a `sockaddr_in` for a datagram socket that is not connected.
pub fn send(k: &mut Kernel, fd: u64, buf: u64, len: u64, dest: u64, dlen: u64) -> u64 {
    let id = match this_fd(k, fd) {
        Ok(i) => i,
        Err(e) => return neg(e),
    };
    let s = sock(id);
    let mut chunk = [0u8; DGRAM_MAX];
    if s.dgram {
        let (ip, port) = if dest != 0 {
            match read_addr(k, gva(dest), dlen) {
                Ok(v) => v,
                Err(e) => return neg(e),
            }
        } else if s.state == Conn::Connected {
            (s.peer_ip, s.peer_port)
        } else {
            return neg(EDESTADDRREQ);
        };
        let n = (len as usize).min(DGRAM_MAX);
        if !k.me().space.copy_in(gva(buf), &mut chunk[..n]) {
            return neg(EFAULT);
        }
        ephemeral(id);
        host::net_udp(u32::from(id), u32::from_be_bytes(ip), port, &chunk[..n]);
        return n as u64;
    }
    if s.state != Conn::Connected {
        return neg(if s.error != 0 || s.eof { EPIPE } else { ENOTCONN });
    }
    if s.eof && s.error != 0 {
        return neg(core::mem::take(&mut s.error));
    }
    let mut done = 0u64;
    while done < len {
        let n = ((len - done) as usize).min(chunk.len());
        if !k.me().space.copy_in(gva(buf + done), &mut chunk[..n]) {
            return if done > 0 { done } else { neg(EFAULT) };
        }
        host::net_send(u32::from(id), &chunk[..n]);
        done += n as u64;
    }
    done
}

/// `recvfrom`/`recv`/`read`: `from`, `fromlen` (user pointers, 0 if unwanted) receive a datagram's source.
pub fn recv(k: &mut Kernel, fd: u64, buf: u64, len: u64, from: u64, fromlen: u64) -> u64 {
    let id = match this_fd(k, fd) {
        Ok(i) => i,
        Err(e) => return neg(e),
    };
    let s = sock(id);
    if s.dgram {
        if s.dg_count > 0 {
            let d = s.dgs[s.dg_head];
            let n = usize::from(d.len).min(len as usize);
            if !k.me().space.copy_out(gva(buf), &d.data[..n]) {
                return neg(EFAULT);
            }
            s.dg_head = (s.dg_head + 1) % DGRAM_SLOTS;
            s.dg_count -= 1;
            kernel::bump();
            let _ = write_addr(k, addr_out(gva(from), gva(fromlen)), d.ip, d.port);
            return n as u64;
        }
        if s.error != 0 {
            return neg(core::mem::take(&mut s.error));
        }
    } else {
        if s.len > 0 {
            let mut done = 0usize;
            while done < len as usize && s.len > 0 {
                let seg_end = (s.head + s.len).min(RX_SIZE);
                let n = (seg_end - s.head).min(len as usize - done);
                if !k.me().space.copy_out(gva(buf + done as u64), &s.rx[s.head..s.head + n]) {
                    return if done > 0 { done as u64 } else { neg(EFAULT) };
                }
                s.head = (s.head + n) % RX_SIZE;
                s.len -= n;
                done += n;
            }
            kernel::bump(); // the host may have more to deliver now
            return done as u64;
        }
        if s.eof {
            return if s.error != 0 { neg(core::mem::take(&mut s.error)) } else { 0 };
        }
        if s.state == Conn::Unconnected {
            return neg(ENOTCONN);
        }
    }
    if s.nonblock {
        return neg(EAGAIN);
    }
    block(k, 0);
    0
}

pub fn shutdown(k: &mut Kernel, fd: u64, how: u64) -> u64 {
    match this_fd(k, fd) {
        Ok(id) => {
            if how == 2 {
                host::net_close(u32::from(id));
            }
            0
        }
        Err(e) => neg(e),
    }
}

pub fn setsockopt(k: &mut Kernel, fd: u64) -> u64 {
    this_fd(k, fd).map_or_else(neg, |_| 0)
}

pub fn getsockopt(k: &mut Kernel, fd: u64, level: u64, name: u64, out: u64, outlen: u64) -> u64 {
    const SOL_SOCKET: u64 = 1;
    const SO_TYPE: u64 = 3;
    const SO_ERROR: u64 = 4;
    let id = match this_fd(k, fd) {
        Ok(i) => i,
        Err(e) => return neg(e),
    };
    let s = sock(id);
    let val: u32 = if level == SOL_SOCKET && name == SO_ERROR {
        core::mem::take(&mut s.error) as u32
    } else if level == SOL_SOCKET && name == SO_TYPE {
        if s.dgram { 2 } else { 1 }
    } else {
        0
    };
    if out != 0 && outlen != 0 {
        let p = k.me();
        if !p.space.copy_out(gva(out), &val.to_ne_bytes()) || !p.space.copy_out(gva(outlen), &4u32.to_ne_bytes()) {
            return neg(EFAULT);
        }
    }
    0
}

/// `ioctl` on a socket: `FIONBIO` and `FIONREAD`. `None`: not ours.
pub fn ioctl(k: &mut Kernel, id: u8, cmd: u64, arg: u64) -> Option<u64> {
    const FIONREAD: u64 = 0x541b;
    const FIONBIO: u64 = 0x5421;
    match cmd {
        FIONBIO => {
            let mut b = [0u8; 4];
            if !k.me().space.copy_in(gva(arg), &mut b) {
                return Some(neg(EFAULT));
            }
            sock(id).nonblock = u32::from_ne_bytes(b) != 0;
            Some(0)
        }
        FIONREAD => {
            let n = u32::try_from(sock(id).len).unwrap_or(0);
            Some(if k.me().space.copy_out(gva(arg), &n.to_ne_bytes()) { 0 } else { neg(EFAULT) })
        }
        _ => None,
    }
}

pub fn set_nonblock(id: u8, on: bool) {
    sock(id).nonblock = on;
}

#[must_use]
pub fn is_nonblock(id: u8) -> bool {
    sock(id).nonblock
}

/// Reads the `msghdr` at `msg`.
fn read_msghdr(k: &mut Kernel, msg: u64) -> Option<MsgHdr> {
    let mut h = MsgHdr::default();
    k.me().space.copy_in(gva(msg), akuma_pod::bytes_of_mut(&mut h)).then_some(h)
}

/// The `i`th `iovec` of a message.
fn read_iov(k: &mut Kernel, h: &MsgHdr, i: u64) -> Option<IoVec> {
    let mut v = IoVec::default();
    k.me().space.copy_in(gva(h.msg_iov + 16 * i), akuma_pod::bytes_of_mut(&mut v)).then_some(v)
}

/// The first non-empty `iovec` of a message (`(0, 0)` if there is none).
fn first_iov(k: &mut Kernel, h: &MsgHdr) -> Option<(u64, u64)> {
    for i in 0..u64::from(h.msg_iovlen).min(16) {
        let v = read_iov(k, h, i)?;
        if v.iov_len > 0 {
            return Some((v.iov_base, v.iov_len as u64));
        }
    }
    Some((0, 0))
}

/// `sendmsg`: a stream sends every iovec in turn; a datagram socket sends the first (one datagram per call).
pub fn sendmsg(k: &mut Kernel, fd: u64, msg: u64) -> u64 {
    let id = match this_fd(k, fd) {
        Ok(i) => i,
        Err(e) => return neg(e),
    };
    let Some(h) = read_msghdr(k, msg) else { return neg(EFAULT) };
    if sock(id).dgram {
        return match first_iov(k, &h) {
            Some((base, len)) => send(k, fd, base, len, h.msg_name, u64::from(h.msg_namelen)),
            None => neg(EFAULT),
        };
    }
    let mut total = 0u64;
    for i in 0..u64::from(h.msg_iovlen).min(16) {
        let Some(v) = read_iov(k, &h, i) else { return if total > 0 { total } else { neg(EFAULT) } };
        if v.iov_len == 0 {
            continue;
        }
        let r = send(k, fd, v.iov_base, v.iov_len as u64, 0, 0);
        if r.cast_signed() < 0 {
            return if total > 0 { total } else { r };
        }
        total += r;
    }
    total
}

/// `recvmsg`: reads into the first non-empty iovec (a short read is legal on a stream); `msg_name` gets a datagram's
/// source, `msg_controllen` and `msg_flags` read 0.
pub fn recvmsg(k: &mut Kernel, fd: u64, msg: u64) -> u64 {
    let Some(mut h) = read_msghdr(k, msg) else { return neg(EFAULT) };
    let Some((base, len)) = first_iov(k, &h) else { return neg(EFAULT) };
    // `msg_namelen` is a value-result `u32` at offset 8, which is what `write_addr` updates.
    let r = recv(k, fd, base, len, h.msg_name, if h.msg_name == 0 { 0 } else { msg + 8 });
    if r.cast_signed() >= 0 && !matches!(k.me().state, State::Blocked(_)) {
        if h.msg_name == 0 {
            h.msg_namelen = 0;
        }
        h.msg_controllen = 0;
        h.msg_flags = 0;
        let _ = k.me().space.copy_out(gva(msg), akuma_pod::bytes_of(&h));
    }
    r
}
