#[cfg(all(test, feature = "smoltcp"))]
mod dns_tests {
    use crate::dns::DnsError;

    #[test]
    fn dns_error_messages() {
        assert_eq!(DnsError::LookupFailed.as_str(), "DNS lookup failed");
        assert_eq!(DnsError::NoConfig.as_str(), "Network not configured");
        assert_eq!(DnsError::InvalidHost.as_str(), "Invalid hostname");
        assert_eq!(DnsError::Timeout.as_str(), "DNS query timed out");
    }
}

#[cfg(test)]
mod socket_addr_tests {
    use crate::socket::{SocketAddrV4, SockAddrIn};

    #[test]
    fn socket_addr_v4_new() {
        let addr = SocketAddrV4::new([192, 168, 1, 1], 8080);
        assert_eq!(addr.ip, [192, 168, 1, 1]);
        assert_eq!(addr.port, 8080);
    }

    #[test]
    fn socket_addr_v4_loopback() {
        let addr = SocketAddrV4::new([127, 0, 0, 1], 22);
        assert_eq!(addr.ip, [127, 0, 0, 1]);
        assert_eq!(addr.port, 22);
    }

    #[test]
    fn sock_addr_in_roundtrip() {
        let original = SocketAddrV4::new([10, 0, 2, 15], 443);
        let sock_in = SockAddrIn::from_addr(&original);
        let converted = sock_in.to_addr();
        assert_eq!(original, converted);
    }

    #[test]
    fn sock_addr_in_network_byte_order() {
        let addr = SocketAddrV4::new([192, 168, 1, 1], 0x1234);
        let sock_in = SockAddrIn::from_addr(&addr);
        
        // Port should be big-endian
        assert_eq!(sock_in.sin_port, 0x1234u16.to_be());
        
        // Family should be AF_INET (2)
        assert_eq!(sock_in.sin_family, 2);
    }

    #[test]
    fn sock_addr_in_zero_port() {
        let addr = SocketAddrV4::new([0, 0, 0, 0], 0);
        let sock_in = SockAddrIn::from_addr(&addr);
        let converted = sock_in.to_addr();
        assert_eq!(converted.port, 0);
        assert_eq!(converted.ip, [0, 0, 0, 0]);
    }

    #[test]
    fn sock_addr_in_max_port() {
        let addr = SocketAddrV4::new([255, 255, 255, 255], 65535);
        let sock_in = SockAddrIn::from_addr(&addr);
        let converted = sock_in.to_addr();
        assert_eq!(converted.port, 65535);
        assert_eq!(converted.ip, [255, 255, 255, 255]);
    }
}

#[cfg(all(test, feature = "smoltcp"))]
mod net_holder_tests {
    use crate::smoltcp_net::{network_holder_snapshot, NetSite, NETWORK_HOLDER_NONE};

    #[test]
    fn netsite_round_trips() {
        for v in 0u8..=5 {
            let site = NetSite::from_u8(v);
            // Re-encoding NetSite::None for unknown values is intentional.
            let expect_v = if v > 4 { 0 } else { v };
            assert_eq!(site as u8, expect_v, "round-trip mismatch for {v}");
        }
    }

    #[test]
    fn netsite_strings_are_stable() {
        assert_eq!(NetSite::None.as_str(), "none");
        assert_eq!(NetSite::Poll.as_str(), "poll");
        assert_eq!(NetSite::WithNetwork.as_str(), "with_network");
        assert_eq!(NetSite::SocketClose.as_str(), "socket_close");
        assert_eq!(NetSite::UdpSocketClose.as_str(), "udp_socket_close");
    }

    #[test]
    fn snapshot_reports_idle_before_any_acquire() {
        // No runtime is registered in the host test harness, so this only
        // verifies the static atomics' initial values. The kernel side
        // exercises real acquire/release via ssh_tests::test_poll_entered_exited_balanced.
        let (holder, _locked_at, site, polls_in, polls_out) = network_holder_snapshot();
        assert_eq!(holder, NETWORK_HOLDER_NONE);
        assert_eq!(site, NetSite::None);
        assert_eq!(polls_in, 0);
        assert_eq!(polls_out, 0);
    }
}


#[cfg(test)]
mod errno_tests {
    use crate::socket::libc_errno;

