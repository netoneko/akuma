//! Bounded IPv4 ICMP sockets. Ping sockets use smoltcp ICMP; raw sockets use
//! its raw transport because ICMP endpoints cannot wildcard identifiers or retain TTL.
use alloc::vec;
use smoltcp::{socket::{icmp, raw}, wire::{IpAddress, IpProtocol, IpVersion, Ipv4Packet}};
use crate::{smoltcp_net::{self, SocketHandle, with_network}, socket::{self, KernelSocket, SocketAddrV4, SocketType, libc_errno as e}};

const PACKETS: usize = 8;
const BYTES: usize = 1536;

/// RFC 1071 Internet checksum, including an odd trailing byte.
#[must_use]
pub fn checksum(bytes: &[u8]) -> u16 {
    !smoltcp::wire::checksum::data(bytes)
}

/// Linux ping sockets only transmit echo requests and own their identifier.
pub fn rewrite_echo(bytes: &mut [u8], id: u16) -> Result<(), i32> {
    if bytes.len() < 8 || bytes[0] != 8 || bytes[1] != 0 { return Err(e::EINVAL); }
    bytes[4..6].copy_from_slice(&id.to_be_bytes());
    bytes[2..4].fill(0);
    let sum = checksum(bytes);
    bytes[2..4].copy_from_slice(&sum.to_be_bytes());
    Ok(())
}

/// Minimal IPv4 header: raw callers supply ICMP only, never IP_HDRINCL.
pub fn ipv4_header(out: &mut [u8; 20], len: usize, src: [u8; 4], dst: [u8; 4], ttl: u8) -> Result<(), i32> {
    let total = u16::try_from(len.checked_add(20).ok_or(e::EMSGSIZE)?).map_err(|_| e::EMSGSIZE)?;
    *out = [0; 20];
    out[0] = 0x45;
    out[2..4].copy_from_slice(&total.to_be_bytes());
    out[8] = ttl;
    out[9] = 1;
    out[12..16].copy_from_slice(&src);
    out[16..20].copy_from_slice(&dst);
    let sum = checksum(out);
    out[10..12].copy_from_slice(&sum.to_be_bytes());
    Ok(())
}

pub(crate) fn create(is_raw: bool) -> Option<SocketHandle> {
    with_network(|net| {
        if smoltcp_net::sockets_live() >= smoltcp_net::consts::MAX_SOCKETS { return None; }
        let handle = if is_raw {
            let rx = raw::PacketBuffer::new(vec![raw::PacketMetadata::EMPTY; PACKETS], vec![0; PACKETS * BYTES]);
            let tx = raw::PacketBuffer::new(vec![raw::PacketMetadata::EMPTY; PACKETS], vec![0; PACKETS * BYTES]);
            net.sockets.add(raw::Socket::new(Some(IpVersion::Ipv4), Some(IpProtocol::Icmp), rx, tx))
        } else {
            let rx = icmp::PacketBuffer::new(vec![icmp::PacketMetadata::EMPTY; PACKETS], vec![0; PACKETS * BYTES]);
            let tx = icmp::PacketBuffer::new(vec![icmp::PacketMetadata::EMPTY; PACKETS], vec![0; PACKETS * BYTES]);
            net.sockets.add(icmp::Socket::new(rx, tx))
        };
        smoltcp_net::sockets::SOCKETS_LIVE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        Some(handle)
    }).flatten()
}

pub(crate) fn close(handle: SocketHandle) {
    with_network(|net| {
        if smoltcp_net::is_valid_handle(&net.sockets, handle) {
            net.sockets.remove(handle);
            smoltcp_net::sockets::SOCKETS_LIVE.fetch_sub(1, core::sync::atomic::Ordering::Relaxed);
        }
    });
}

