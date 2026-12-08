// SPDX-License-Identifier: BSD-2-Clause
// Copyright (C) 2026 Akuma contributors
//! Sockets: AF_INET `SOCK_STREAM` and `SOCK_DGRAM`, bridged to the host.
//!
//! The kernel has no network stack: a socket is a slot (32 of them, 16 KiB of receive buffer each) and the JS host
//! does the real work, so a browser can be the NIC (a WebSocket-to-TCP proxy, or a fake server in the page for tests).
//! The kernel calls the host on `connect`, `send`, `close` and for each UDP datagram (`host::net_*`); the host
//! answers between steps through exports (`akuma_net_event`, `akuma_net_rx_buf`/`_space`/`_commit`) and the kernel
//! wakes whoever waits (`kernel::bump`). A blocked `connect`/`recv`/`ppoll` restarts like every other blocking call
//! (`crate::kernel`): a blocking connect saves its phase in `connect_pending`.
//!
//! One address-space fact is pinned: this machine is `10.0.2.15`, the gateway `10.0.2.2`, the resolver `10.0.2.3`
//! (the QEMU user-network numbers), so `getsockname` and `/etc/resolv.conf` have something to say.

use akuma_primitives::errno::{
    EAFNOSUPPORT, EAGAIN, EALREADY, EBADF, EDESTADDRREQ, EFAULT, EINPROGRESS, EINVAL, EISCONN, EMFILE,
    ENOTCONN, ENOTSOCK, EPIPE, EPROTONOSUPPORT, neg_errno,
};
use akuma_net::socket::{SocketAddrV4, alloc_ephemeral_port, socket_const::{AF_INET, SOCK_DGRAM, SOCK_STREAM}};
use akuma_net::socket_table::SocketTable;
use akuma_syscalls_linux::flags::open::{O_CLOEXEC, O_NONBLOCK};
use akuma_primitives::addr::VirtAddr;

use crate::fs::Fd;
use crate::host;
use crate::kernel::{self, Kernel};
use crate::mem::Global;
use crate::process::{State, gva};
use akuma_syscalls_linux::io::IoVec;
use akuma_syscalls_linux::net::MsgHdr;
use akuma_syscalls_net::sockaddr::{self, SockaddrError};
use akuma_syscalls_poll::readiness::FdState;

pub const NSOCK: usize = 32;
pub const RX_SIZE: usize = 16 << 10;
const DGRAM_SLOTS: usize = 4;
const DGRAM_MAX: usize = 1500;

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
    peer: SocketAddrV4,
    data: [u8; DGRAM_MAX],
}

#[allow(clippy::struct_excessive_bools)] // independent flags of one socket, each read on its own
pub struct Socket {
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
    peer: SocketAddrV4,
    local_port: u16,
    rx: [u8; RX_SIZE],
    head: usize,
    len: usize,
    dgs: [Dgram; DGRAM_SLOTS],
    dg_head: usize,
    dg_count: usize,
}

const DG_FREE: Dgram = Dgram { len: 0, peer: SocketAddrV4::new([0; 4], 0), data: [0; DGRAM_MAX] };

impl Socket {
    /// The local port, allocated on first use (an unbound socket that sends or is asked its name).
    fn bind_ephemeral(&mut self) -> u16 {
        if self.local_port == 0 {
            self.local_port = alloc_ephemeral_port();
        }
        self.local_port
    }

    const EMPTY: Self = Self {
        dgram: false,
        state: Conn::Unconnected,
        nonblock: false,
        connect_pending: false,
        eof: false,
        error: 0,
        refs: 0,
        peer: SocketAddrV4::new([0; 4], 0),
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

    fn rx_space(&self) -> usize {
        if self.dgram {
            if self.dg_count < DGRAM_SLOTS { DGRAM_MAX } else { 0 }
        } else if self.len == RX_SIZE {
            0
        } else {
            let tail = (self.head + self.len) % RX_SIZE;
            // Contiguous up to the end of the ring or up to the head.
            if tail >= self.head { RX_SIZE - tail } else { self.head - tail }
        }
    }
}

static SOCKETS: Global<SocketTable<Socket, NSOCK>> = Global::new(SocketTable::EMPTY);

#[track_caller]
fn sock(id: u8) -> crate::mem::Mapped<'static, Socket> {
    crate::mem::Guard::map(SOCKETS.get(), |t| t.get_mut(usize::from(id)).expect("open socket descriptor"))
}

// ---- the host's side ----