    /// Verify errno values match Linux AArch64 definitions.
    /// These must be exact to maintain ABI compatibility with musl/glibc.
    #[test]
    fn errno_values_match_linux() {
        assert_eq!(libc_errno::EPERM, 1);
        assert_eq!(libc_errno::ENOENT, 2);
        assert_eq!(libc_errno::ESRCH, 3);
        assert_eq!(libc_errno::EINTR, 4);
        assert_eq!(libc_errno::EIO, 5);
        assert_eq!(libc_errno::ENOEXEC, 8);
        assert_eq!(libc_errno::EBADF, 9);
        assert_eq!(libc_errno::ECHILD, 10);
        assert_eq!(libc_errno::EAGAIN, 11);
        assert_eq!(libc_errno::ENOMEM, 12);
        assert_eq!(libc_errno::EACCES, 13);
        assert_eq!(libc_errno::EFAULT, 14);
        assert_eq!(libc_errno::EEXIST, 17);
        assert_eq!(libc_errno::EINVAL, 22);
        assert_eq!(libc_errno::EMFILE, 24);
        assert_eq!(libc_errno::EPIPE, 32);
        assert_eq!(libc_errno::ERANGE, 34);
        assert_eq!(libc_errno::EDESTADDRREQ, 89);
        assert_eq!(libc_errno::EADDRINUSE, 98);
        assert_eq!(libc_errno::ENETDOWN, 100);
        assert_eq!(libc_errno::ECONNABORTED, 103);
        assert_eq!(libc_errno::ENOTCONN, 107);
        assert_eq!(libc_errno::ETIMEDOUT, 110);
        assert_eq!(libc_errno::ECONNREFUSED, 111);
        assert_eq!(libc_errno::EINPROGRESS, 115);
    }
}

#[cfg(test)]
mod socket_constants_tests {
    use crate::socket::{socket_const, EPHEMERAL_PORT_START, EPHEMERAL_PORT_END, MAX_SOCKETS};

    #[test]
    fn socket_type_constants() {
        assert_eq!(socket_const::AF_INET, 2);
        assert_eq!(socket_const::SOCK_STREAM, 1);
        assert_eq!(socket_const::SOCK_DGRAM, 2);
    }

    #[test]
    fn ephemeral_port_range_valid() {
        // IANA ephemeral port range
        const { assert!(EPHEMERAL_PORT_START >= 49152) };
        // EPHEMERAL_PORT_END is u16, so always <= 65535
        assert_eq!(EPHEMERAL_PORT_END, 65535);
        const { assert!(EPHEMERAL_PORT_START < EPHEMERAL_PORT_END) };
    }

    /// The boot seed moves the one counter every allocator draws from (it used to move a second, unused copy).
    #[test]
    fn the_seed_moves_the_shared_ephemeral_counter() {
        use crate::socket::{alloc_ephemeral_port, seed_ephemeral_port};
        seed_ephemeral_port(u16::MAX);
        let first = alloc_ephemeral_port();
        assert_eq!(first, EPHEMERAL_PORT_START + u16::MAX % 16000);
        assert_eq!(alloc_ephemeral_port(), first + 1);
    }

    #[test]
    fn max_sockets_reasonable() {
        // Should support at least a modest number of concurrent connections
        const { assert!(MAX_SOCKETS >= 64) };
        // But not be unreasonably large for embedded/kernel use
        const { assert!(MAX_SOCKETS <= 1024) };
    }
}

/// The `connect(2)` state machine and the `bind` port rule.
///
/// These are the two bugs that made `redis-cli` unable to reach a `redis-server`
/// on the same box (docs/archive/LONG_ROAD_TO_REDIS.md §9): a redial reported
/// ECONNREFUSED, and a port-0 bind poisoned the following connect. Both were
/// invisible because every connect failure returned the same errno, so these
/// tests pin the *distinctions* as much as the happy path.
#[cfg(all(test, feature = "smoltcp"))]
mod connect_state_tests {
    use crate::socket::{bind_port_for, connect_completed, connect_outcome, connect_step, ConnectStep, libc_errno};
    use smoltcp::socket::tcp::State;

    #[test]
    fn a_fresh_socket_dials() {
        assert_eq!(connect_step(State::Closed), ConnectStep::Dial);
    }

    /// The redial that used to fail. hiredis (so `redis-cli`) issues
    /// connect -> EINPROGRESS -> poll -> connect, and that second call must not
    /// reach `smoltcp::connect`, which rejects a non-Closed socket outright.
    #[test]
    fn a_connect_in_flight_is_not_redialled() {
        assert_eq!(connect_step(State::SynSent), ConnectStep::InProgress);
        assert_eq!(connect_step(State::SynReceived), ConnectStep::InProgress);
    }

    #[test]
    fn an_established_socket_reports_success_not_refused() {
        assert_eq!(connect_step(State::Established), ConnectStep::AlreadyConnected);
    }

    /// A half-closed socket is reusable for a fresh dial, not "in progress" —
    /// classifying these as InProgress would hang a caller forever waiting on a
    /// connection that is going away.
    #[test]
    fn teardown_states_dial_again() {
        for state in [
            State::CloseWait,
            State::Closing,
            State::FinWait1,
            State::FinWait2,
            State::LastAck,
            State::TimeWait,
            State::Listen,
        ] {
            assert_eq!(connect_step(state), ConnectStep::Dial, "{state:?}");
        }
    }

    #[test]
    fn a_connection_that_came_up_is_ok_even_if_the_wait_reported_an_error() {
        // The socket can establish in the same poll round that the deadline
        // expires; the state is the authority, not the timer.
        assert_eq!(
            connect_outcome(Err(libc_errno::ETIMEDOUT), Some(State::Established)),
            Ok(())
        );
        assert_eq!(connect_outcome(Ok(()), Some(State::Established)), Ok(()));
    }