pub(crate) fn bind(idx: usize, addr: SocketAddrV4) -> Result<(), i32> {
    socket::bind_addr_check(addr.ip, |ip| with_network(|n| n.iface.has_ip_addr(smoltcp::wire::Ipv4Address::from(ip))).unwrap_or(false))?;
    socket::with_table(|table| {
        let raw = matches!(table.get(idx).map(|s| &s.inner), Some(SocketType::Icmp { raw: true, .. }));
        let mut id = addr.port;
        if !raw {
            // At most MAX_SOCKETS identifiers can be occupied. One more candidate
            // guarantees a free ephemeral identifier without a full u16 scan.
            for _ in 0..=socket::MAX_SOCKETS {
                if id == 0 { id = socket::alloc_ephemeral_port(); }
                let busy = table.iter().any(|(other, s)| other != idx && matches!(s.inner, SocketType::Icmp { raw: false, .. }) && s.bind_port == Some(id));
                if !busy { break; }
                if addr.port != 0 { return Err(e::EADDRINUSE); }
                id = 0;
            }
        }
        let s = table.get_mut(idx).ok_or(e::EBADF)?;
        if s.bind_port.is_some() { return Err(e::EINVAL); }
        let SocketType::Icmp { handle, .. } = s.inner else { return Err(e::EINVAL); };
        if !raw {
            with_network(|n| n.sockets.get_mut::<icmp::Socket>(handle).bind(icmp::Endpoint::Ident(id)).map_err(|_| e::EINVAL)).ok_or(e::ENETDOWN)??;
        }
        s.bind_ip = addr.ip;
        s.bind_port = Some(if raw { 0 } else { id });
        Ok(())
    })
}

pub fn set_option(idx: usize, option: i32, value: i32) -> Result<(), i32> {
    match option {
        3 => Err(e::ENOPROTOOPT), // IP_HDRINCL: explicitly refused, including zero.
        2 => {
            let ttl = if value == -1 { 64 } else { u8::try_from(value).ok().filter(|v| *v != 0).ok_or(e::EINVAL)? };
            socket::with_table(|t| {
                if let Some(KernelSocket { inner: SocketType::Icmp { ttl: old, handle, raw, .. }, .. }) = t.get_mut(idx) {
                    *old = ttl;
                    if !*raw { with_network(|n| n.sockets.get_mut::<icmp::Socket>(*handle).set_hop_limit(Some(ttl))); }
                }
            });
            Ok(())
        }
        // Multicast is not enabled in the stack.
        _ => Err(e::ENOPROTOOPT),
    }
}

pub(crate) fn send(idx: usize, data: &[u8], dest: SocketAddrV4) -> Result<usize, i32> {
    if data.len() > 1480 { return Err(e::EMSGSIZE); }
    if socket::with_socket(idx, |s| s.bind_port.is_none()).unwrap_or(false) { bind(idx, SocketAddrV4::new([0; 4], 0))?; }
    let mut packet = [0u8; BYTES];
    let local = if dest.ip[0] == 127 { [127, 0, 0, 1] } else { smoltcp_net::get_local_ip() };
    let result = socket::with_socket(idx, |s| {
        let SocketType::Icmp { handle, raw, ttl, .. } = s.inner else { return Err(e::EBADF); };
        let src = if s.bind_ip == [0; 4] { local } else { s.bind_ip };
        if raw {
            let mut header = [0; 20];
            ipv4_header(&mut header, data.len(), src, dest.ip, ttl)?;
            packet[..20].copy_from_slice(&header);
            packet[20..20 + data.len()].copy_from_slice(data);
            with_network(|n| n.sockets.get_mut::<raw::Socket>(handle).send_slice(&packet[..20 + data.len()]).map_err(|_| e::EAGAIN)).ok_or(e::ENETDOWN)?
        } else {
            packet[..data.len()].copy_from_slice(data);
            rewrite_echo(&mut packet[..data.len()], s.bind_port.unwrap_or(0))?;
            with_network(|n| n.sockets.get_mut::<icmp::Socket>(handle).send_slice(&packet[..data.len()], IpAddress::v4(dest.ip[0], dest.ip[1], dest.ip[2], dest.ip[3])).map_err(|_| e::EAGAIN)).ok_or(e::ENETDOWN)?
        }
    }).ok_or(e::EBADF)?;
    result?;
    smoltcp_net::poll();
    Ok(data.len())
}