/// The host reports a connection's progress: `EV_CONNECTED`, `EV_ERROR` (with an errno), `EV_EOF`.
pub fn event(id: u32, kind: u32, arg: u32) {
    let mut table = SOCKETS.get();
    let Some(s) = table.get_mut(id as usize) else { return };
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
    let mut table = SOCKETS.get();
    let Some(s) = table.get_mut(id as usize) else { return 0 };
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
    let table = SOCKETS.get();
    let Some(s) = table.get(id as usize) else { return 0 };
    s.rx_space()
}

/// The host has written `n` bytes at `rx_buf` (a datagram, with `ip:port` its source: set by `akuma_net_peer`).
pub fn rx_commit(id: u32, n: usize) {
    let mut table = SOCKETS.get();
    let Some(s) = table.get_mut(id as usize) else { return };
    if s.dgram {
        if s.dg_count < DGRAM_SLOTS && n <= DGRAM_MAX {
            let slot = (s.dg_head + s.dg_count) % DGRAM_SLOTS;
            s.dgs[slot].len = n as u16;
            s.dg_count += 1;
        }
    } else {
        s.len = (s.len + n.min(s.rx_space())).min(RX_SIZE);
    }
    kernel::bump();
}

/// Sets the source of the datagram the host is about to commit.
pub fn rx_peer(id: u32, ip: u32, port: u32) {
    let mut table = SOCKETS.get();
    let Some(s) = table.get_mut(id as usize) else { return };
    if s.dgram && s.dg_count < DGRAM_SLOTS {
        let slot = (s.dg_head + s.dg_count) % DGRAM_SLOTS;
        s.dgs[slot].peer = SocketAddrV4::new(ip.to_be_bytes(), port as u16);
    }
}

/// Sockets in use: while there are any, an idle machine may be waiting for the host.
#[must_use]
pub fn open_sockets() -> usize {
    SOCKETS.get().count()
}

// ---- descriptors ----

pub fn retain(id: u8) {
    let mut s = sock(id);
    s.refs = s.refs.saturating_add(1);
}