    /// A server that completes the handshake and closes before the waiter looks
    /// leaves the socket in `CloseWait` (or further along). That connection WAS
    /// open: `connect` succeeds and the caller reads EOF. It used to be a
    /// 10 s `ETIMEDOUT`, which is how `hget` met Cloudflare's idle close.
    #[test]
    fn a_connection_the_peer_already_closed_still_connected() {
        for state in [
            State::CloseWait,
            State::FinWait1,
            State::FinWait2,
            State::LastAck,
            State::Closing,
            State::TimeWait,
        ] {
            assert!(connect_completed(state), "{state:?}");
            assert_eq!(connect_outcome(Ok(()), Some(state)), Ok(()), "{state:?}");
            // The state is the authority even when the wait reported an error.
            assert_eq!(
                connect_outcome(Err(libc_errno::ETIMEDOUT), Some(state)),
                Ok(()),
                "{state:?}"
            );
        }
    }

    /// The states that mean the handshake did NOT finish stay failures.
    #[test]
    fn half_open_states_are_not_completed() {
        for state in [State::SynSent, State::SynReceived, State::Closed, State::Listen] {
            assert!(!connect_completed(state), "{state:?}");
        }
    }

    /// The distinction that was missing: a socket that reached Closed was
    /// refused; one still half-open at the deadline timed out. Both used to
    /// report ECONNREFUSED, which is what hid the port-0 bind bug.
    #[test]
    fn refused_and_timed_out_are_different_errnos() {
        assert_eq!(
            connect_outcome(Ok(()), Some(State::Closed)),
            Err(libc_errno::ECONNREFUSED)
        );
        assert_eq!(
            connect_outcome(Ok(()), Some(State::SynSent)),
            Err(libc_errno::ETIMEDOUT)
        );
    }

    #[test]
    fn an_interrupted_wait_keeps_its_own_errno() {
        assert_eq!(
            connect_outcome(Err(libc_errno::EINTR), Some(State::SynSent)),
            Err(libc_errno::EINTR)
        );
    }

    /// No network at all is ENETDOWN, not a connection error.
    #[test]
    fn a_missing_stack_is_enetdown() {
        assert_eq!(connect_outcome(Ok(()), None), Err(libc_errno::ENETDOWN));
    }

    #[test]
    fn an_explicit_bind_port_is_kept_and_costs_no_ephemeral() {
        let mut allocated = false;
        let port = bind_port_for(8080, || {
            allocated = true;
            49152
        });
        assert_eq!(port, 8080);
        assert!(!allocated, "an explicit port must not consume an ephemeral");
    }

    /// Port 0 means "pick one for me". Storing the literal 0 is what made the
    /// next connect hand smoltcp `local_port = 0` and get EADDRNOTAVAIL.
    #[test]
    fn a_zero_bind_port_becomes_an_ephemeral() {
        assert_eq!(bind_port_for(0, || 49152), 49152);
        assert_ne!(bind_port_for(0, || 49152), 0);
    }
}

/// `tcp_reached_established` / `tcp_recv_ready` — the predicate that separates
/// "the peer closed the read side" from "the handshake has not finished yet".
///
/// smoltcp answers both with `may_recv() == false`, so before this existed a
/// socket in `SynSent` was reported readable-at-EOF and RDHUP, and a
/// non-blocking `recv` on it returned `Ok(0)`. A client that polled inside the
/// SYN window concluded the connection was dead and parked forever without
/// sending its request — an intermittent hang, one SLIRP round trip wide. See
/// `docs/runbooks/debug-delayed-first-byte.md`.
#[cfg(feature = "smoltcp")]
mod recv_eof_state_tests {
    use crate::socket::{tcp_reached_established, tcp_recv_ready};
    use smoltcp::socket::tcp::State;

    /// The four states a connection can be in *before* it has ever carried
    /// data. `!may_recv()` in any of them means "not yet", never "no more".
    const PRE_ESTABLISHED: [State; 4] =
        [State::Closed, State::Listen, State::SynSent, State::SynReceived];

    /// Every state reachable only after the handshake completed. `!may_recv()`
    /// here is a real end-of-stream.
    const POST_ESTABLISHED: [State; 7] = [
        State::Established,
        State::FinWait1,
        State::FinWait2,
        State::CloseWait,
        State::Closing,
        State::LastAck,
        State::TimeWait,
    ];

    #[test]
    fn pre_established_states_are_not_established() {
        for s in PRE_ESTABLISHED {
            assert!(!tcp_reached_established(s), "{s:?} must not count as established");
        }
    }

    #[test]
    fn post_established_states_are_established() {
        for s in POST_ESTABLISHED {
            assert!(tcp_reached_established(s), "{s:?} must count as established");
        }
    }

    /// The regression itself: a connecting socket with no data must be NOT
    /// ready, so the poller stays quiet and `recv` answers EAGAIN rather than
    /// handing back a phantom EOF.
    #[test]
    fn a_connecting_socket_with_no_data_is_not_readable() {
        for s in PRE_ESTABLISHED {
            assert!(
                !tcp_recv_ready(false, false, s, false),
                "{s:?} with no buffered data must not be readable"
            );
        }
    }

