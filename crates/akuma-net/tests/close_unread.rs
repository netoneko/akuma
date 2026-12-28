//! A socket closed with unread data resets its peer, whose blocked `send` would otherwise never return.

#![cfg(feature = "smoltcp")]
use akuma_net::runtime::{self, NetRuntime};
use akuma_net::smoltcp_net;
use akuma_net::socket::{self, SocketAddrV4, libc_errno as e};
use core::sync::atomic::{AtomicU64, Ordering};

static NOW: AtomicU64 = AtomicU64::new(0);

fn poll(n: u32) {
    for _ in 0..n {
        smoltcp_net::poll();
    }
}

#[test]
fn close_with_unread_data_resets_the_writer() {
    runtime::register(NetRuntime {
        uptime_us: || NOW.fetch_add(1000, Ordering::Relaxed), utc_seconds: || None, yield_now: || (),
        blocking_relax: || (), park_until: |_| (), current_waker: || std::task::Waker::noop().clone(),
        current_core_id: || 0, current_box_id: || 0, current_thread_id: || 0,
        is_current_interrupted: || false, rng_fill: |b| b.fill(42), wake_netpoll: || (),
    });
    smoltcp_net::init_loopback_only().unwrap();
    let at = SocketAddrV4::new([127, 0, 0, 1], 4003);
    let listener = socket::alloc_socket(1).unwrap();
    socket::socket_bind(listener, at).unwrap();
    socket::socket_listen(listener, 2).unwrap();
    let reader = socket::alloc_socket(1).unwrap();
    assert_eq!(socket::socket_connect(reader, at, true), Err(e::EINPROGRESS));
    poll(10);
    let (writer, _) = socket::socket_accept(listener, true).unwrap();

    let fill = || {
        let mut sent = 0;
        for _ in 0..200 {
            match socket::socket_send(writer, &[7; 4096], true) {
                Ok(n) => sent += n,
                Err(e::EAGAIN) => {}
                Err(err) => return Err(err),
            }
            poll(2);
        }
        Ok(sent)
    };
    assert!(fill().unwrap() >= 16 * 1024);
    socket::remove_socket(reader);
    // Well inside the 30 s after which a closed socket is thrown away.
    assert!(matches!(fill(), Err(e::EPIPE | e::ECONNRESET)), "{:?}", fill());
    assert!(NOW.load(Ordering::Relaxed) < 20_000_000);
}