pub fn release(id: u8) {
    let mut table = SOCKETS.get();
    let Some(s) = table.get_mut(usize::from(id)) else { return };
    s.refs = s.refs.saturating_sub(1);
    if s.refs == 0 {
        host::net_close(u32::from(id));
        table.remove(usize::from(id));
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

fn this_fd(k: &mut Kernel, fd: u64) -> Result<u8, i32> {
    match k.me().fd(fd) {
        Some(Fd::Socket { id }) => Ok(id),
        None => Err(EBADF),
        Some(_) => Err(ENOTSOCK),
    }
}

// ---- syscalls ----

pub fn socket(k: &mut Kernel, domain: u64, ty: u64, proto: u64) -> u64 {
    if domain != AF_INET as u64 {
        return neg_errno(EAFNOSUPPORT);
    }
    let kind = (ty & 0xf) as i32;
    if (kind != SOCK_STREAM && kind != SOCK_DGRAM) || proto > 17 {
        return neg_errno(EPROTONOSUPPORT);
    }
    let socket = Socket { dgram: kind == SOCK_DGRAM, nonblock: ty & u64::from(O_NONBLOCK) != 0, ..Socket::EMPTY };
    let Some(id) = SOCKETS.get().insert(socket) else { return neg_errno(EMFILE) };
    let cur = k.cur;
    if let Some(n) = k.install(cur, Fd::Socket { id: id as u8 }, 0, ty & u64::from(O_CLOEXEC) != 0) {
        n as u64
    } else {
        SOCKETS.get().remove(id);
        neg_errno(EMFILE)
    }
}

/// Reads a `sockaddr_in` at `at`: `(ip, port)`. The wire format is `akuma_syscalls_net::sockaddr`'s.
fn read_addr(k: &mut Kernel, at: VirtAddr, len: u64) -> Result<SocketAddrV4, i32> {
    let mut raw = [0u8; sockaddr::SOCKADDR_IN_LEN];
    if len < raw.len() as u64 {
        return Err(EINVAL);
    }
    if !k.me().space.copy_in(at, &mut raw) {
        return Err(EFAULT);
    }
    sockaddr::decode_sockaddr_in(len, &raw).map(|(ip, port)| SocketAddrV4::new(ip, port)).map_err(|e| match e {
        SockaddrError::TooShort => EINVAL,
        SockaddrError::NotInet => EAFNOSUPPORT,
    })
}

/// The `(sockaddr, socklen_t *)` pair of a call that returns an address; `None` if the caller wants none.
fn addr_out(at: VirtAddr, len_at: VirtAddr) -> Option<(VirtAddr, VirtAddr)> {
    (at.get() != 0 && len_at.get() != 0).then_some((at, len_at))
}

fn write_addr(k: &mut Kernel, out: Option<(VirtAddr, VirtAddr)>, addr: SocketAddrV4) -> u64 {
    let Some((at, len_ptr)) = out else { return 0 };
    let raw = sockaddr::encode_sockaddr_in(addr.ip, addr.port);
    let p = k.me();
    let Some(cap) = p.space.get_u64(len_ptr).map(|w| w & 0xffff_ffff) else { return neg_errno(EFAULT) };
    let n = usize::try_from(cap).unwrap_or(usize::MAX).min(raw.len());
    if !p.space.copy_out(at, &raw[..n]) || !p.space.copy_out(len_ptr, &(raw.len() as u32).to_ne_bytes()) {
        return neg_errno(EFAULT);
    }
    0
}

pub fn connect(k: &mut Kernel, fd: u64, addr: VirtAddr, len: u64) -> u64 {
    let id = match this_fd(k, fd) {
        Ok(i) => i,
        Err(e) => return neg_errno(e),
    };
    let mut s = sock(id);
    if s.connect_pending {
        // The restart of a blocking connect.
        if s.state == Conn::Connected {
            s.connect_pending = false;
            return 0;
        }
        if s.error != 0 {
            s.connect_pending = false;
            return core::mem::take(&mut s.error).wrapping_neg();
        }
        k.block_until_change();
        return 0;
    }
    let peer = match read_addr(k, addr, len) {
        Ok(v) => v,
        Err(e) => return neg_errno(e),
    };
    if s.dgram {
        s.peer = peer;
        s.state = Conn::Connected;
        return 0;
    }
    match s.state {
        Conn::Connected => return neg_errno(EISCONN),
        Conn::Connecting => return neg_errno(EALREADY),
        Conn::Unconnected => {}
    }
    s.peer = peer;
    s.state = Conn::Connecting;
    s.error = 0;
    s.eof = false;
    host::net_connect(u32::from(id), u32::from_be_bytes(peer.ip), peer.port);
    if s.nonblock {
        return neg_errno(EINPROGRESS);
    }
    s.connect_pending = true;
    k.block_until_change();
    0
}

pub fn bind(k: &mut Kernel, fd: u64, addr: VirtAddr, len: u64) -> u64 {
    let id = match this_fd(k, fd) {
        Ok(i) => i,
        Err(e) => return neg_errno(e),
    };
    match read_addr(k, addr, len) {
        Ok(addr) => {
            sock(id).local_port = addr.port;
            0
        }
        Err(e) => neg_errno(e),
    }
}

fn ephemeral(id: u8) -> u16 {
    sock(id).bind_ephemeral()
}

pub fn getsockname(k: &mut Kernel, fd: u64, addr: VirtAddr, len: VirtAddr) -> u64 {
    match this_fd(k, fd) {
        Ok(id) => write_addr(k, addr_out(addr, len), SocketAddrV4::new([10, 0, 2, 15], ephemeral(id))),
        Err(e) => neg_errno(e),
    }
}

pub fn getpeername(k: &mut Kernel, fd: u64, addr: VirtAddr, len: VirtAddr) -> u64 {
    match this_fd(k, fd) {
        Ok(id) => {
            let s = sock(id);
            if s.state != Conn::Connected {
                return neg_errno(ENOTCONN);
            }
            write_addr(k, addr_out(addr, len), s.peer)
        }
        Err(e) => neg_errno(e),
    }
}

/// `sendto`/`send`/`write`: `dest` is a `sockaddr_in` for a datagram socket that is not connected.
pub fn send(k: &mut Kernel, fd: u64, buf: u64, len: u64, dest: u64, dlen: u64) -> u64 {
    let id = match this_fd(k, fd) {
        Ok(i) => i,
        Err(e) => return neg_errno(e),
    };
    let mut s = sock(id);
    let mut chunk = [0u8; DGRAM_MAX];
    if s.dgram {
        let peer = if dest != 0 {
            match read_addr(k, gva(dest), dlen) {
                Ok(v) => v,
                Err(e) => return neg_errno(e),
            }
        } else if s.state == Conn::Connected {
            s.peer
        } else {
            return neg_errno(EDESTADDRREQ);
        };
        let n = (len as usize).min(DGRAM_MAX);
        if !k.me().space.copy_in(gva(buf), &mut chunk[..n]) {
            return neg_errno(EFAULT);
        }
        s.bind_ephemeral();
        host::net_udp(u32::from(id), u32::from_be_bytes(peer.ip), peer.port, &chunk[..n]);
        return n as u64;
    }
    if s.state != Conn::Connected {
        return neg_errno(if s.error != 0 || s.eof { EPIPE } else { ENOTCONN });
    }
    if s.eof && s.error != 0 {
        return core::mem::take(&mut s.error).wrapping_neg();
    }
    akuma_user_walk::transfer_chunks(len, &mut chunk, |done, bytes| {
        if !k.me().space.copy_in(gva(buf + done), bytes) {
            return Err(EFAULT);
        }
        host::net_send(u32::from(id), bytes);
        Ok(bytes.len())
    }).unwrap_or_else(neg_errno)
}

/// `recvfrom`/`recv`/`read`: `from`, `fromlen` (user pointers, 0 if unwanted) receive a datagram's source.
pub fn recv(k: &mut Kernel, fd: u64, buf: u64, len: u64, from: u64, fromlen: u64) -> u64 {
    let id = match this_fd(k, fd) {
        Ok(i) => i,
        Err(e) => return neg_errno(e),
    };
    let mut s = sock(id);
    if s.dgram {
        if s.dg_count > 0 {
            let d = s.dgs[s.dg_head];
            let n = usize::from(d.len).min(len as usize);
            if !k.me().space.copy_out(gva(buf), &d.data[..n]) {
                return neg_errno(EFAULT);
            }
            s.dg_head = (s.dg_head + 1) % DGRAM_SLOTS;
            s.dg_count -= 1;
            kernel::bump();
            let _ = write_addr(k, addr_out(gva(from), gva(fromlen)), d.peer);
            return n as u64;
        }
        if s.error != 0 {
            return core::mem::take(&mut s.error).wrapping_neg();
        }
    } else {
        if s.len > 0 {
            let mut done = 0usize;
            while done < len as usize && s.len > 0 {
                let seg_end = (s.head + s.len).min(RX_SIZE);
                let n = (seg_end - s.head).min(len as usize - done);
                if !k.me().space.copy_out(gva(buf + done as u64), &s.rx[s.head..s.head + n]) {
                    return if done > 0 { done as u64 } else { neg_errno(EFAULT) };
                }
                s.head = (s.head + n) % RX_SIZE;
                s.len -= n;
                done += n;
            }
            kernel::bump(); // the host may have more to deliver now
            return done as u64;
        }
        if s.eof {
            return if s.error != 0 { core::mem::take(&mut s.error).wrapping_neg() } else { 0 };
        }
        if s.state == Conn::Unconnected {
            return neg_errno(ENOTCONN);
        }
    }
    if s.nonblock {
        return neg_errno(EAGAIN);
    }
    k.block_until_change();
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
        Err(e) => neg_errno(e),
    }
}

pub fn setsockopt(k: &mut Kernel, fd: u64) -> u64 {
    this_fd(k, fd).map_or_else(neg_errno, |_| 0)
}

pub fn getsockopt(k: &mut Kernel, fd: u64, level: u64, name: u64, out: u64, outlen: u64) -> u64 {
    const SOL_SOCKET: u64 = 1;
    const SO_TYPE: u64 = 3;
    const SO_ERROR: u64 = 4;
    let id = match this_fd(k, fd) {
        Ok(i) => i,
        Err(e) => return neg_errno(e),
    };
    let mut s = sock(id);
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
            return neg_errno(EFAULT);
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
                return Some(neg_errno(EFAULT));
            }
            sock(id).nonblock = u32::from_ne_bytes(b) != 0;
            Some(0)
        }
        FIONREAD => {
            let n = u32::try_from(sock(id).len).unwrap_or(0);
            Some(if k.me().space.copy_out(gva(arg), &n.to_ne_bytes()) { 0 } else { neg_errno(EFAULT) })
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

/// The `i`th `iovec` of a message.
fn read_iov(k: &mut Kernel, h: &MsgHdr, i: u64) -> Option<IoVec> {
    k.me().space.read_val(gva(h.msg_iov) + i as usize * size_of::<IoVec>())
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
        Err(e) => return neg_errno(e),
    };
    let Some(h) = k.me().space.read_val::<MsgHdr>(gva(msg)) else { return neg_errno(EFAULT) };
    if sock(id).dgram {
        return match first_iov(k, &h) {
            Some((base, len)) => send(k, fd, base, len, h.msg_name, u64::from(h.msg_namelen)),
            None => neg_errno(EFAULT),
        };
    }
    let mut total = 0u64;
    for i in 0..u64::from(h.msg_iovlen).min(16) {
        let Some(v) = read_iov(k, &h, i) else { return if total > 0 { total } else { neg_errno(EFAULT) } };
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
    let Some(mut h) = k.me().space.read_val::<MsgHdr>(gva(msg)) else { return neg_errno(EFAULT) };
    let Some((base, len)) = first_iov(k, &h) else { return neg_errno(EFAULT) };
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