    #[test]
    fn a_real_fin_is_readable_so_recv_can_report_eof() {
        for s in POST_ESTABLISHED {
            assert!(
                tcp_recv_ready(false, false, s, false),
                "{s:?} with the read side finished must be readable for the EOF"
            );
        }
    }

    /// Buffered data outranks every state question — including a SYN-window
    /// socket that somehow already has bytes, and a half-closed one draining
    /// its receive buffer.
    #[test]
    fn buffered_data_is_always_readable() {
        for s in PRE_ESTABLISHED.iter().chain(POST_ESTABLISHED.iter()) {
            assert!(tcp_recv_ready(true, false, *s, false), "{s:?} with data must be readable");
            assert!(tcp_recv_ready(true, true, *s, false), "{s:?} with data must be readable");
        }
    }

    /// A live connection with an open read side and nothing buffered is simply
    /// not ready — the ordinary "wait for more" case.
    #[test]
    fn an_open_idle_connection_is_not_readable() {
        assert!(!tcp_recv_ready(false, true, State::Established, true));
        assert!(!tcp_recv_ready(false, true, State::FinWait1, true));
    }

    /// The reset case, and why `was_connected` had to exist.
    ///
    /// A connection reset after it was serving ends up in `Closed` — the same
    /// state a socket that was never connected sits in. Judged by state alone
    /// it is "not established yet", so a blocking `recv()` parked on it waited
    /// for a readability that could never come: `userspace/httpd` accepted one
    /// churned connection and never returned to `accept()` again
    /// (`docs/archive/NGINX_MISSING_SYSCALLS.md` Issue E1).
    #[test]
    fn a_reset_connection_is_readable_so_recv_can_report_the_reset() {
        assert!(
            tcp_recv_ready(false, false, State::Closed, true),
            "a Closed socket that WAS connected is a reset and must wake the reader"
        );
        assert!(
            !tcp_recv_ready(false, false, State::Closed, false),
            "a Closed socket that was never connected is still 'nothing yet'"
        );
    }

    /// `was_connected` only ever *adds* readiness for the no-data case; it must
    /// not make a live, quiet connection look readable.
    #[test]
    fn history_does_not_make_an_open_connection_readable() {
        for s in [State::Established, State::FinWait1, State::FinWait2] {
            assert!(!tcp_recv_ready(false, true, s, true), "{s:?} open and idle is not readable");
        }
    }
}

/// `backlog_handle_is_live` — which pool handles a listener can still serve
/// with, and which have to be recycled.
///
/// A listener on Akuma is a pool of pre-`listen()`ed smoltcp sockets, and a
/// handle leaves `Listen` as soon as a SYN lands on it. `accept()` replaces the
/// handles it hands out; nothing replaced the ones that *died* before anyone
/// accepted them, so connect-then-RST churn ground the pool down to zero
/// listening handles and the port went permanently deaf — verified live on
/// 2026-08-20 by watching `/proc/net/tcp`'s BACKLOG column go `32/0/0` →
/// `0/0/32` (`docs/archive/NGINX_MISSING_SYSCALLS.md` Issue E1).
/// `purge_connecting` — the bookkeeping fix behind the smoltcp panic
/// "handle does not refer to a valid socket".
///
/// A non-blocking `connect()` in `SynSent` sits in `net.connecting` until it
/// either establishes or times out. If the app instead `close()`s the fd
/// first, `socket_close` snaps the socket straight to `Closed` and queues it
/// in `pending_removal`, which `poll()`'s GC sweep frees on its very next
/// pass — before the `connecting` sweep that runs right after it in the same
/// `poll()` call. Leaving a stale entry in `connecting` meant that sweep
/// called `sockets.get()` on an already-removed handle and crashed the
/// kernel. `purge_connecting` is the fix: `socket_close` must drop the
/// handle's `connecting` entry in the same step that queues it for removal.
#[cfg(all(test, feature = "smoltcp"))]
mod connecting_bookkeeping_tests {
    use crate::smoltcp_net::purge_connecting;
    use smoltcp::iface::{SocketHandle, SocketSet};
    use smoltcp::socket::tcp;

    /// `n` real handles.
    ///
    /// These used to come from `test_socket_handle(i)`, which `transmute`d an
    /// index into a `SocketHandle`. That function is gone with the rest of the
    /// handle transmutes (2026-08-30), and it is not missed: letting smoltcp
    /// mint the handles is both safe and closer to what production does.
    fn handles(n: usize) -> (SocketSet<'static>, alloc::vec::Vec<SocketHandle>) {
        let mut set = SocketSet::new(alloc::vec::Vec::new());
        let hs = (0..n)
            .map(|_| {
                set.add(tcp::Socket::new(
                    tcp::SocketBuffer::new(alloc::vec![0u8; 64]),
                    tcp::SocketBuffer::new(alloc::vec![0u8; 64]),
                ))
            })
            .collect();
        (set, hs)
    }

