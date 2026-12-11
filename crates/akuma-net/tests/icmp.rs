//! Exercise the real socket table, loopback-aware device, and existing wait machine.
#![cfg(feature = "smoltcp")]
use akuma_net::{icmp, runtime::{self, NetRuntime}, smoltcp_net, socket::{self, SocketAddrV4, libc_errno as e}};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
static CLOCK: AtomicU64 = AtomicU64::new(0);
static INTERRUPTED: AtomicBool = AtomicBool::new(false);
fn now() -> u64 { CLOCK.fetch_add(100, Ordering::Relaxed) }
fn noop() {}

#[test]
fn both_socket_forms_loop_back_and_share_the_existing_waits() {
    runtime::register(NetRuntime {
        uptime_us: now, utc_seconds: || None, yield_now: noop, blocking_relax: noop,
        park_until: |_| (), current_waker: || std::task::Waker::noop().clone(),
        current_core_id: || 0, current_box_id: || 0, current_thread_id: || 0,
        is_current_interrupted: || INTERRUPTED.load(Ordering::Relaxed), rng_fill: |b| b.fill(42),
        wake_netpoll: noop,
    });
    smoltcp_net::init_loopback_only().unwrap();
    let ping = socket::alloc_icmp_socket(false).unwrap();
    let second = socket::alloc_icmp_socket(false).unwrap();
    let raw = socket::alloc_icmp_socket(true).unwrap();
    let raw2 = socket::alloc_icmp_socket(true).unwrap();
    let lo = [127, 0, 0, 1];
    socket::socket_bind(ping, SocketAddrV4::new(lo, 777)).unwrap();
    assert_eq!(socket::socket_bind(second, SocketAddrV4::new(lo, 777)), Err(e::EADDRINUSE));
    socket::socket_bind(second, SocketAddrV4::new(lo, 0)).unwrap();
    assert_eq!(socket::with_socket(ping, |s| s.bind_port), Some(Some(777)));
    assert_ne!(socket::with_socket(second, |s| s.bind_port), Some(Some(0)));
    assert_eq!(icmp::set_option(raw, 3, 1), Err(e::ENOPROTOOPT));
    assert_eq!(icmp::set_option(raw, 2, 0), Err(e::EINVAL));
    icmp::set_option(raw, 2, 37).unwrap();
    let mut request = [8, 0, 0, 0, 0, 1, 0, 7, 99];
    socket::socket_send_udp(ping, &request, SocketAddrV4::new(lo, 0)).unwrap();
    for _ in 0..10 { smoltcp_net::poll(); }
    assert!(icmp::ready(ping).0);
    let mut buf = [0; 1536];
    let (len, src) = socket::socket_recv_udp(ping, &mut buf, false).unwrap();
    assert_eq!(src.ip, lo); assert_eq!(len, request.len());
    assert_eq!(&buf[..2], &[0, 0]);
    assert_eq!(&buf[4..6], &777u16.to_be_bytes());
    assert_eq!(icmp::checksum(&buf[..len]), 0);
    // Both raw sockets observe the reply to someone else's identifier, with IP/TTL.
    for fd in [raw, raw2] {
        let mut replies = 0;
        while let Ok((n, src)) = socket::socket_recv_udp(fd, &mut buf, true) {
            assert_eq!(src.ip, lo); assert_eq!(buf[0], 0x45); assert_eq!(buf[8], 64);
            if buf[20] == 0 { replies += 1; assert_eq!(n, 29); }
        }
        assert_eq!(replies, 1);
    }
    icmp::rewrite_echo(&mut request, 123).unwrap();
    socket::socket_connect(raw, SocketAddrV4::new(lo, 0), false).unwrap();
    assert_eq!(socket::udp_default_peer(raw).unwrap().ip, lo);
    socket::socket_send_udp(raw, &request, SocketAddrV4::new(lo, 0)).unwrap();
    for _ in 0..10 { smoltcp_net::poll(); }
    let mut saw_request = false;
    let mut saw_reply = false;
    while let Ok((n, _)) = socket::socket_recv_udp(raw, &mut buf, true) {
        assert_eq!(&buf[24..26], &123u16.to_be_bytes());
        assert_eq!(n, 29);
        if buf[20] == 8 { assert_eq!(buf[8], 37); assert_eq!(&buf[20..n], &request); saw_request = true; }
        if buf[20] == 0 { saw_reply = true; }
    }
    assert!(saw_request && saw_reply);
    socket::set_socket_timeout(ping, true, Some(1000));
    assert_eq!(socket::socket_recv_udp(ping, &mut buf, false), Err(e::EAGAIN));
    // A caught alarm with SA_RESTART is a separate delivery trigger from
    // the ordinary force-interrupt flag. The same yarn wait must return EINTR.
    assert_eq!(icmp::recv_interruptible(ping, &mut buf, false, || true), Err(e::EINTR));
    INTERRUPTED.store(true, Ordering::Relaxed);
    assert_eq!(socket::socket_recv_udp(ping, &mut buf, false), Err(e::EINTR));
    INTERRUPTED.store(false, Ordering::Relaxed);
    for fd in [ping, second, raw, raw2] { socket::remove_socket(fd); }
    assert_eq!(smoltcp_net::sockets_live(), 0);
}
