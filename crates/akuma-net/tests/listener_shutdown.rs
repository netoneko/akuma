//! `accept` on a listener that was shut down or closed (Linux: `EINVAL`, a blocked one included).
//! A thread blocked in it is `userspace/probes/forktest/c_stress/acceptshut.c`.

#![cfg(feature = "smoltcp")]
use akuma_net::runtime::{self, NetRuntime};
use akuma_net::smoltcp_net;
use akuma_net::socket::{self, SocketAddrV4, libc_errno};

fn listener(port: u16) -> usize {
    let idx = socket::alloc_socket(1).unwrap();
    socket::socket_bind(idx, SocketAddrV4::new([127, 0, 0, 1], port)).unwrap();
    socket::socket_listen(idx, 2).unwrap();
    idx
}

#[test]
fn accept_on_a_shut_listener_is_einval() {
    runtime::register(NetRuntime {
        uptime_us: || 0, utc_seconds: || None, yield_now: || (), blocking_relax: || (),
        park_until: |_| (), current_waker: || std::task::Waker::noop().clone(),
        current_core_id: || 0, current_box_id: || 0, current_thread_id: || 0,
        is_current_interrupted: || false, rng_fill: |b| b.fill(42), wake_netpoll: || (),
    });
    smoltcp_net::init_loopback_only().unwrap();
    const SHUT_RDWR: i32 = 2;

    let idx = listener(4001);
    assert_eq!(socket::socket_accept(idx, true).unwrap_err(), libc_errno::EAGAIN);
    socket::socket_shutdown(idx, SHUT_RDWR).unwrap();
    assert_eq!(socket::socket_accept(idx, true).unwrap_err(), libc_errno::EINVAL);
    socket::remove_socket(idx);
    // Closed under the caller: the slot is empty.
    assert_eq!(socket::socket_accept(idx, true).unwrap_err(), libc_errno::EINVAL);

    // SHUT_WR alone leaves a listener listening.
    let idx = listener(4002);
    socket::socket_shutdown(idx, 1).unwrap();
    assert_eq!(socket::socket_accept(idx, true).unwrap_err(), libc_errno::EAGAIN);
}