    #[test]
    fn closing_a_connecting_handle_removes_its_entry() {
        let (_set, hs) = handles(1);
        let h = hs[0];
        let mut connecting = vec![(h, 1_000u64)];
        purge_connecting(&mut connecting, h);
        assert!(connecting.is_empty(), "the closed handle must not survive in `connecting`");
    }

    /// The bug in one line: without this, `connecting` still names a handle
    /// that `pending_removal`'s GC sweep is about to free from the real
    /// `SocketSet`, and the very next sweep in the same `poll()` call
    /// dereferences it.
    #[test]
    fn only_the_closed_handles_own_entry_is_removed() {
        let (_set, hs) = handles(2);
        let (closed, still_connecting) = (hs[0], hs[1]);
        let mut connecting = vec![(closed, 1_000u64), (still_connecting, 2_000u64)];
        purge_connecting(&mut connecting, closed);
        assert_eq!(connecting, vec![(still_connecting, 2_000u64)]);
    }

    #[test]
    fn closing_a_handle_never_in_connecting_is_a_no_op() {
        let (_set, hs) = handles(2);
        let (established, connecting_handle) = (hs[0], hs[1]);
        let mut connecting = vec![(connecting_handle, 1_000u64)];
        purge_connecting(&mut connecting, established);
        assert_eq!(connecting, vec![(connecting_handle, 1_000u64)]);
    }
}

#[cfg(feature = "smoltcp")]
mod listener_backlog_tests {
    use crate::socket::backlog_handle_is_live;
    use smoltcp::socket::tcp::State;

    /// `CloseWait` is deliberately live: the client sent its request and then
    /// closed, and that request is still in this handle's receive buffer.
    /// Recycling it would drop a complete, answerable request on the floor.
    #[test]
    fn a_handle_that_can_still_serve_is_live() {
        for s in [State::Listen, State::SynReceived, State::Established, State::CloseWait] {
            assert!(backlog_handle_is_live(s), "{s:?} can still serve a connection");
        }
    }

    /// The regression itself: a backlog handle reset before it was accepted
    /// lands in `Closed`, and it will never see another SYN unless something
    /// calls `listen()` on it again.
    #[test]
    fn a_dead_handle_must_be_recycled() {
        for s in [
            State::Closed,
            State::TimeWait,
            State::Closing,
            State::LastAck,
            State::FinWait1,
            State::FinWait2,
            State::SynSent,
        ] {
            assert!(!backlog_handle_is_live(s), "{s:?} can never serve again — recycle it");
        }
    }
}


/// The guarded accessors behind the meow `kill -9` wedge
/// (`userspace/devtools/meow/docs/LITTER_EXPERIMENT_PHASE_4.md` §4b).
///
/// A `SocketHandle` copied out of the socket table can outlive its socket: a
/// sibling thread sharing the fd table closes it, `poll()`'s GC removes it
/// from the `SocketSet`, and the parked waiter's next predicate lap
/// dereferences a dead handle — which panics inside smoltcp and, on bare
/// metal, halts the box. `tcp_get`/`udp_get` must answer `None` for a dead
/// handle instead of panicking, and `Some` for a live one.
#[cfg(all(test, feature = "smoltcp"))]
mod guarded_handle_tests {
    use crate::smoltcp_net::{tcp_get, tcp_get_mut, udp_get, udp_get_mut};
    use smoltcp::iface::{SocketHandle, SocketSet};
    use smoltcp::socket::{tcp, udp};

    fn tcp_set() -> (SocketSet<'static>, SocketHandle) {
        let mut set = SocketSet::new(alloc::vec::Vec::new());
        let h = set.add(tcp::Socket::new(
            tcp::SocketBuffer::new(alloc::vec![0u8; 64]),
            tcp::SocketBuffer::new(alloc::vec![0u8; 64]),
        ));
        (set, h)
    }

    fn udp_set() -> (SocketSet<'static>, SocketHandle) {
        let mut set = SocketSet::new(alloc::vec::Vec::new());
        let h = set.add(udp::Socket::new(
            udp::PacketBuffer::new(alloc::vec![udp::PacketMetadata::EMPTY; 1], alloc::vec![0u8; 64]),
            udp::PacketBuffer::new(alloc::vec![udp::PacketMetadata::EMPTY; 1], alloc::vec![0u8; 64]),
        ));
        (set, h)
    }

    #[test]
    fn a_live_tcp_handle_reads_through() {
        let (set, h) = tcp_set();
        assert_eq!(tcp_get(&set, h, smoltcp::socket::tcp::Socket::state), Some(tcp::State::Closed));
    }

    /// The wedge itself: the exact sequence a killed process leaves behind —
    /// handle minted, socket removed by the close+GC path, waiter's predicate
    /// runs once more. Without the guard this test PANICS inside smoltcp's
    /// `get`, which is the whole point of it: a panic here is the bare-metal
    /// halt that took the trashcan dark.
    #[test]
    fn a_removed_tcp_handle_answers_none_not_a_panic() {
        let (mut set, h) = tcp_set();
        set.remove(h);
        assert_eq!(tcp_get(&set, h, smoltcp::socket::tcp::Socket::state), None);
        assert_eq!(tcp_get_mut(&mut set, h, |s| s.state()), None);
    }