/// Drop nonlocal raw packets and echo requests from ping queues in bounded batches.
/// The raw hook runs before smoltcp's local-address filter; enforce that filter here.
fn inspect(idx: usize, mut out: Option<&mut [u8]>) -> Option<(usize, SocketAddrV4)> {
    socket::with_socket(idx, |s| {
        let SocketType::Icmp { handle, raw: is_raw, peer, .. } = s.inner else { return None; };
        with_network(|n| {
            for _ in 0..PACKETS {
                if is_raw {
                    let packet = n.sockets.get_mut::<raw::Socket>(handle).peek().ok()?;
                    let ip = Ipv4Packet::new_checked(packet).ok()?;
                    let src = ip.src_addr().octets();
                    let dst = ip.dst_addr().octets();
                    // Release the socket borrow before consulting the interface.
                    let len = packet.len();
                    let valid = n.iface.has_ip_addr(smoltcp::wire::Ipv4Address::from(dst)) && (s.bind_ip == [0; 4] || s.bind_ip == dst) && peer.is_none_or(|p| p.ip == src);
                    if valid {
                        if let Some(buf) = out.as_deref_mut() {
                            let packet = n.sockets.get_mut::<raw::Socket>(handle).recv().ok()?;
                            let count = buf.len().min(len);
                            buf[..count].copy_from_slice(&packet[..count]);
                            return Some((count, SocketAddrV4::new(src, 0)));
                        }
                        return Some((len, SocketAddrV4::new(src, 0)));
                    }
                    let _ = n.sockets.get_mut::<raw::Socket>(handle).recv();
                } else {
                    // ICMP has no peek API: readiness is can_recv; recv discards requests.
                    if out.is_none() { return n.sockets.get::<icmp::Socket>(handle).can_recv().then_some((0, SocketAddrV4::new([0; 4], 0))); }
                    let (packet, IpAddress::Ipv4(src)) = n.sockets.get_mut::<icmp::Socket>(handle).recv().ok()?;
                    if packet.first() != Some(&0) || peer.is_some_and(|p| p.ip != src.octets()) { continue; }
                    let buf = out.as_deref_mut()?;
                    let count = buf.len().min(packet.len());
                    buf[..count].copy_from_slice(&packet[..count]);
                    return Some((count, SocketAddrV4::new(src.octets(), 0)));
                }
            }
            None
        }).flatten()
    }).flatten()
}

#[must_use]
pub fn ready(idx: usize) -> (bool, bool) {
    let recv = inspect(idx, None).is_some();
    let send = socket::with_socket(idx, |s| {
        let SocketType::Icmp { handle, raw, .. } = s.inner else { return false; };
        with_network(|n| if raw { n.sockets.get::<raw::Socket>(handle).can_send() } else { n.sockets.get::<icmp::Socket>(handle).can_send() }).unwrap_or(false)
    }).unwrap_or(false);
    (recv, send)
}

pub(crate) fn recv(idx: usize, buf: &mut [u8], nonblock: bool) -> Result<(usize, SocketAddrV4), i32> {
    recv_interruptible(idx, buf, nonblock, || false)
}

/// Permit syscall glue to deliver a caught SIGALRM even with SA_RESTART.
/// Native kernels currently do not restart an ICMP receive if that handler returns.
pub fn recv_interruptible(idx: usize, buf: &mut [u8], nonblock: bool, alarm_pending: fn() -> bool) -> Result<(usize, SocketAddrV4), i32> {
    let timeout = socket::socket_timeout(idx, true);
    let mut received = None;
    let mut attempt = || { received = inspect(idx, Some(buf)); received.is_some() };
    smoltcp_net::poll();
    if nonblock { if !attempt() { return Err(e::EAGAIN); } }
    else { socket::wait_icmp(attempt, timeout, alarm_pending)?; }
    received.ok_or(e::EAGAIN)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn echo_identifier_and_odd_checksum() {
        let mut msg = [8, 0, 0, 0, 1, 2, 0, 7, 99];
        rewrite_echo(&mut msg, 0x1234).unwrap();
        assert_eq!(&msg[4..6], &[0x12, 0x34]);
        assert_eq!(checksum(&msg), 0);
        assert_eq!(&msg[6..], &[0, 7, 99]);
        assert!(rewrite_echo(&mut [0; 7], 1).is_err());
        assert!(rewrite_echo(&mut [0; 8], 1).is_err());
    }
    #[test]
    fn raw_header_has_length_addresses_ttl_and_checksum() {
        let mut h = [0; 20];
        ipv4_header(&mut h, 9, [127, 0, 0, 1], [1, 1, 1, 1], 42).unwrap();
        assert_eq!(checksum(&h), 0);
        let p = Ipv4Packet::new_unchecked(&h[..]);
        assert_eq!(p.total_len(), 29);
        assert_eq!(p.hop_limit(), 42);
        assert_eq!(p.src_addr().octets(), [127, 0, 0, 1]);
        assert_eq!(p.dst_addr().octets(), [1, 1, 1, 1]);
        assert!(ipv4_header(&mut h, 65516, [0; 4], [0; 4], 64).is_err());
    }
}