    #[test]
    fn a_removed_udp_handle_answers_none_not_a_panic() {
        let (mut set, h) = udp_set();
        set.remove(h);
        assert_eq!(udp_get(&set, h, smoltcp::socket::udp::Socket::can_recv), None);
        assert_eq!(udp_get_mut(&mut set, h, |s| s.can_send()), None);
    }

    /// A live handle must still read through the guard — the guard must not
    /// over-refuse and turn every socket operation into ENETDOWN.
    #[test]
    fn a_live_udp_handle_reads_through() {
        let (set, h) = udp_set();
        assert_eq!(udp_get(&set, h, smoltcp::socket::udp::Socket::can_recv), Some(false));
    }

    /// Removing a *different* handle must not disturb this one: the guard is a
    /// membership test, not a bounds check (the old `index < MAX_SOCKETS` shape
    /// let an in-range dead handle through, which is what the membership test
    /// replaced in 2026-08-30's `is_valid_handle`).
    #[test]
    fn a_sibling_removal_leaves_this_handle_live() {
        let mut set = SocketSet::new(alloc::vec::Vec::new());
        let a = set.add(tcp::Socket::new(
            tcp::SocketBuffer::new(alloc::vec![0u8; 64]),
            tcp::SocketBuffer::new(alloc::vec![0u8; 64]),
        ));
        let b = set.add(tcp::Socket::new(
            tcp::SocketBuffer::new(alloc::vec![0u8; 64]),
            tcp::SocketBuffer::new(alloc::vec![0u8; 64]),
        ));
        set.remove(a);
        assert_eq!(tcp_get(&set, b, smoltcp::socket::tcp::Socket::state), Some(tcp::State::Closed));
    }
}

/// `bind()` honours the address it is given
/// (`docs/archive/AKUMA_NET_LOOPBACK_BIND_EXPOSED.md`).
///
/// Until 2026-09-25 `bind` kept only the port and every listener was a smoltcp
/// `listen(port)`, so a socket bound to `127.0.0.1` accepted a SYN addressed
/// to the NIC — herd's unauthenticated control socket answered the LAN. The
/// pure rules come first; the last three tests run a real smoltcp interface,
/// because the claim that an endpoint address gates a SYN is smoltcp's, and
/// is worth proving rather than asserting.
#[cfg(all(test, feature = "smoltcp"))]
mod bind_address_tests {
    use crate::socket::{bind_addr_check, bind_addrs_overlap, libc_errno, listen_endpoint, INADDR_ANY};
    use smoltcp::iface::{Config, Interface, SocketSet};
    use smoltcp::phy::{Loopback, Medium};
    use smoltcp::socket::tcp;
    use smoltcp::time::Instant;
    use smoltcp::wire::{EthernetAddress, IpAddress, IpCidr, Ipv4Address};

    const LO: [u8; 4] = [127, 0, 0, 1];
    const NIC: [u8; 4] = [10, 0, 0, 2];
    const PORT: u16 = 7117;

    #[test]
    fn the_wildcard_listens_everywhere_and_an_address_only_there() {
        assert_eq!(listen_endpoint(INADDR_ANY, PORT).addr, None);
        assert_eq!(
            listen_endpoint(LO, PORT).addr,
            Some(IpAddress::Ipv4(Ipv4Address::from(LO))),
        );
        assert_eq!(listen_endpoint(LO, PORT).port, PORT);
    }

    /// Linux's rule: same address, or either side the wildcard.
    #[test]
    fn binds_collide_only_when_their_addresses_overlap() {
        assert!(!bind_addrs_overlap(LO, NIC), "127.0.0.1:N and <nic>:N coexist");
        assert!(bind_addrs_overlap(LO, LO));
        assert!(bind_addrs_overlap(INADDR_ANY, LO), "0.0.0.0:N then 127.0.0.1:N is EADDRINUSE");
        assert!(bind_addrs_overlap(NIC, INADDR_ANY), "and in the other order");
        assert!(bind_addrs_overlap(INADDR_ANY, INADDR_ANY));
    }

    #[test]
    fn an_address_the_interface_does_not_own_is_eaddrnotavail() {
        let owns = |ip: [u8; 4]| ip == LO || ip == NIC;
        assert_eq!(bind_addr_check(INADDR_ANY, |_| false), Ok(()), "the wildcard never asks");
        assert_eq!(bind_addr_check(LO, owns), Ok(()));
        assert_eq!(bind_addr_check(NIC, owns), Ok(()));
        assert_eq!(bind_addr_check([10, 0, 0, 3], owns), Err(libc_errno::EADDRNOTAVAIL));
        // The pinned divergence: Linux accepts any 127/8 address.
        assert_eq!(bind_addr_check([127, 0, 0, 2], owns), Err(libc_errno::EADDRNOTAVAIL));
    }

    /// One interface owning both `127.0.0.1/8` and a NIC address, as
    /// `smoltcp_net::init` builds it, over smoltcp's own loopback device.
    fn rig() -> (Interface, Loopback, SocketSet<'static>) {
        let mut dev = Loopback::new(Medium::Ethernet);
        let hw = EthernetAddress([0x02, 0, 0, 0, 0, 1]);
        let mut iface = Interface::new(Config::new(hw.into()), &mut dev, Instant::ZERO);
        iface.update_ip_addrs(|a| {
            a.push(IpCidr::new(IpAddress::Ipv4(Ipv4Address::from(NIC)), 24)).unwrap();
            a.push(IpCidr::new(IpAddress::Ipv4(Ipv4Address::from(LO)), 8)).unwrap();
        });
        (iface, dev, SocketSet::new(alloc::vec::Vec::new()))
    }

    #[test]
    fn bound_icmp_still_gets_automatic_loopback_reply_and_raw_gets_both_ids() {
        use smoltcp::socket::{icmp, raw};
        use smoltcp::wire::{IpProtocol, IpVersion, Ipv4Packet};
        let (mut iface, mut dev, mut set) = rig();
        let mut ping = icmp::Socket::new(
            icmp::PacketBuffer::new(alloc::vec![icmp::PacketMetadata::EMPTY; 8], alloc::vec![0; 4096]),
            icmp::PacketBuffer::new(alloc::vec![icmp::PacketMetadata::EMPTY; 8], alloc::vec![0; 4096]),
        );
        ping.bind(icmp::Endpoint::Ident(42)).unwrap();
        let ping = set.add(ping);
        let raw = set.add(raw::Socket::new(Some(IpVersion::Ipv4), Some(IpProtocol::Icmp),
            raw::PacketBuffer::new(alloc::vec![raw::PacketMetadata::EMPTY; 8], alloc::vec![0; 4096]),
            raw::PacketBuffer::new(alloc::vec![raw::PacketMetadata::EMPTY; 8], alloc::vec![0; 4096]),
        ));
        for id in [42, 73] {
            let mut msg = [8, 0, 0, 0, 0, 0, 0, 7, 99];
            crate::icmp::rewrite_echo(&mut msg, id).unwrap();
            set.get_mut::<icmp::Socket>(ping).send_slice(&msg, IpAddress::Ipv4(Ipv4Address::from(LO))).unwrap();
        }
        for ms in 0..20 { iface.poll(Instant::from_millis(ms), &mut dev, &mut set); }
        let mut replies = 0;
        while let Ok((msg, source)) = set.get_mut::<icmp::Socket>(ping).recv() {
            assert_eq!(source, IpAddress::Ipv4(Ipv4Address::from(LO)));
            assert_eq!(&msg[4..6], &42u16.to_be_bytes());
            if msg[0] == 0 { replies += 1; assert_eq!(msg[8], 99); }
        }
        assert_eq!(replies, 1, "a bound ICMP endpoint must not suppress automatic replies");
        let mut raw_replies = 0;
        while let Ok(bytes) = set.get_mut::<raw::Socket>(raw).recv() {
            let ip = Ipv4Packet::new_checked(bytes).unwrap();
            assert_eq!(ip.src_addr().octets(), LO);
            assert_eq!(ip.dst_addr().octets(), LO);
            assert_eq!(ip.hop_limit(), 64);
            if ip.payload()[0] == 0 { raw_replies += 1; }
        }
        assert_eq!(raw_replies, 2, "raw receives replies regardless of identifier");
        // Raw sends retain ICMP bytes, including error messages and checksums.
        let mut error = [0u8; 56];
        let mut header = [0; 20];
        crate::icmp::ipv4_header(&mut header, 36, LO, LO, 37).unwrap();
        error[..20].copy_from_slice(&header);
        error[20] = 3; error[21] = 1; error[28] = 0x45;
        set.get_mut::<raw::Socket>(raw).send_slice(&error).unwrap();
        for ms in 20..30 { iface.poll(Instant::from_millis(ms), &mut dev, &mut set); }
        let bytes = set.get_mut::<raw::Socket>(raw).recv().unwrap();
        let ip = Ipv4Packet::new_checked(bytes).unwrap();
        assert_eq!(ip.hop_limit(), 37);
        assert_eq!(ip.payload(), &error[20..]);
    }

    fn tcp_socket() -> tcp::Socket<'static> {
        tcp::Socket::new(
            tcp::SocketBuffer::new(alloc::vec![0u8; 1024]),
            tcp::SocketBuffer::new(alloc::vec![0u8; 1024]),
        )
    }

    /// Exercise automatic replies with Akuma's actual feature set and no ICMP
    /// socket. In smoltcp 0.14 this needs `auto-icmp-echo-reply` explicitly.
    #[test]
    fn incoming_ping_is_answered_without_an_icmp_socket() {
        use smoltcp::phy::{ChecksumCapabilities, Device, RxToken, TxToken};
        use smoltcp::wire::{
            ArpOperation, ArpPacket, ArpRepr, EthernetFrame, EthernetProtocol,
            Icmpv4Packet, Icmpv4Repr, IpProtocol, Ipv4Packet, Ipv4Repr,
        };

        let (mut iface, mut dev, mut set) = rig();
        let local_hw = EthernetAddress([0x02, 0, 0, 0, 0, 1]);
        let peer_hw = EthernetAddress([0x02, 0, 0, 0, 0, 2]);
        let local_ip = Ipv4Address::from(NIC);
        let peer_ip = Ipv4Address::new(10, 0, 0, 3);
        let now = Instant::ZERO;
        let checksums = ChecksumCapabilities::default();

        // An ARP request establishes the peer's neighbor entry, just as on
        // Ethernet, so the echo response can be sent immediately.
        let arp = ArpRepr::EthernetIpv4 {
            operation: ArpOperation::Request,
            source_hardware_addr: peer_hw,
            source_protocol_addr: peer_ip,
            target_hardware_addr: local_hw,
            target_protocol_addr: local_ip,
        };
        dev.transmit(now).unwrap().consume(14 + arp.buffer_len(), |buf| {
            let mut frame = EthernetFrame::new_unchecked(buf);
            frame.set_src_addr(peer_hw);
            frame.set_dst_addr(local_hw);
            frame.set_ethertype(EthernetProtocol::Arp);
            arp.emit(&mut ArpPacket::new_unchecked(frame.payload_mut()));
        });
        iface.poll_ingress_single(now, &mut dev, &mut set);
        dev.receive(now).expect("ARP reply").0.consume(|_| ());

        let echo = Icmpv4Repr::EchoRequest { ident: 42, seq_no: 7, data: b"akuma" };
        let ip = Ipv4Repr {
            src_addr: peer_ip,
            dst_addr: local_ip,
            next_header: IpProtocol::Icmp,
            payload_len: echo.buffer_len(),
            hop_limit: 64,
        };
        dev.transmit(now).unwrap().consume(14 + ip.buffer_len() + echo.buffer_len(), |buf| {
            let mut frame = EthernetFrame::new_unchecked(buf);
            frame.set_src_addr(peer_hw);
            frame.set_dst_addr(local_hw);
            frame.set_ethertype(EthernetProtocol::Ipv4);
            let mut packet = Ipv4Packet::new_unchecked(frame.payload_mut());
            ip.emit(&mut packet, &checksums);
            echo.emit(&mut Icmpv4Packet::new_unchecked(packet.payload_mut()), &checksums);
        });
        iface.poll_ingress_single(now, &mut dev, &mut set);
        // smoltcp's Loopback advertises checksum offload in both directions.
        let loopback_checksums = dev.capabilities().checksum;
        dev.receive(now).expect("automatic ICMP echo reply").0.consume(|buf| {
            let frame = EthernetFrame::new_checked(buf).unwrap();
            assert_eq!(frame.dst_addr(), peer_hw);
            let ip = Ipv4Packet::new_checked(frame.payload()).unwrap();
            assert_eq!(ip.src_addr(), local_ip);
            assert_eq!(ip.dst_addr(), peer_ip);
            let icmp = Icmpv4Packet::new_checked(ip.payload()).unwrap();
            assert_eq!(
                Icmpv4Repr::parse(&icmp, &loopback_checksums).unwrap(),
                Icmpv4Repr::EchoReply { ident: 42, seq_no: 7, data: b"akuma" },
            );
        });
        assert_eq!(set.iter().count(), 0);
    }

    /// Listen on `bound:PORT`, dial `dialled:PORT` from the same interface,
    /// and report whether the listener took the connection.
    fn reaches(bound: [u8; 4], dialled: [u8; 4]) -> bool {
        let (mut iface, mut dev, mut set) = rig();
        let mut listener = tcp_socket();
        listener.listen(listen_endpoint(bound, PORT)).unwrap();
        let l = set.add(listener);
        let c = set.add(tcp_socket());
        set.get_mut::<tcp::Socket>(c)
            .connect(iface.context(), (IpAddress::Ipv4(Ipv4Address::from(dialled)), PORT), 49152)
            .unwrap();
        for ms in 0..200 {
            iface.poll(Instant::from_millis(ms), &mut dev, &mut set);
        }
        set.get::<tcp::Socket>(l).state() == tcp::State::Established
    }

    /// The control: a wildcard listener is reachable on both addresses. If
    /// this fails the rig is broken, not the fix.
    #[test]
    fn a_wildcard_listener_answers_on_every_address() {
        assert!(reaches(INADDR_ANY, LO));
        assert!(reaches(INADDR_ANY, NIC));
    }

    /// The defect: a loopback listener answered a SYN to the NIC's address.
    #[test]
    fn a_loopback_listener_does_not_answer_the_nic_address() {
        assert!(reaches(LO, LO));
        assert!(!reaches(LO, NIC), "127.0.0.1:N must not accept a SYN to <nic>:N");
    }

    #[test]
    fn an_interface_listener_does_not_answer_loopback() {
        assert!(reaches(NIC, NIC));
        assert!(!reaches(NIC, LO));
    }
}
